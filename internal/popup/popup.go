// Package popup shows the slider as a Wayland layer-shell overlay: a
// transparent surface over the whole output, so a click anywhere outside
// the card closes it, with the card drawn where the pointer is.
package popup

import (
	"context"
	"errors"
	"fmt"
	"image"
	"syscall"
	"time"

	"github.com/grunclepug/wvol/internal/proto"
	"github.com/grunclepug/wvol/internal/ui"
	"github.com/grunclepug/wvol/internal/volume"
	"hazelnut.eclair.cafe/wlcl"
)

// placeWait is how long the card waits for the pointer before it opens at
// the top right instead, as when the pointer is on another output.
const placeWait = 150 * time.Millisecond

// Linux input event codes (linux/input-event-codes.h). Keys are matched by
// position, whatever the keyboard layout.
const (
	btnLeft   = 0x110
	keyEsc    = 1
	keyQ      = 16
	keyEnter  = 28
	keyJ      = 36
	keyK      = 37
	keyM      = 50
	keySpace  = 57
	keyUp     = 103
	keyDown   = 108
	axisNotch = 15 // a wheel notch, in wl_pointer.axis units
)

// Options are what the popup shows and changes.
type Options struct {
	Model  ui.Model
	Colors ui.Colors
	Set    func(volume.State) // called with every change, on the popup's goroutine
}

type popup struct {
	proto.WlRegistryStub
	proto.WlSurfaceStub
	proto.ZwlrLayerSurfaceV1Stub
	proto.WlSeatStub
	proto.WlPointerStub
	proto.WlKeyboardStub

	opt Options

	display     proto.WlDisplay
	registry    proto.WlRegistry
	compositor  proto.WlCompositor
	shm         proto.WlShm
	layerShell  proto.ZwlrLayerShellV1
	seat        proto.WlSeat
	cursorShape proto.WpCursorShapeManagerV1

	surface  proto.WlSurface
	layer    proto.ZwlrLayerSurfaceV1
	pointer  proto.WlPointer
	cursor   proto.WpCursorShapeDeviceV1
	keyboard proto.WlKeyboard

	w, h   int // the surface size the compositor configured
	scale  int
	bufs   []*buffer
	frame  bool // a frame callback is pending
	dirty  bool // the card changed since it was last drawn
	placed bool
	layout ui.Layout
	model  ui.Model

	px, py   int
	dragging bool
	axis     float32 // scrolling not yet turned into steps

	done bool
	err  error
}

// Run shows the popup until it is closed or ctx is cancelled.
func Run(ctx context.Context, opt Options) (err error) {
	conn, err := wlcl.Connect(ctx, "")
	if err != nil {
		return fmt.Errorf("connect to the compositor: %w", err)
	}
	defer func() {
		if cerr := conn.Close(); cerr != nil && !errors.Is(cerr, wlcl.ErrClosed) && err == nil {
			err = fmt.Errorf("close connection: %w", cerr)
		}
	}()

	p := &popup{opt: opt, model: opt.Model, scale: 1}
	p.display = proto.CreateDisplay(conn)
	p.registry = p.display.GetRegistry()
	p.registry.SetUserData(p)
	if err := wlcl.Roundtrip(ctx, p.display); err != nil {
		return fmt.Errorf("roundtrip: %w", err)
	}
	switch {
	case !p.compositor.IsSet(), !p.shm.IsSet(), !p.seat.IsSet():
		return errors.New("the compositor lacks wl_compositor, wl_shm or wl_seat")
	case !p.layerShell.IsSet():
		return errors.New("the compositor doesn't support wlr-layer-shell")
	}
	p.seat.SetUserData(p)

	p.surface = p.compositor.CreateSurface()
	p.surface.SetUserData(p)
	p.layer = p.layerShell.GetLayerSurface(p.surface, proto.WlOutput{}, proto.ZwlrLayerShellV1LayerOverlay, "wvol")
	p.layer.SetUserData(p)
	p.layer.SetAnchor(proto.ZwlrLayerSurfaceV1AnchorTop | proto.ZwlrLayerSurfaceV1AnchorBottom |
		proto.ZwlrLayerSurfaceV1AnchorLeft | proto.ZwlrLayerSurfaceV1AnchorRight)
	p.layer.SetExclusiveZone(-1) // over the bar too, so clicking it again closes the popup
	p.layer.SetKeyboardInteractivity(proto.ZwlrLayerSurfaceV1KeyboardInteractivityExclusive)
	p.surface.Commit()

	t := time.AfterFunc(placeWait, func() {
		conn.DoSync(func() {
			cb := p.display.Sync()
			cb.SetUserData(fallback{p: p})
		})
		_ = conn.Flush() // a broken connection is the dispatch loop's to report
	})
	defer t.Stop()

	for !p.done {
		if err := conn.Dispatch(ctx); err != nil {
			if ctx.Err() != nil {
				return nil
			}
			return fmt.Errorf("dispatch: %w", err)
		}
	}
	p.layer.Destroy()
	p.surface.Destroy()
	_ = conn.Flush()
	return p.err
}

