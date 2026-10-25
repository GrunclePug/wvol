package ui

import (
	"image"
	"testing"
)

func TestClamp(t *testing.T) {
	m := Model{Max: 150, Step: 5}
	tests := []struct{ in, want int }{
		{-10, 0}, {0, 0}, {95, 95}, {96, 100}, {100, 100}, {104, 100}, {105, 105}, {160, 150},
	}
	for _, tt := range tests {
		if got := m.Clamp(tt.in); got != tt.want {
			t.Errorf("Clamp(%d) = %d, want %d", tt.in, got, tt.want)
		}
	}
	// Without room above 100, there's nothing to snap to.
	if got := (Model{Max: 100}).Clamp(97); got != 97 {
		t.Errorf("with max 100, Clamp(97) = %d", got)
	}
}

func TestNudge(t *testing.T) {
	// 97 is in the snap zone, so the step from 92 lands on 100.
	m := Model{Max: 150, Step: 5, Value: 92}
	for _, want := range []int{100, 105, 110} {
		m.Nudge(1)
		if m.Value != want {
			t.Fatalf("Nudge(1) = %d, want %d", m.Value, want)
		}
	}
	m.Value = 148
	m.Nudge(1)
	if m.Value != 150 || m.Nudge(1) {
		t.Errorf("at the top: %d, and Nudge reported a change", m.Value)
	}
	m.Muted = true
	if !m.Set(150) || m.Muted {
		t.Error("setting the same volume while muted must unmute and count as a change")
	}
}

func TestPlace(t *testing.T) {
	tests := []struct {
		name         string
		px, py, w, h int
		want         image.Point // the card's top left
	}{
		{"under the pointer", 1000, 11, 1920, 1080, image.Pt(1000-CardW/2, 11+gap)},
		{"kept on the output", 1915, 11, 1920, 1080, image.Pt(1920-CardW-edge, 11+gap)},
		{"over a bottom bar", 500, 1070, 1920, 1080, image.Pt(500-CardW/2, 1070-gap-CardH)},
	}
	for _, tt := range tests {
		l := Place(tt.px, tt.py, tt.w, tt.h)
		if l.Card.Min != tt.want || l.Card.Dx() != CardW || l.Card.Dy() != CardH {
			t.Errorf("%s: card %v, want at %v", tt.name, l.Card, tt.want)
		}
		if !l.Track.In(l.Card) || !l.Label.In(l.Card) {
			t.Errorf("%s: track %v or label %v outside card %v", tt.name, l.Track, l.Label, l.Card)
		}
	}
}

// ValueAt and YFor are each other's inverse along the track.
func TestTrack(t *testing.T) {
	l := Place(500, 10, 1920, 1080)
	for v := 0; v <= 150; v++ {
		if got := l.ValueAt(l.YFor(v, 150), 150); got < v-1 || got > v+1 {
			t.Errorf("ValueAt(YFor(%d)) = %d", v, got)
		}
	}
	if l.YFor(150, 150) != l.Track.Min.Y || l.YFor(0, 150) != l.Track.Max.Y {
		t.Error("the ends of the track are not 150 and 0")
	}
	mid := l.Card.Min.X + CardW/2
	if !l.OnLabel(mid, l.Label.Min.Y) || l.OnSlider(mid, l.Label.Min.Y) {
		t.Error("the label is not the label")
	}
	if !l.OnSlider(mid, l.YFor(50, 150)) || l.OnLabel(mid, l.YFor(50, 150)) {
		t.Error("the track is not the slider")
	}
	if l.OnSlider(l.Card.Max.X+1, l.YFor(50, 150)) {
		t.Error("outside the card counts as the slider")
	}
}

// Draw paints inside the card only, opaque at its middle, and leaves its
// rounded corners partly see-through. A boosted card keeps the accent
// border.
func TestDraw(t *testing.T) {
	for _, scale := range []int{1, 2} {
		w, h := 300*scale, 300*scale
		c := Canvas{Pix: make([]byte, w*h*4), Stride: w * 4, W: w, H: h, Scale: scale}
		l := Place(150, 10, 300, 300)
		c.Draw(l, Model{Max: 150, Step: 5, Value: 120}, Colors{Base: 0x112233, Accent: 0x000044, Accent2: 0xff0000})
		alpha := func(x, y int) byte { return c.Pix[(y*scale)*c.Stride+(x*scale)*4+3] }
		for y := range 300 {
			for x := range 300 {
				if !image.Pt(x, y).In(l.Card) && alpha(x, y) != 0 {
					t.Fatalf("scale %d: drew outside the card at %d,%d", scale, x, y)
				}
			}
		}
		if alpha(l.Card.Min.X+3, l.Card.Min.Y+CardH/2) != 255 {
			t.Errorf("scale %d: card not opaque", scale)
		}
		if a := alpha(l.Card.Min.X, l.Card.Min.Y); a == 255 {
			t.Errorf("scale %d: corner not rounded", scale)
		}
		// The border is the accent whatever the state, Border wide, with the
		// card's base inside it (B, G, R in memory).
		px := func(x, y int) []byte {
			i := y*scale*c.Stride + x*scale*4
			return c.Pix[i : i+4]
		}
		mid := l.Card.Min.Y + CardH/2
		if p := px(l.Card.Min.X, mid); p[0] != 0x44 || p[2] != 0 {
			t.Errorf("scale %d: border pixel %v, want accent", scale, p)
		}
		if p := px(l.Card.Min.X+Border, mid); p[0] != 0x33 || p[2] != 0x11 {
			t.Errorf("scale %d: pixel inside the border %v, want base", scale, p)
		}
	}
}

func TestTextWidth(t *testing.T) {
	for _, s := range []string{"0", "100", "150", "300", "MUTE"} {
		// At least 4 pixels between the text and the 2-pixel frame.
		if w := textWidth(s); w > CardW-12 {
			t.Errorf("%q is %d wide, the card has room for %d", s, w, CardW-12)
		}
		for _, r := range s {
			if _, ok := glyphs[r]; !ok {
				t.Errorf("no glyph for %q", r)
			}
		}
	}
	for r, g := range glyphs {
		for _, row := range g {
			if len(row) != glyphW {
				t.Errorf("glyph %q has a row %d wide", r, len(row))
			}
		}
	}
}
