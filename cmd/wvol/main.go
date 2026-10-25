// Command wvol is a volume slider that drops down where you click, for
// Wayland bars.
package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io/fs"
	"log/slog"
	"os"
	"os/signal"
	"path/filepath"
	"syscall"

	"github.com/grunclepug/wvol/internal/instance"
	"github.com/grunclepug/wvol/internal/popup"
	"github.com/grunclepug/wvol/internal/theme"
	"github.com/grunclepug/wvol/internal/ui"
	"github.com/grunclepug/wvol/internal/volume"
)

var Version = "dev"

func main() {
	if err := run(); err != nil {
		slog.Error(err.Error())
		os.Exit(1)
	}
}

func run() error {
	var (
		maxVol  = flag.Int("max", 150, "highest volume in percent, 100 to 300")
		step    = flag.Int("step", 5, "percent a scroll notch or key press changes it by")
		colors  = flag.String("colors", "", "colors.css to take the theme from (default $XDG_CONFIG_HOME/theme/colors.css)")
		version = flag.Bool("version", false, "print the version and exit")
	)
	flag.Parse()
	switch {
	case *version:
		fmt.Println("wvol", Version)
		return nil
	case flag.NArg() > 0:
		return fmt.Errorf("unexpected argument %q", flag.Arg(0))
	case *maxVol < 100 || *maxVol > 300:
		return fmt.Errorf("-max: %d is not from 100 to 300", *maxVol)
	case *step < 1 || *step > 50:
		return fmt.Errorf("-step: %d is not from 1 to 50", *step)
	}

	col, err := loadColors(*colors)
	if err != nil {
		return err
	}

	// Run again while it's open, as by clicking the bar, closes it.
	lock, err := instance.Acquire("wvol")
	if errors.Is(err, instance.ErrRunning) {
		return nil
	}
	if err != nil {
		return err
	}
	defer lock.Release()

	cur, err := volume.Get()
	if err != nil {
		return err
	}
	setter := volume.NewSetter(cur, *maxVol)

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()
	runErr := popup.Run(ctx, popup.Options{
		Model:  ui.Model{Max: *maxVol, Step: *step, Value: min(cur.Value, *maxVol), Muted: cur.Muted},
		Colors: col,
		Set:    setter.Set,
	})
	return errors.Join(runErr, setter.Close())
}

// loadColors reads the theme. Without -colors, a missing default file
// means the built-in colours.
func loadColors(path string) (ui.Colors, error) {
	explicit := path != ""
	if !explicit {
		dir := os.Getenv("XDG_CONFIG_HOME")
		if dir == "" {
			home, err := os.UserHomeDir()
			if err != nil {
				return theme.Default, nil
			}
			dir = filepath.Join(home, ".config")
		}
		path = filepath.Join(dir, "theme", "colors.css")
	}
	col, err := theme.Load(path)
	if errors.Is(err, fs.ErrNotExist) && !explicit {
		return theme.Default, nil
	}
	return col, err
}
