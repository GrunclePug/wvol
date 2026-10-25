package ui

import (
	"image"
	"math"
	"strconv"
)

// Colors are the theme colours the card uses, as 0xRRGGBB.
type Colors struct {
	Base, Shade, Line, Text, Dim, Accent, Accent2, Urgent uint32
}

// Canvas is a wl_shm ARGB8888 buffer: premultiplied, little-endian (B, G,
// R, A in memory), Scale buffer pixels to a surface pixel.
type Canvas struct {
	Pix    []byte
	Stride int
	W, H   int // in buffer pixels
	Scale  int
}

// Clear makes r, in surface pixels, fully transparent.
func (c Canvas) Clear(r image.Rectangle) {
	r = c.device(r)
	for y := r.Min.Y; y < r.Max.Y; y++ {
		row := c.Pix[y*c.Stride+r.Min.X*4 : y*c.Stride+r.Max.X*4]
		clear(row)
	}
}

// device turns surface pixels into buffer pixels, clipped to the buffer.
func (c Canvas) device(r image.Rectangle) image.Rectangle {
	k := c.Scale
	r = image.Rect(r.Min.X*k, r.Min.Y*k, r.Max.X*k, r.Max.Y*k)
	return r.Intersect(image.Rect(0, 0, c.W, c.H))
}

// Border is the card's border width, in surface pixels.
const Border = 1

// Draw paints the card for m at l. The rest of the buffer is left alone.
// The border is always the accent, like a focused window's in a tiling
// window manager; the label, fill and knob show boost and mute.
func (c Canvas) Draw(l Layout, m Model, col Colors) {
	mark, fill := col.Accent, col.Accent
	switch {
	case m.Muted:
		mark, fill = col.Urgent, col.Dim
	case m.Boosted():
		mark, fill = col.Accent2, col.Accent2
	}

	c.Clear(l.Card)
	c.roundRect(l.Card, 8, col.Accent)
	c.roundRect(l.Card.Inset(Border), 8-Border, col.Base)

	text := "MUTE"
	if !m.Muted {
		text = strconv.Itoa(m.Value)
	}
	x := l.Label.Min.X + (l.Label.Dx()-textWidth(text))/2
	c.text(text, x, l.Label.Min.Y, mark)

	// The trough runs past the knob's centre at both ends by half a knob,
	// so the knob never sticks out of it.
	trough := image.Rect(l.Track.Min.X, l.Track.Min.Y-knobSize/2, l.Track.Max.X, l.Track.Max.Y+knobSize/2)
	c.roundRect(trough, 3, col.Line)
	c.roundRect(trough.Inset(1), 2, col.Shade)
	ky := l.YFor(m.Value, m.Max)
	c.roundRect(image.Rect(trough.Min.X, ky, trough.Max.X, trough.Max.Y), 3, fill)

	if m.Max > 100 {
		ny := l.YFor(100, m.Max)
		cx := l.Track.Min.X + trackW/2
		c.roundRect(image.Rect(cx-7, ny-1, cx+7, ny+1), 0, col.Text)
	}

	knob := image.Rect(0, 0, knobSize, knobSize).Add(image.Pt(l.Track.Min.X+trackW/2-knobSize/2, ky-knobSize/2))
	c.roundRect(knob, 4, mark)
	c.roundRect(knob.Inset(1), 3, col.Text)
}

// text draws s with its top left at (x, y), in surface pixels.
func (c Canvas) text(s string, x, y int, rgb uint32) {
	for _, r := range s {
		g := glyphs[r]
		for gy, row := range g {
			for gx, on := range row {
				if on == '#' {
					px := image.Rect(x+gx*fontPx, y+gy*fontPx, x+(gx+1)*fontPx, y+(gy+1)*fontPx)
					c.roundRect(px, 0, rgb)
				}
			}
		}
		x += advance
	}
}

// roundRect fills r, in surface pixels, with corners of the given radius,
// antialiased.
func (c Canvas) roundRect(r image.Rectangle, radius int, rgb uint32) {
	d := c.device(r)
	k := float64(c.Scale)
	rad := float64(radius) * k
	x0, y0 := float64(r.Min.X)*k, float64(r.Min.Y)*k
	x1, y1 := float64(r.Max.X)*k, float64(r.Max.Y)*k
	for y := d.Min.Y; y < d.Max.Y; y++ {
		for x := d.Min.X; x < d.Max.X; x++ {
			a := 1.0
			if rad > 0 {
				// Distance from the pixel's centre to the nearest corner's
				// centre, where it is in a corner.
				px, py := float64(x)+0.5, float64(y)+0.5
				cx := math.Max(x0+rad, math.Min(x1-rad, px))
				cy := math.Max(y0+rad, math.Min(y1-rad, py))
				dist := math.Hypot(px-cx, py-cy)
				a = math.Max(0, math.Min(1, rad-dist+0.5))
			}
			if a > 0 {
				c.blend(x, y, rgb, a)
			}
		}
	}
}

// blend draws an opaque colour over the pixel with coverage a.
func (c Canvas) blend(x, y int, rgb uint32, a float64) {
	i := y*c.Stride + x*4
	p := c.Pix[i : i+4 : i+4]
	src := [4]float64{float64(rgb & 0xff), float64(rgb >> 8 & 0xff), float64(rgb >> 16 & 0xff), 255}
	for j := range p {
		p[j] = uint8(src[j]*a + float64(p[j])*(1-a) + 0.5)
	}
}
