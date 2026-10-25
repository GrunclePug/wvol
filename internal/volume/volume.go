// Package volume reads and sets the default output's volume through
// WirePlumber's wpctl.
package volume

import (
	"errors"
	"fmt"
	"math"
	"os/exec"
	"strconv"
	"strings"
)

const sink = "@DEFAULT_AUDIO_SINK@"

// State is a volume in percent and whether the output is muted.
type State struct {
	Value int
	Muted bool
}

// Get returns the default output's state.
func Get() (State, error) {
	out, err := exec.Command("wpctl", "get-volume", sink).Output()
	if err != nil {
		return State{}, fmt.Errorf("wpctl get-volume: %w", err)
	}
	return parse(string(out))
}

// parse reads wpctl's "Volume: 0.45" or "Volume: 0.45 [MUTED]".
func parse(out string) (State, error) {
	f := strings.Fields(out)
	if len(f) < 2 || f[0] != "Volume:" {
		return State{}, fmt.Errorf("wpctl get-volume: unexpected output %q", strings.TrimSpace(out))
	}
	v, err := strconv.ParseFloat(f[1], 64)
	if err != nil {
		return State{}, fmt.Errorf("wpctl get-volume: %q is not a volume", f[1])
	}
	return State{Value: int(math.Round(v * 100)), Muted: strings.Contains(out, "[MUTED]")}, nil
}

// Setter applies states in the background, one wpctl at a time. When
// states come faster than wpctl runs, as while dragging, only the latest
// is applied.
type Setter struct {
	max     int
	pending chan State
	done    chan struct{}
	err     error // the first failure, read after done
}

// NewSetter starts a setter for a device now in state cur, allowing
// volumes up to max percent.
func NewSetter(cur State, max int) *Setter {
	s := &Setter{max: max, pending: make(chan State, 1), done: make(chan struct{})}
	go s.run(cur)
	return s
}

// Set asks for st, replacing a state that hasn't been applied yet. It never
// blocks: only one goroutine calls it.
func (s *Setter) Set(st State) {
	select {
	case <-s.pending:
	default:
	}
	s.pending <- st
}

// Close applies the last state asked for and waits for it, returning the
// first error.
func (s *Setter) Close() error {
	close(s.pending)
	<-s.done
	return s.err
}

func (s *Setter) run(cur State) {
	defer close(s.done)
	for st := range s.pending {
		if err := s.apply(cur, st); err != nil {
			s.err = errors.Join(s.err, err)
			continue
		}
		cur = st
	}
}

// apply runs wpctl for what differs between cur and st. Unmuting comes
// after the new volume, so a muted output never plays at the old one.
func (s *Setter) apply(cur, st State) error {
	if st.Value != cur.Value {
		limit := strconv.FormatFloat(float64(s.max)/100, 'f', 2, 64)
		level := strconv.FormatFloat(float64(st.Value)/100, 'f', 2, 64)
		if out, err := exec.Command("wpctl", "set-volume", "-l", limit, sink, level).CombinedOutput(); err != nil {
			return fmt.Errorf("wpctl set-volume: %w: %s", err, strings.TrimSpace(string(out)))
		}
	}
	if st.Muted != cur.Muted {
		mute := "0"
		if st.Muted {
			mute = "1"
		}
		if out, err := exec.Command("wpctl", "set-mute", sink, mute).CombinedOutput(); err != nil {
			return fmt.Errorf("wpctl set-mute: %w: %s", err, strings.TrimSpace(string(out)))
		}
	}
	return nil
}
