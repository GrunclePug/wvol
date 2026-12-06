use super::font::LabelFont;
use super::layout::{KNOB_SIZE, Layout, Rect, TRACK_W};
use super::model::Model;

/// Card border width in surface pixels.
pub const BORDER: i32 = 1;

/// Theme colours the card uses, encoded as `0x00RRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colors {
    pub base: u32,
    pub shade: u32,
    pub line: u32,
    pub text: u32,
    pub dim: u32,
    pub accent: u32,
    pub accent2: u32,
    pub urgent: u32,
}

/// A `wl_shm` ARGB8888 buffer: premultiplied, little-endian (`B, G, R, A` in
/// memory), with `scale` buffer pixels per surface pixel.
pub struct Canvas<'a> {
    pub pix: &'a mut [u8],
    pub stride: usize,
    pub w: i32,
    pub h: i32,
    pub scale: i32,
}

impl Canvas<'_> {
    /// Makes `r` (in surface pixels) fully transparent.
    pub fn clear(&mut self, r: Rect) {
        let d = self.device(r);
        if d.is_empty() {
            return;
        }
        let x0 = usize::try_from(d.min_x).expect("clipped min_x >= 0");
        let x1 = usize::try_from(d.max_x).expect("clipped max_x >= 0");
        let y0 = usize::try_from(d.min_y).expect("clipped min_y >= 0");
        let y1 = usize::try_from(d.max_y).expect("clipped max_y >= 0");
        for y in y0..y1 {
            let start = y * self.stride + x0 * 4;
            let end = y * self.stride + x1 * 4;
            self.pix[start..end].fill(0);
        }
    }

    /// Converts surface pixels to buffer pixels, clipped to the buffer.
    fn device(&self, r: Rect) -> Rect {
        let k = self.scale.max(1);
        Rect::new(
            r.min_x.saturating_mul(k),
            r.min_y.saturating_mul(k),
            r.max_x.saturating_mul(k),
            r.max_y.saturating_mul(k),
        )
        .intersect(Rect::new(0, 0, self.w, self.h))
    }

    /// Paints the card for `m` at `l`. Everything outside `l.card` is untouched.
    ///
    /// The 1-pixel border is always `col.accent` in every state; the label,
    /// track fill, and knob outline reflect normal, boosted, and muted states.
    pub fn draw(&mut self, l: Layout, m: Model, col: Colors, font: &LabelFont) {
        let (mark, fill) = if m.muted {
            (col.urgent, col.dim)
        } else if m.is_boosted() {
            (col.accent2, col.accent2)
        } else {
            (col.accent, col.accent)
        };

        self.clear(l.card);
        self.round_rect(l.card, 8, col.accent);
        self.round_rect(l.card.inset(BORDER), 8 - BORDER, col.base);

        let label_text;
        let text = if m.muted {
            "MUTE"
        } else {
            label_text = m.value.to_string();
            &label_text
        };
        self.draw_centered_text(text, l.label, l.card.inset(BORDER), mark, font);

        // The trough extends past the knob's centre at both ends by half a knob,
        // so the knob never protrudes past it.
        let trough = Rect::new(
            l.track.min_x,
            l.track.min_y - KNOB_SIZE / 2,
            l.track.max_x,
            l.track.max_y + KNOB_SIZE / 2,
        );
        self.round_rect(trough, 3, col.line);
        self.round_rect(trough.inset(1), 2, col.shade);

        let ky = l.y_for(m.value, m.max);
        self.round_rect(
            Rect::new(trough.min_x, ky, trough.max_x, trough.max_y),
            3,
            fill,
        );

        let cx = l.track.min_x + TRACK_W / 2;
        if m.max > 100 {
            let ny = l.y_for(100, m.max);
            self.round_rect(Rect::new(cx - 7, ny - 1, cx + 7, ny + 1), 0, col.text);
        }

        let knob = Rect::new(
            cx - KNOB_SIZE / 2,
            ky - KNOB_SIZE / 2,
            cx - KNOB_SIZE / 2 + KNOB_SIZE,
            ky - KNOB_SIZE / 2 + KNOB_SIZE,
        );
        self.round_rect(knob, 4, mark);
        self.round_rect(knob.inset(1), 3, col.text);
    }

    /// Rasterizes `s` centred horizontally and vertically within `target`
    /// (in surface pixels), clipped to `clip`.
    fn draw_centered_text(
        &mut self,
        s: &str,
        target: Rect,
        clip: Rect,
        rgb: u32,
        font: &LabelFont,
    ) {
        let clip_dev = self.device(clip);
        if clip_dev.is_empty() {
            return;
        }
        let target_dev = self.device(target);
        let laid = font.layout(s, self.scale);
        if laid.glyphs.is_empty() {
            return;
        }

        let target_cx = f64::from(target_dev.min_x) + f64::from(target_dev.width()) * 0.5;
        let target_cy = f64::from(target_dev.min_y) + f64::from(target_dev.height()) * 0.5;
        let ink_cx = (f64::from(laid.min_x) + f64::from(laid.max_x)) * 0.5;
        let ink_cy = (f64::from(laid.min_y) + f64::from(laid.max_y)) * 0.5;
        let origin_x = (target_cx - ink_cx).round();
        let origin_y = (target_cy - ink_cy).round();

        for outlined in &laid.glyphs {
            let bounds = outlined.px_bounds();
            let base_x = origin_x + f64::from(bounds.min.x);
            let base_y = origin_y + f64::from(bounds.min.y);
            outlined.draw(|gx, gy, cov| {
                if cov <= 0.0 {
                    return;
                }
                let px_f = base_x + f64::from(gx);
                let py_f = base_y + f64::from(gy);
                if px_f < f64::from(clip_dev.min_x)
                    || px_f >= f64::from(clip_dev.max_x)
                    || py_f < f64::from(clip_dev.min_y)
                    || py_f >= f64::from(clip_dev.max_y)
                {
                    return;
                }
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "coordinates are bounds-checked against clip_dev (i32)"
                )]
                let (px, py) = (px_f as i32, py_f as i32);
                self.blend(px, py, rgb, f64::from(cov.clamp(0.0, 1.0)));
            });
        }
    }

    /// Fills `r` (in surface pixels) with anti-aliased rounded corners.
    fn round_rect(&mut self, r: Rect, radius: i32, rgb: u32) {
        let d = self.device(r);
        if d.is_empty() {
            return;
        }
        let k = f64::from(self.scale.max(1));
        let rad = f64::from(radius.max(0)) * k;
        let x0 = f64::from(r.min_x) * k;
        let y0 = f64::from(r.min_y) * k;
        let x1 = f64::from(r.max_x) * k;
        let y1 = f64::from(r.max_y) * k;

        for y in d.min_y..d.max_y {
            for x in d.min_x..d.max_x {
                let a = if rad > 0.0 {
                    let px = f64::from(x) + 0.5;
                    let py = f64::from(y) + 0.5;
                    let cx = px.clamp(x0 + rad, (x1 - rad).max(x0 + rad));
                    let cy = py.clamp(y0 + rad, (y1 - rad).max(y0 + rad));
                    let dist = (px - cx).hypot(py - cy);
                    (rad - dist + 0.5).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if a > 0.0 {
                    self.blend(x, y, rgb, a);
                }
            }
        }
    }

    /// Blends opaque `rgb` over pixel `(x, y)` with coverage `a` in `[0, 1]`.
    fn blend(&mut self, x: i32, y: i32, rgb: u32, a: f64) {
        let ux = usize::try_from(x).expect("blend x >= 0");
        let uy = usize::try_from(y).expect("blend y >= 0");
        let i = uy * self.stride + ux * 4;
        let src = [
            f64::from(rgb & 0xff),
            f64::from((rgb >> 8) & 0xff),
            f64::from((rgb >> 16) & 0xff),
            255.0,
        ];
        let inv = 1.0 - a;
        let p = &mut self.pix[i..i + 4];
        for (dst, s) in p.iter_mut().zip(src) {
            let v = (s * a + f64::from(*dst) * inv + 0.5).clamp(0.0, 255.0);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "v is clamped to [0.0, 255.0]"
            )]
            let byte = v as u8;
            *dst = byte;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::layout::{CARD_H, place};

    fn pixel(pix: &[u8], stride: usize, scale: i32, x: i32, y: i32) -> [u8; 4] {
        let ux = usize::try_from(x * scale).expect("x >= 0");
        let uy = usize::try_from(y * scale).expect("y >= 0");
        let i = uy * stride + ux * 4;
        [pix[i], pix[i + 1], pix[i + 2], pix[i + 3]]
    }

    fn bgra(rgb: u32) -> [u8; 4] {
        let [_, r, g, b] = rgb.to_be_bytes();
        [b, g, r, 0xff]
    }

    #[test]
    fn draw_respects_bounds_rounding_and_accent_border_in_every_state() {
        let font = LabelFont::load();
        let col = Colors {
            base: 0x112233,
            shade: 0x101820,
            line: 0x203040,
            text: 0xffffff,
            dim: 0x555555,
            accent: 0x000044,
            accent2: 0xff0000,
            urgent: 0x00ff00,
        };

        let states = [
            (
                "normal",
                Model {
                    max: 150,
                    step: 5,
                    value: 100,
                    muted: false,
                    above_max: false,
                },
                col.accent,
            ),
            (
                "boosted",
                Model {
                    max: 150,
                    step: 5,
                    value: 120,
                    muted: false,
                    above_max: false,
                },
                col.accent2,
            ),
            (
                "muted",
                Model {
                    max: 150,
                    step: 5,
                    value: 60,
                    muted: true,
                    above_max: false,
                },
                col.urgent,
            ),
        ];

        for scale in [1, 2] {
            for (name, model, mark) in states {
                let w = 300 * scale;
                let h = 300 * scale;
                let stride = usize::try_from(w * 4).expect("stride fits usize");
                let mut pix = vec![0u8; stride * usize::try_from(h).expect("h fits usize")];
                let l = place(150, 10, 300, 300);

                {
                    let mut c = Canvas {
                        pix: &mut pix,
                        stride,
                        w,
                        h,
                        scale,
                    };
                    c.draw(l, model, col, &font);
                }

                // Nothing drawn outside l.card.
                for y in 0..300 {
                    for x in 0..300 {
                        if !l.card.contains(x, y) {
                            let p = pixel(&pix, stride, scale, x, y);
                            assert_eq!(
                                p[3], 0,
                                "scale {scale} {name}: drew outside card at ({x},{y})"
                            );
                        }
                    }
                }

                // Opaque interior and rounded transparent corner.
                assert_eq!(
                    pixel(
                        &pix,
                        stride,
                        scale,
                        l.card.min_x + 3,
                        l.card.min_y + CARD_H / 2
                    )[3],
                    255,
                    "scale {scale} {name}: card interior not opaque"
                );
                assert_ne!(
                    pixel(&pix, stride, scale, l.card.min_x, l.card.min_y)[3],
                    255,
                    "scale {scale} {name}: corner not rounded"
                );

                // 1-pixel accent border in every state (B, G, R, A in memory).
                let mid = l.card.min_y + CARD_H / 2;
                let border_px = pixel(&pix, stride, scale, l.card.min_x, mid);
                assert_eq!(
                    border_px,
                    bgra(col.accent),
                    "scale {scale} {name}: border pixel must be accent"
                );
                let inside_px = pixel(&pix, stride, scale, l.card.min_x + BORDER, mid);
                assert_eq!(
                    inside_px,
                    bgra(col.base),
                    "scale {scale} {name}: pixel inside border must be base"
                );

                // Label must have crisp full-coverage ink at the exact mark colour
                // (not only dim partial-coverage pixels).
                let want_mark = bgra(mark);
                let base_bgra = bgra(col.base);
                let mut label_ink = 0usize;
                let mut exact_mark = 0usize;
                for y in (l.label.min_y * scale)..(l.label.max_y * scale) {
                    for x in ((l.label.min_x + BORDER) * scale)..((l.label.max_x - BORDER) * scale)
                    {
                        let i =
                            usize::try_from(y).unwrap() * stride + usize::try_from(x).unwrap() * 4;
                        let px = [pix[i], pix[i + 1], pix[i + 2], pix[i + 3]];
                        if px != base_bgra {
                            label_ink += 1;
                        }
                        if px == want_mark {
                            exact_mark += 1;
                        }
                    }
                }
                assert!(
                    label_ink > 20,
                    "scale {scale} {name}: expected visible label glyphs, found only {label_ink} ink pixels"
                );
                let min_exact = usize::try_from(15 * scale * scale).unwrap();
                assert!(
                    exact_mark >= min_exact,
                    "scale {scale} {name}: label too soft — only {exact_mark} pixels hit full mark colour (want >= {min_exact})"
                );
            }
        }
    }
}
