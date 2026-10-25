package instance

import (
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"
)

func TestAcquire(t *testing.T) {
	path := filepath.Join(t.TempDir(), "x.lock")
	l, err := acquire(path)
	if err != nil {
		t.Fatal(err)
	}
	data, _ := os.ReadFile(path)
	if strings.TrimSpace(string(data)) != strconv.Itoa(os.Getpid()) {
		t.Errorf("lock file holds %q", data)
	}
	l.Release()
	l, err = acquire(path)
	if err != nil {
		t.Fatalf("after release: %v", err)
	}
	l.Release()
}

// A second copy stops the first: here flock, holding the lock while its
// command runs (-o: the command itself doesn't hold it).
func TestAcquireStopsTheRunningCopy(t *testing.T) {
	path := filepath.Join(t.TempDir(), "x.lock")
	cmd := exec.Command("flock", "-o", path, "sleep", "5")
	if err := cmd.Start(); err != nil {
		t.Skip("flock not available:", err)
	}
	deadline := time.Now().Add(5 * time.Second)
	for exec.Command("flock", "-n", path, "true").Run() == nil {
		if time.Now().After(deadline) {
			t.Fatal("flock never took the lock")
		}
		time.Sleep(10 * time.Millisecond)
	}
	if err := os.WriteFile(path, []byte(strconv.Itoa(cmd.Process.Pid)+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := acquire(path); !errors.Is(err, ErrRunning) {
		t.Fatalf("acquire = %v, want ErrRunning", err)
	}
	if err := cmd.Wait(); err == nil {
		t.Error("the running copy wasn't stopped")
	}
}
