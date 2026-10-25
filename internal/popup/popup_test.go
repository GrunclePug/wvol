package popup

import "testing"

func TestSigned(t *testing.T) {
	tests := []struct{ in, want float32 }{
		{0, 0}, {15, 15}, {1000.5, 1000.5},
		{16777186, -30}, // -30 as wlcl v1.1.2 decodes it
		{16777215, -1},
	}
	for _, tt := range tests {
		if got := signed(tt.in); got != tt.want {
			t.Errorf("signed(%v) = %v, want %v", tt.in, got, tt.want)
		}
	}
}
