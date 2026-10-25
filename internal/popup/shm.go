package popup

import (
	"context"
	"fmt"
	"image"
	"os"
	"syscall"

	"github.com/grunclepug/wvol/internal/proto"
)

// buffer is a wl_shm buffer the size of the surface. The compositor reads
// it until it releases it, so drawing alternates between two.
type buffer struct {
	proto.WlBufferStub

	obj       proto.WlBuffer
	pix       []byte
	w, h      int // in buffer pixels
	stride    int
	busy      bool
	destroyed bool            // dropped while the compositor still held it
	drawn     image.Rectangle // the card in it, in surface pixels, so it can be cleared
}

// freeBuffer returns a buffer the compositor isn't reading, making one if
// both are in use.
func (p *popup) freeBuffer() (*buffer, error) {
	for _, b := range p.bufs {
		if !b.busy {
			return b, nil
		}
	}
	b, err := p.newBuffer(p.w*p.scale, p.h*p.scale)
	if err != nil {
		return nil, err
	}
	p.bufs = append(p.bufs, b)
	return b, nil
}

func (p *popup) newBuffer(w, h int) (*buffer, error) {
	stride := w * 4
	size := stride * h
	fd, err := shmFile()
	if err != nil {
		return nil, err
	}
	if err := syscall.Ftruncate(fd, int64(size)); err != nil {
		_ = syscall.Close(fd)
		return nil, fmt.Errorf("ftruncate: %w", err)
	}
	pix, err := syscall.Mmap(fd, 0, size, syscall.PROT_READ|syscall.PROT_WRITE, syscall.MAP_SHARED)
	if err != nil {
		_ = syscall.Close(fd)
		return nil, fmt.Errorf("mmap: %w", err)
	}
	// The pool request takes the descriptor over; the mapping outlives it.
	pool := p.shm.CreatePool(fd, int32(size))
	b := &buffer{pix: pix, w: w, h: h, stride: stride}
	b.obj = pool.CreateBuffer(0, int32(w), int32(h), int32(stride), proto.WlShmFormatArgb8888)
	b.obj.SetUserData(b)
	pool.Destroy()
	return b, nil
}

func (b *buffer) HandleWlBufferRelease(ctx context.Context) {
	b.busy = false
	if b.destroyed {
		b.free()
	}
}

// destroy drops the buffer, now or once the compositor releases it.
func (b *buffer) destroy() {
	if b.busy {
		b.destroyed = true
		return
	}
	b.free()
}

func (b *buffer) free() {
	b.obj.Destroy()
	_ = syscall.Munmap(b.pix)
}

// shmFile makes an anonymous file to share with the compositor: one in
// $XDG_RUNTIME_DIR, a tmpfs, removed again at once.
func shmFile() (int, error) {
	f, err := os.CreateTemp(os.Getenv("XDG_RUNTIME_DIR"), "wvol-*")
	if err != nil {
		return -1, fmt.Errorf("buffer file: %w", err)
	}
	defer f.Close()
	if err := os.Remove(f.Name()); err != nil {
		return -1, fmt.Errorf("buffer file: %w", err)
	}
	fd, err := syscall.Dup(int(f.Fd()))
	if err != nil {
		return -1, fmt.Errorf("buffer file: %w", err)
	}
	syscall.CloseOnExec(fd)
	return fd, nil
}
