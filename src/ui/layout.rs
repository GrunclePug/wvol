/// Card and control geometry in surface pixels.
pub const CARD_W: i32 = 40;
pub const CARD_H: i32 = 184;
pub const PAD: i32 = 8;
pub const LABEL_H: i32 = 11;
pub const TRACK_W: i32 = 6;
pub const KNOB_SIZE: i32 = 14;
/// Vertical gap between the pointer and the card.
pub const GAP: i32 = 14;
/// Minimum distance from the card to the output's edge.
pub const EDGE: i32 = 4;
/// Track travel distance so the knob fits inside the card at both ends.
const TRACK_SPAN: i32 = CARD_H - PAD - LABEL_H - 2 * PAD - KNOB_SIZE - PAD;

/// Half-open integer rectangle `[min_x, max_x) x [min_y, max_y)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub min_x: i32,
    pub min_y: i32,
    pub max_x: i32,
    pub max_y: i32,
}

impl Rect {
    pub const fn new(min_x: i32, min_y: i32, max_x: i32, max_y: i32) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    pub const fn width(self) -> i32 {
        if self.max_x > self.min_x {
            self.max_x - self.min_x
        } else {
            0
        }
    }

    pub const fn height(self) -> i32 {
        if self.max_y > self.min_y {
            self.max_y - self.min_y
        } else {
            0
        }
    }

    pub const fn is_empty(self) -> bool {
        self.min_x >= self.max_x || self.min_y >= self.max_y
    }

    pub const fn contains(self, x: i32, y: i32) -> bool {
        x >= self.min_x && x < self.max_x && y >= self.min_y && y < self.max_y
    }

    #[cfg(test)]
    pub const fn contains_rect(self, inner: Self) -> bool {
        if inner.is_empty() {
            return true;
        }
        self.min_x <= inner.min_x
            && inner.max_x <= self.max_x
            && self.min_y <= inner.min_y
            && inner.max_y <= self.max_y
    }

    pub const fn inset(self, n: i32) -> Self {
        let r = Self::new(
            self.min_x + n,
            self.min_y + n,
            self.max_x - n,
            self.max_y - n,
        );
        if r.is_empty() {
            Self::new(0, 0, 0, 0)
        } else {
            r
        }
    }

    pub const fn intersect(self, other: Self) -> Self {
        let min_x = if self.min_x > other.min_x {
            self.min_x
        } else {
            other.min_x
        };
        let min_y = if self.min_y > other.min_y {
            self.min_y
        } else {
            other.min_y
        };
        let max_x = if self.max_x < other.max_x {
            self.max_x
        } else {
            other.max_x
        };
        let max_y = if self.max_y < other.max_y {
            self.max_y
        } else {
            other.max_y
        };
        let r = Self::new(min_x, min_y, max_x, max_y);
        if r.is_empty() {
            Self::new(0, 0, 0, 0)
        } else {
            r
        }
    }

    pub const fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let min_x = if self.min_x < other.min_x {
            self.min_x
        } else {
            other.min_x
        };
        let min_y = if self.min_y < other.min_y {
            self.min_y
        } else {
            other.min_y
        };
        let max_x = if self.max_x > other.max_x {
            self.max_x
        } else {
            other.max_x
        };
        let max_y = if self.max_y > other.max_y {
            self.max_y
        } else {
            other.max_y
        };
        Self::new(min_x, min_y, max_x, max_y)
    }
}

/// Positions of the card and its interactive sub-regions, in surface pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Layout {
    pub card: Rect,
    pub label: Rect,
    /// Runs from the knob's centre at maximum (`min_y`) to its centre at 0 (`max_y`).
    pub track: Rect,
}

/// Places the card under the pointer at `(px, py)` on a `w x h` output, or
/// above it when the pointer is in the lower half (such as a bottom bar),
/// clamped to output bounds (relaxing [`EDGE`] if the output is tight).
pub fn place(px: i32, py: i32, w: i32, h: i32) -> Layout {
    let edge_x = EDGE.min(((w - CARD_W) / 2).max(0));
    let edge_y = EDGE.min(((h - CARD_H) / 2).max(0));
    let x = (px - CARD_W / 2)
        .min((w - CARD_W - edge_x).max(0))
        .max(edge_x);
    let raw_y = if py > h / 2 {
        py - GAP - CARD_H
    } else {
        py + GAP
    };
    let y = raw_y.min((h - CARD_H - edge_y).max(0)).max(edge_y);

    let card = Rect::new(x, y, x + CARD_W, y + CARD_H);
    let label = Rect::new(
        card.min_x,
        card.min_y + PAD,
        card.max_x,
        card.min_y + PAD + LABEL_H,
    );
    let cx = card.min_x + CARD_W / 2;
    let top = label.max_y + 2 * PAD + KNOB_SIZE / 2;
    let track = Rect::new(
        cx - TRACK_W / 2,
        top,
        cx - TRACK_W / 2 + TRACK_W,
        top + TRACK_SPAN,
    );
    Layout { card, label, track }
}

