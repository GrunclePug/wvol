// Package theme reads the card's colours from a GTK-style colors.css, the
// @define-color lines a bar's stylesheet imports.
package theme

import (
	"bufio"
	"fmt"
	"os"
	"strconv"
	"strings"

	"github.com/grunclepug/wvol/internal/ui"
)

// Default is stream's h2o theme, used for any colour the file lacks.
var Default = ui.Colors{
	Base: 0x0b1826, Shade: 0x132536, Line: 0x1f3a52, Text: 0xe6f1fa,
	Dim: 0x8eabc4, Accent: 0x3fa9f5, Accent2: 0x8fe3f0, Urgent: 0xf2707a,
}

// Load reads the colours from path over the defaults. Colours are
// "@define-color <name> #rrggbb;"; names other than base, shade, line,
// text, dim, accent, accent2 and urgent are ignored.
func Load(path string) (ui.Colors, error) {
	c := Default
	f, err := os.Open(path)
	if err != nil {
		return c, err
	}
	defer f.Close()

	fields := map[string]*uint32{
		"base": &c.Base, "shade": &c.Shade, "line": &c.Line, "text": &c.Text,
		"dim": &c.Dim, "accent": &c.Accent, "accent2": &c.Accent2, "urgent": &c.Urgent,
	}
	sc := bufio.NewScanner(f)
	for n := 1; sc.Scan(); n++ {
		rest, ok := strings.CutPrefix(strings.TrimSpace(sc.Text()), "@define-color")
		if !ok {
			continue
		}
		words := strings.Fields(strings.TrimSuffix(strings.TrimSpace(rest), ";"))
		if len(words) != 2 {
			continue
		}
		dst, ok := fields[words[0]]
		if !ok {
			continue
		}
		hex, ok := strings.CutPrefix(words[1], "#")
		v, err := strconv.ParseUint(hex, 16, 32)
		if !ok || len(hex) != 6 || err != nil {
			return c, fmt.Errorf("%s:%d: %s: %q is not a #rrggbb colour", path, n, words[0], words[1])
		}
		*dst = uint32(v)
	}
	if err := sc.Err(); err != nil {
		return c, fmt.Errorf("read %s: %w", path, err)
	}
	return c, nil
}
