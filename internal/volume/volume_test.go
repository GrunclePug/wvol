package volume

import "testing"

func TestParse(t *testing.T) {
	tests := []struct {
		out  string
		want State
	}{
		{"Volume: 0.45\n", State{45, false}},
		{"Volume: 1.20 [MUTED]\n", State{120, true}},
		{"Volume: 0.07\n", State{7, false}},
	}
	for _, tt := range tests {
		if got, err := parse(tt.out); err != nil || got != tt.want {
			t.Errorf("parse(%q) = %+v, %v; want %+v", tt.out, got, err, tt.want)
		}
	}
	for _, bad := range []string{"", "Volume:", "Volume: loud", "Error: no sink"} {
		if _, err := parse(bad); err == nil {
			t.Errorf("parse(%q): no error", bad)
		}
	}
}