func (p *popup) HandleWlRegistryGlobal(ctx context.Context, name uint32, iface string, version uint32) {
	switch iface {
	case proto.WlCompositorName:
		p.compositor = proto.As[proto.WlCompositor](p.registry.Bind(name, iface, min(version, 6)))
	case proto.WlShmName:
		p.shm = proto.As[proto.WlShm](p.registry.Bind(name, iface, 1))
	case proto.ZwlrLayerShellV1Name:
		p.layerShell = proto.As[proto.ZwlrLayerShellV1](p.registry.Bind(name, iface, min(version, 4)))
	case proto.WlSeatName:
		if !p.seat.IsSet() {
			p.seat = proto.As[proto.WlSeat](p.registry.Bind(name, iface, min(version, 5)))
		}
	case proto.WpCursorShapeManagerV1Name:
		p.cursorShape = proto.As[proto.WpCursorShapeManagerV1](p.registry.Bind(name, iface, 1))
	}
}

func (p *popup) HandleZwlrLayerSurfaceV1Configure(ctx context.Context, serial uint32, width, height uint32) {
	p.layer.AckConfigure(serial)
	if int(width) != p.w || int(height) != p.h {
		p.w, p.h = int(width), int(height)
		p.resize()
	}
	p.draw()
}

func (p *popup) HandleZwlrLayerSurfaceV1Closed(ctx context.Context) {
	p.done = true
}

func (p *popup) HandleWlSurfacePreferredBufferScale(ctx context.Context, factor int32) {
	if int(factor) != p.scale && factor > 0 {
		p.scale = int(factor)
		p.resize()
		p.draw()
	}
}

// resize drops the buffers, so the next draw makes ones of the new size.
func (p *popup) resize() {
	for _, b := range p.bufs {
		b.destroy()
	}
	p.bufs = nil
	p.dirty = true
}

// place puts the card at the pointer, once.
func (p *popup) place(x, y int) {
	if p.placed || p.w == 0 {
		return
	}
	p.placed = true
	p.layout = ui.Place(x, y, p.w, p.h)
	p.dirty = true
	p.draw()
}

// changed records a change of the model: the audio server and the card.
func (p *popup) changed() {
	p.opt.Set(volume.State{Value: p.model.Value, Muted: p.model.Muted})
	p.dirty = true
	p.draw()
}

// draw shows the current state, unless a frame is still pending; the frame
// callback draws then.
func (p *popup) draw() {
	if p.frame || p.w == 0 {
		return
	}
	b, err := p.freeBuffer()
	if err != nil {
		p.fail(err)
		return
	}
	cv := ui.Canvas{Pix: b.pix, Stride: b.stride, W: b.w, H: b.h, Scale: p.scale}
	damage := b.drawn
	if p.placed {
		cv.Draw(p.layout, p.model, p.opt.Colors)
		b.drawn = p.layout.Card
		damage = damage.Union(b.drawn)
	}
	b.busy = true
	p.surface.SetBufferScale(int32(p.scale))
	p.surface.Attach(b.obj, 0, 0)
	if damage.Empty() {
		damage = image.Rect(0, 0, p.w, p.h) // the first, empty frame maps the surface
	}
	k := p.scale
	p.surface.DamageBuffer(int32(damage.Min.X*k), int32(damage.Min.Y*k), int32(damage.Dx()*k), int32(damage.Dy()*k))
	cb := p.surface.Frame()
	cb.SetUserData(frame{p: p})
	p.frame = true
	p.dirty = false
	p.surface.Commit()
}

func (p *popup) fail(err error) {
	if p.err == nil {
		p.err = err
	}
	p.done = true
}

