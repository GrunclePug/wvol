use std::sync::LazyLock;

use ab_glyph::{Font, FontRef, OutlinedGlyph, PxScale, ScaleFont, point};

/// Embedded Fira Mono Medium TTF (SIL Open Font License 1.1; see `assets/FiraMono-LICENSE`).
const FONT_BYTES: &[u8] = include_bytes!("../../assets/FiraMono-Medium.ttf");

/// Font scale in surface pixels (`ascent - descent`).
///
/// Chosen so four uppercase characters (`"MUTE"`) stay well inside the 40px
/// card with crisp anti-aliased strokes at 1x, 2x, and higher HiDPI scales.
const FONT_PX_HEIGHT: f32 = 13.5;

static LABEL_FONT: LazyLock<FontRef<'static>> = LazyLock::new(|| {
    FontRef::try_from_slice(FONT_BYTES).expect("embedded FiraMono-Medium.ttf must parse")
});

/// Laid-out outlined glyphs ready to rasterize into buffer pixels, plus their
/// tight ink bounding box relative to `(0, 0)`.
pub struct LaidOutText {
    pub glyphs: Vec<OutlinedGlyph>,
    pub min_x: f32,
    pub max_x: f32,
    pub min_y: f32,
    pub max_y: f32,
}

#[cfg(test)]
impl LaidOutText {
    pub fn width(&self) -> f32 {
        (self.max_x - self.min_x).max(0.0)
    }

    pub fn height(&self) -> f32 {
        (self.max_y - self.min_y).max(0.0)
    }
}

/// Lays out `text` in buffer pixels for the given surface `scale` factor.
pub fn layout_text(text: &str, scale: i32) -> LaidOutText {
    let font = &*LABEL_FONT;
    let scale_f = f32::from(u16::try_from(scale.max(1)).unwrap_or(1));
    let px_scale = PxScale::from(FONT_PX_HEIGHT * scale_f);
    let scaled = font.as_scaled(px_scale);

    let mut glyphs = Vec::with_capacity(text.len());
    let mut pen_x = 0.0_f32;
    let mut prev_id = None;
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for ch in text.chars() {
        let id = font.glyph_id(ch);
        if let Some(prev) = prev_id {
            pen_x += scaled.kern(prev, id);
        }
        let glyph = id.with_scale_and_position(px_scale, point(pen_x, 0.0));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            min_x = min_x.min(bounds.min.x);
            max_x = max_x.max(bounds.max.x);
            min_y = min_y.min(bounds.min.y);
            max_y = max_y.max(bounds.max.y);
            glyphs.push(outlined);
        }
        pen_x += scaled.h_advance(id);
        prev_id = Some(id);
    }

    if glyphs.is_empty() {
        min_x = 0.0;
        max_x = 0.0;
        min_y = 0.0;
        max_y = 0.0;
    }

    LaidOutText {
        glyphs,
        min_x,
        max_x,
        min_y,
        max_y,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::layout::{CARD_W, LABEL_H};

    #[test]
    fn label_strings_fit_inside_card() {
        for scale in [1, 2] {
            let scale_f = f32::from(u16::try_from(scale).expect("scale fits u16"));
            for s in ["0", "50", "100", "150", "300", "MUTE"] {
                let laid = layout_text(s, scale);
                assert_eq!(
                    laid.glyphs.len(),
                    s.len(),
                    "scale {scale}: missing glyph in {s:?}"
                );
                let max_width =
                    f32::from(u16::try_from(CARD_W - 10).expect("width fits u16")) * scale_f;
                let max_height =
                    f32::from(u16::try_from(LABEL_H).expect("height fits u16")) * scale_f;
                assert!(
                    laid.width() <= max_width,
                    "scale {scale}: {s:?} width {:.2} exceeds {max_width:.2}",
                    laid.width()
                );
                assert!(
                    laid.height() <= max_height,
                    "scale {scale}: {s:?} height {:.2} exceeds {max_height:.2}",
                    laid.height()
                );
            }
        }
    }
}