impl Layout {
    /// Volume corresponding to vertical surface coordinate `y`.
    pub fn value_at(&self, y: i32, max_value: i32) -> i32 {
        let span = i64::from(self.track.height());
        if span <= 0 {
            return 0;
        }
        let numer = i64::from(self.track.max_y - y) * i64::from(max_value);
        let rounded = if numer >= 0 {
            (numer + span / 2) / span
        } else {
            (numer - span / 2) / span
        };
        i32::try_from(rounded.clamp(i64::from(i32::MIN), i64::from(i32::MAX)))
            .expect("clamped to i32 range")
    }

    /// Surface Y coordinate of the knob's centre at volume `v`.
    pub fn y_for(&self, v: i32, max_value: i32) -> i32 {
        if max_value <= 0 {
            return self.track.max_y;
        }
        let offset = i64::from(v) * i64::from(self.track.height()) / i64::from(max_value);
        let offset = i32::try_from(offset).unwrap_or(0);
        self.track.max_y - offset
    }

    /// Reports whether `(x, y)` is inside the card's slider region (below the label).
    pub fn on_slider(&self, x: i32, y: i32) -> bool {
        self.card.contains(x, y) && y >= self.label.max_y + PAD / 2
    }

    /// Reports whether `(x, y)` is on the mute/unmute percentage label.
    pub fn on_label(&self, x: i32, y: i32) -> bool {
        self.card.contains(x, y) && y < self.label.max_y + PAD / 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_positions_and_clamps() {
        let cases = [
            (
                "under pointer",
                1000,
                11,
                1920,
                1080,
                (1000 - CARD_W / 2, 11 + GAP),
            ),
            (
                "clamped to right edge",
                1915,
                11,
                1920,
                1080,
                (1920 - CARD_W - EDGE, 11 + GAP),
            ),
            ("clamped to left edge", 2, 11, 1920, 1080, (EDGE, 11 + GAP)),
            (
                "over bottom bar",
                500,
                1070,
                1920,
                1080,
                (500 - CARD_W / 2, 1070 - GAP - CARD_H),
            ),
            (
                "tight output relaxes edge margin",
                20,
                10,
                CARD_W + 2,
                CARD_H + 2,
                (1, 1),
            ),
            (
                "exact card size fits at origin",
                20,
                10,
                CARD_W,
                CARD_H,
                (0, 0),
            ),
            ("tiny output never panics", 5, 5, 20, 20, (0, 0)),
        ];

        for (name, px, py, w, h, (want_x, want_y)) in cases {
            let l = place(px, py, w, h);
            assert_eq!((l.card.min_x, l.card.min_y), (want_x, want_y), "{name}");
            assert_eq!(
                (l.card.width(), l.card.height()),
                (CARD_W, CARD_H),
                "{name}"
            );
            assert!(l.card.contains_rect(l.label), "{name}: label outside card");
            assert!(l.card.contains_rect(l.track), "{name}: track outside card");
            if w >= CARD_W && h >= CARD_H {
                assert!(
                    Rect::new(0, 0, w, h).contains_rect(l.card),
                    "{name}: card {:?} clipped outside {w}x{h}",
                    l.card
                );
            }
        }
    }

    #[test]
    fn track_roundtrip_and_hit_testing() {
        let l = place(500, 10, 1920, 1080);
        for v in 0..=150 {
            let got = l.value_at(l.y_for(v, 150), 150);
            assert!(
                (v - 1..=v + 1).contains(&got),
                "value_at(y_for({v})) = {got}"
            );
        }
        assert_eq!(l.y_for(150, 150), l.track.min_y);
        assert_eq!(l.y_for(0, 150), l.track.max_y);

        let mid = l.card.min_x + CARD_W / 2;
        assert!(l.on_label(mid, l.label.min_y));
        assert!(!l.on_slider(mid, l.label.min_y));

        let mid_track_y = l.y_for(50, 150);
        assert!(l.on_slider(mid, mid_track_y));
        assert!(!l.on_label(mid, mid_track_y));

        assert!(!l.on_slider(l.card.max_x + 1, mid_track_y));
        assert!(!l.on_label(l.card.max_x + 1, l.label.min_y));
    }

    #[test]
    fn rect_union_and_intersect() {
        let empty = Rect::default();
        let a = Rect::new(10, 20, 50, 80);
        let b = Rect::new(40, 10, 60, 40);

        assert_eq!(empty.union(a), a);
        assert_eq!(a.union(empty), a);
        assert_eq!(a.union(b), Rect::new(10, 10, 60, 80));
        assert_eq!(a.intersect(b), Rect::new(40, 20, 50, 40));
        assert!(a.intersect(Rect::new(100, 100, 120, 120)).is_empty());
    }
}