// frame is a frame callback: the compositor is ready for the next one.
type frame struct {
	p *popup
	proto.WlCallbackStub
}

func (f frame) HandleWlCallbackDone(ctx context.Context, _ uint32) {
	f.p.frame = false
	if f.p.dirty {
		f.p.draw()
	}
}

// fallback opens the card at the top right when the pointer hasn't
// entered by then.
type fallback struct {
	p *popup
	proto.WlCallbackStub
}

func (f fallback) HandleWlCallbackDone(ctx context.Context, _ uint32) {
	f.p.place(f.p.w-ui.CardW, 16) // under a bar of up to 16 + 14 pixels
}

func (p *popup) HandleWlSeatCapabilities(ctx context.Context, caps uint32) {
	if caps&proto.WlSeatCapabilityPointer != 0 && !p.pointer.IsSet() {
		p.pointer = p.seat.GetPointer()
		p.pointer.SetUserData(p)
		if p.cursorShape.IsSet() {
			p.cursor = p.cursorShape.GetPointer(p.pointer)
		}
	}
	if caps&proto.WlSeatCapabilityKeyboard != 0 && !p.keyboard.IsSet() {
		p.keyboard = p.seat.GetKeyboard()
		p.keyboard.SetUserData(p)
	}
}

// signed corrects a wl_fixed from wlcl v1.1.2, which decodes the 32-bit
// value as unsigned: a negative one arrives as 2^24 less its size.
func signed(v float32) float32 {
	if v >= 1<<23 {
		return v - 1<<24
	}
	return v
}

func (p *popup) HandleWlPointerEnter(ctx context.Context, serial uint32, _ proto.WlSurface, x, y float32) {
	if p.cursor.IsSet() {
		p.cursor.SetShape(serial, proto.WpCursorShapeDeviceV1ShapeDefault)
	}
	p.px, p.py = int(signed(x)), int(signed(y))
	p.place(p.px, p.py)
}

func (p *popup) HandleWlPointerMotion(ctx context.Context, _ uint32, x, y float32) {
	p.px, p.py = int(signed(x)), int(signed(y))
	if p.dragging && p.model.Set(p.layout.ValueAt(p.py, p.model.Max)) {
		p.changed()
	}
}

func (p *popup) HandleWlPointerButton(ctx context.Context, _, _ uint32, button, state uint32) {
	if state == proto.WlPointerButtonStateReleased {
		p.dragging = false
		return
	}
	if button != btnLeft || !p.placed {
		return
	}
	switch {
	case p.layout.OnLabel(p.px, p.py):
		p.model.Muted = !p.model.Muted
		p.changed()
	case p.layout.OnSlider(p.px, p.py):
		p.dragging = true
		if p.model.Set(p.layout.ValueAt(p.py, p.model.Max)) {
			p.changed()
		}
	case !image.Pt(p.px, p.py).In(p.layout.Card):
		p.done = true // a click outside closes it, as a menu does
	}
}

func (p *popup) HandleWlPointerAxis(ctx context.Context, _ uint32, axis uint32, value float32) {
	if axis != proto.WlPointerAxisVerticalScroll || !p.placed {
		return
	}
	// Scrolling up (negative) turns it up. Touchpads send small values
	// often, a wheel one notch at a time; both step once per notch.
	p.axis += signed(value)
	steps := int(-p.axis / axisNotch)
	if steps == 0 {
		return
	}
	p.axis += float32(steps * axisNotch)
	if p.model.Nudge(steps) {
		p.changed()
	}
}

func (p *popup) HandleWlKeyboardKeymap(ctx context.Context, _ uint32, fd int, _ uint32) {
	_ = syscall.Close(fd) // keys are matched by code; the keymap isn't needed
}

func (p *popup) HandleWlKeyboardKey(ctx context.Context, _, _ uint32, key, state uint32) {
	if state != proto.WlKeyboardKeyStatePressed {
		return
	}
	switch key {
	case keyEsc, keyQ, keyEnter, keySpace:
		p.done = true
	case keyUp, keyK:
		if p.model.Nudge(1) {
			p.changed()
		}
	case keyDown, keyJ:
		if p.model.Nudge(-1) {
			p.changed()
		}
	case keyM:
		p.model.Muted = !p.model.Muted
		p.changed()
	}
}
