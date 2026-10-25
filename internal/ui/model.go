// Package ui is wvol's slider: its state, where its parts are, and how it
// is drawn. It knows nothing about Wayland or the audio server.
package ui

// Snap is how close to 100% a value snaps to it.
const Snap = 4

// Model is the slider's state: the volume in percent and whether it's muted.
type Model struct {
	Max   int // the highest volume, in percent
	Step  int // what a scroll notch or key press changes it by
	Value int
	Muted bool
}

// Clamp keeps v between 0 and Max, and snaps it to 100 when it's within
// Snap of it, so 100% is easy to hit and to come back to.
func (m Model) Clamp(v int) int {
	v = max(0, min(m.Max, v))
	if m.Max > 100 && v >= 100-Snap && v <= 100+Snap {
		return 100
	}
	return v
}

// Set changes the volume, unmuting, and reports whether anything changed.
func (m *Model) Set(v int) bool {
	v = m.Clamp(v)
	if v == m.Value && !m.Muted {
		return false
	}
	m.Value, m.Muted = v, false
	return true
}

// Nudge changes the volume by n steps. A step that lands inside the snap
// zone goes to 100, and the next one leaves it again.
func (m *Model) Nudge(n int) bool {
	return m.Set(m.Value + n*m.Step)
}

// Boosted reports whether the volume is above 100%.
func (m Model) Boosted() bool { return m.Value > 100 }
