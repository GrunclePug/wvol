package theme

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestLoad(t *testing.T) {
	path := filepath.Join(t.TempDir(), "colors.css")
	css := "/* a theme */\n@define-color base          #000001;\n@define-color accent2 #abcdef;\n@define-color accent_fg #ffffff;\n"
	if err := os.WriteFile(path, []byte(css), 0o644); err != nil {
		t.Fatal(err)
	}
	c, err := Load(path)
	if err != nil {
		t.Fatal(err)
	}
	if c.Base != 0x000001 || c.Accent2 != 0xabcdef || c.Accent != Default.Accent {
		t.Errorf("got %+v", c)
	}

	if err := os.WriteFile(path, []byte("@define-color accent red;\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := Load(path); err == nil || !strings.Contains(err.Error(), "colors.css:1: accent") {
		t.Errorf("bad colour: %v", err)
	}
}
