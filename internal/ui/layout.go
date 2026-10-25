package ui

import "image"

// Sizes of the card, in surface pixels.
const (
	CardW     = 40
	CardH     = 184
	pad       = 8
	labelH    = glyphH * fontPx
	trackW    = 6
	knobSize  = 14
	gap       = 14                                            // between the pointer and the card
	edge      = 4                                             // the least distance from the card to the output's edge
	trackSpan = CardH - pad - labelH - 2*pad - knobSize - pad // the knob fits at both ends
)

// Layout is where the card and its parts are, in surface pixels.
type Layout struct {
	Card  image.Rectangle
	Label image.Rectangle
	// Track runs from the knob's centre at the maximum (Min.Y) to its
	// centre at 0 (Max.Y).
	Track image.Rectangle
}

// Place puts the card under the pointer at (px, py) on a w×h output, or
// over it when the pointer is in the lower half, as when the bar is at the
// bottom.
func Place(px, py, w, h int) Layout {
	x := max(edge, min(w-CardW-edge, px-CardW/2))
	y := py + gap
	if py > h/2 {
		y = py - gap - CardH
	}
	y = max(edge, min(h-CardH-edge, y))
	card := image.Rect(x, y, x+CardW, y+CardH)

	label := image.Rect(card.Min.X, card.Min.Y+pad, card.Max.X, card.Min.Y+pad+labelH)
	cx := card.Min.X + CardW/2
	top := label.Max.Y + 2*pad + knobSize/2
	track := image.Rect(cx-trackW/2, top, cx-trackW/2+trackW, top+trackSpan)
	return Layout{Card: card, Label: label, Track: track}
}

// ValueAt is the volume the knob shows at height y.
func (l Layout) ValueAt(y, maxValue int) int {
	span := l.Track.Dy()
	v := (l.Track.Max.Y - y) * maxValue
	return (v + span/2) / span // rounded
}

// YFor is the height of the knob's centre at volume v.
func (l Layout) YFor(v, maxValue int) int {
	return l.Track.Max.Y - v*l.Track.Dy()/maxValue
}

// OnSlider reports whether (x, y) is where a press grabs the knob: the
// card below its label.
func (l Layout) OnSlider(x, y int) bool {
	p := image.Pt(x, y)
	return p.In(l.Card) && y >= l.Label.Max.Y+pad/2
}

// OnLabel reports whether (x, y) is on the label, which mutes.
func (l Layout) OnLabel(x, y int) bool {
	return image.Pt(x, y).In(l.Card) && y < l.Label.Max.Y+pad/2
}
