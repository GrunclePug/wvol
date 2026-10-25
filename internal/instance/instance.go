// Package instance keeps one copy of a program running per user: starting
// it again stops the one that's running instead.
package instance

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"syscall"
)

// ErrRunning means another copy was running and has been told to stop.
var ErrRunning = errors.New("already running")

// Lock is held by the running copy.
type Lock struct{ f *os.File }

// Acquire takes the lock for name in $XDG_RUNTIME_DIR. If another copy
// holds it, that copy gets SIGTERM and Acquire returns ErrRunning.
func Acquire(name string) (*Lock, error) {
	dir := os.Getenv("XDG_RUNTIME_DIR")
	if dir == "" {
		return nil, errors.New("XDG_RUNTIME_DIR is not set")
	}
	return acquire(filepath.Join(dir, name+".lock"))
}

func acquire(path string) (*Lock, error) {
	f, err := os.OpenFile(path, os.O_RDWR|os.O_CREATE, 0o600)
	if err != nil {
		return nil, err
	}
	// The lock goes with the process, so a crashed copy never leaves a
	// stale one behind.
	if err := syscall.Flock(int(f.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		defer f.Close()
		if !errors.Is(err, syscall.EWOULDBLOCK) {
			return nil, fmt.Errorf("lock %s: %w", path, err)
		}
		var pid int
		if _, err := fmt.Fscan(f, &pid); err != nil || pid <= 0 {
			return nil, fmt.Errorf("%s is locked but holds no pid", path)
		}
		if err := syscall.Kill(pid, syscall.SIGTERM); err != nil && !errors.Is(err, syscall.ESRCH) {
			return nil, fmt.Errorf("stop the running copy (pid %d): %w", pid, err)
		}
		return nil, ErrRunning
	}
	if err := f.Truncate(0); err != nil {
		f.Close()
		return nil, err
	}
	if _, err := fmt.Fprintf(f, "%d\n", os.Getpid()); err != nil {
		f.Close()
		return nil, err
	}
	return &Lock{f}, nil
}

// Release gives the lock up. The pid stays in the file until the next copy
// takes the lock and replaces it.
func (l *Lock) Release() {
	_ = l.f.Close()
}
