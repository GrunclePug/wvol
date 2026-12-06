use std::time::Duration;

use anyhow::{Context, Result, bail};
use calloop::signals::Signals;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Dispatcher, EventLoop, LoopHandle};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, FrameCallbackData};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::pointer::{
    AxisScroll, BTN_LEFT, CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec,
    ThemedPointer,
};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_dispatch2, delegate_registry, registry_handlers};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};

use crate::ui::{self, CARD_W, Canvas, Colors, LabelFont, Layout, Model, Rect, ScrollAccumulator};
use crate::volume;

/// How long to wait for pointer entry before opening at the top right instead
/// (for instance when the pointer is on another output or absent).
const PLACE_WAIT: Duration = Duration::from_millis(150);

/// Fallback vertical position under a top bar of up to 16 + 14 pixels.
const FALLBACK_Y: i32 = 16;

/// Popup configuration and audio callback.
pub struct Options<F> {
    pub model: Model,
    pub colors: Colors,
    pub on_change: F,
}

/// Runs the Wayland layer-shell slider overlay until closed or signalled,
/// returning `signals` intact so the caller can keep `SIGINT`/`SIGTERM` masked
/// while flushing pending audio changes.
pub fn run<F>(options: Options<F>, signals: Signals) -> (Result<()>, Signals)
where
    F: FnMut(volume::Update) + 'static,
{
    let mut signals = Some(signals);
    let res = run_inner(options, &mut signals);
    (
        res,
        signals.expect("signals are always reclaimed before run returns"),
    )
}

fn run_inner<F>(options: Options<F>, signals_slot: &mut Option<Signals>) -> Result<()>
where
    F: FnMut(volume::Update) + 'static,
{
    let conn = Connection::connect_to_env().context("connect to the compositor")?;
    let (globals, event_queue) =
        registry_queue_init::<PopupState>(&conn).context("initialize Wayland registry")?;
    let qh = event_queue.handle();

    let compositor_state =
        CompositorState::bind(&globals, &qh).context("compositor lacks wl_compositor")?;
    let shm_state = Shm::bind(&globals, &qh).context("compositor lacks wl_shm")?;
    let layer_shell =
        LayerShell::bind(&globals, &qh).context("compositor does not support wlr-layer-shell")?;
    let seat_state = SeatState::new(&globals, &qh);
    if seat_state.seats().next().is_none() {
        bail!("compositor lacks wl_seat");
    }
    let output_state = OutputState::new(&globals, &qh);

    let surface = compositor_state.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(&qh, surface, Layer::Overlay, Some("wvol"), None);
    layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    // Cover the bar as well so clicking the bar again or outside closes cleanly.
    layer.set_exclusive_zone(-1);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.commit();

    let mut event_loop: EventLoop<PopupState> =
        EventLoop::try_new().context("create event loop")?;
    let loop_handle = event_loop.handle();

    WaylandSource::new(conn.clone(), event_queue)
        .insert(loop_handle.clone())
        .map_err(|err| anyhow::anyhow!("register Wayland source: {err}"))?;

    let sig_src = signals_slot
        .take()
        .expect("signals_slot populated by run()");
    let sig_dispatcher = Dispatcher::new(sig_src, |_signal, _, state: &mut PopupState| {
        state.ctrl.exit = true;
    });
    let sig_token = match loop_handle.register_dispatcher(sig_dispatcher.clone()) {
        Ok(token) => token,
        Err(err) => {
            *signals_slot = Some(sig_dispatcher.into_source_inner());
            bail!("register signal source: {err}");
        }
    };

    if let Err(err) = loop_handle.insert_source(Timer::from_duration(PLACE_WAIT), |_, _, state| {
        let outcome = state.ctrl.fallback_timeout();
        state.apply_outcome(outcome);
        TimeoutAction::Drop
    }) {
        loop_handle.remove(sig_token);
        *signals_slot = Some(sig_dispatcher.into_source_inner());
        bail!("register fallback timer: {err}");
    }

    let mut state = PopupState {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state,
        seat_state,
        shm_state,
        loop_handle: loop_handle.clone(),
        qh,

        layer,
        pool: None,
        buffers: Vec::new(),

        scale: 1,
        frame_pending: false,
        dirty: false,
        full_damage: true,

        ctrl: Controller::new(options.model),
        colors: options.colors,
        font: LabelFont::load(),
        on_change: Box::new(options.on_change),

        keyboard: None,
        keyboard_seat: None,

        themed_pointer: None,
        pointer_seat: None,

        fatal_error: None,
    };

    let mut dispatch_err = None;
    while !state.ctrl.exit {
        if let Err(err) = event_loop
            .dispatch(None, &mut state)
            .context("dispatch event loop")
        {
            dispatch_err = Some(err);
            break;
        }
    }

    let fatal = state.fatal_error.take();
    // Drop Wayland objects before flushing so the compositor removes the surface promptly.
    drop(state);
    let _ = conn.flush();

    loop_handle.remove(sig_token);
    *signals_slot = Some(sig_dispatcher.into_source_inner());

    if let Some(err) = dispatch_err {
        return Err(err);
    }
    match fatal {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

/// Side effects produced by a [`Controller`] event.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Outcome {
    update: Option<volume::Update>,
    needs_draw: bool,
    buffers_invalidated: bool,
}

/// Pure, Wayland-independent interaction state machine for the popup.
#[derive(Debug)]
struct Controller {
    w: i32,
    h: i32,
    placed: bool,
    placed_via_fallback: bool,
    fallback_elapsed: bool,
    pointer_entered: bool,
    anchor: (i32, i32),
    layout: Layout,
    model: Model,
    modifiers: Modifiers,
    px: i32,
    py: i32,
    dragging: bool,
    scroll: ScrollAccumulator,
    exit: bool,
}

impl Controller {
    fn new(model: Model) -> Self {
        Self {
            w: 0,
            h: 0,
            placed: false,
            placed_via_fallback: false,
            fallback_elapsed: false,
            pointer_entered: false,
            anchor: (0, 0),
            layout: Layout::default(),
            model,
            modifiers: Modifiers::default(),
            px: 0,
            py: 0,
            dragging: false,
            scroll: ScrollAccumulator::default(),
            exit: false,
        }
    }

    fn configure(&mut self, new_w: i32, new_h: i32) -> Outcome {
        if new_w <= 0 || new_h <= 0 {
            return Outcome::default();
        }
        let mut out = Outcome {
            needs_draw: true,
            ..Default::default()
        };
        if new_w != self.w || new_h != self.h {
            self.w = new_w;
            self.h = new_h;
            out.buffers_invalidated = true;
            if self.placed {
                let (ax, ay) = if self.placed_via_fallback {
                    (self.w - CARD_W, FALLBACK_Y)
                } else {
                    self.anchor
                };
                self.layout = ui::place(ax, ay, self.w, self.h);
            }
        }
        if !self.placed {
            if self.pointer_entered {
                self.place_at(self.px, self.py, false);
            } else if self.fallback_elapsed {
                self.place_at(self.w - CARD_W, FALLBACK_Y, true);
            }
        }
        out
    }

    fn fallback_timeout(&mut self) -> Outcome {
        self.fallback_elapsed = true;
        if !self.placed && self.w > 0 && self.h > 0 {
            self.place_at(self.w - CARD_W, FALLBACK_Y, true);
            return Outcome {
                needs_draw: true,
                ..Default::default()
            };
        }
        Outcome::default()
    }

    fn pointer_enter(&mut self, px: i32, py: i32) -> Outcome {
        self.pointer_entered = true;
        self.px = px;
        self.py = py;
        if self.place_at(px, py, false) {
            Outcome {
                needs_draw: true,
                ..Default::default()
            }
        } else {
            Outcome::default()
        }
    }

    fn pointer_leave(&mut self) {
        self.dragging = false;
    }

    fn pointer_motion(&mut self, px: i32, py: i32) -> Outcome {
        self.px = px;
        self.py = py;
        if self.dragging
            && self
                .model
                .set(self.layout.value_at(self.py, self.model.max))
        {
            Outcome {
                update: Some(volume::Update::set_volume(self.model.value)),
                needs_draw: true,
                ..Default::default()
            }
        } else {
            Outcome::default()
        }
    }

    fn pointer_press(&mut self, px: i32, py: i32, button: u32) -> Outcome {
        self.px = px;
        self.py = py;
        if button != BTN_LEFT || !self.placed {
            return Outcome::default();
        }
        if self.layout.on_label(self.px, self.py) {
            self.model.toggle_mute();
            Outcome {
                update: Some(volume::Update::set_muted(self.model.muted)),
                needs_draw: true,
                ..Default::default()
            }
        } else if self.layout.on_slider(self.px, self.py) {
            self.dragging = true;
            if self
                .model
                .set(self.layout.value_at(self.py, self.model.max))
            {
                Outcome {
                    update: Some(volume::Update::set_volume(self.model.value)),
                    needs_draw: true,
                    ..Default::default()
                }
            } else {
                Outcome::default()
            }
        } else if !self.layout.card.contains(self.px, self.py) {
            self.exit = true;
            Outcome::default()
        } else {
            Outcome::default()
        }
    }

    fn pointer_release(&mut self, button: u32) {
        if button == BTN_LEFT {
            self.dragging = false;
        }
    }

    fn pointer_axis(&mut self, vertical: AxisScroll) -> Outcome {
        if !self.placed {
            return Outcome::default();
        }
        let steps = self.scroll.push(vertical);
        if steps != 0 && self.model.nudge(steps) {
            Outcome {
                update: Some(volume::Update::set_volume(self.model.value)),
                needs_draw: true,
                ..Default::default()
            }
        } else {
            Outcome::default()
        }
    }

    fn key(&mut self, keysym: Keysym, is_repeat: bool) -> Outcome {
        let Some(action) = classify_key(keysym, self.modifiers, is_repeat) else {
            return Outcome::default();
        };
        match action {
            KeyAction::Close => {
                self.exit = true;
                Outcome::default()
            }
            KeyAction::VolumeUp => {
                if self.model.nudge(1) {
                    Outcome {
                        update: Some(volume::Update::set_volume(self.model.value)),
                        needs_draw: true,
                        ..Default::default()
                    }
                } else {
                    Outcome::default()
                }
            }
            KeyAction::VolumeDown => {
                if self.model.nudge(-1) {
                    Outcome {
                        update: Some(volume::Update::set_volume(self.model.value)),
                        needs_draw: true,
                        ..Default::default()
                    }
                } else {
                    Outcome::default()
                }
            }
            KeyAction::ToggleMute => {
                self.model.toggle_mute();
                Outcome {
                    update: Some(volume::Update::set_muted(self.model.muted)),
                    needs_draw: true,
                    ..Default::default()
                }
            }
        }
    }

    fn place_at(&mut self, x: i32, y: i32, via_fallback: bool) -> bool {
        if self.placed || self.w <= 0 || self.h <= 0 {
            return false;
        }
        self.placed = true;
        self.placed_via_fallback = via_fallback;
        self.anchor = (x, y);
        self.layout = ui::place(x, y, self.w, self.h);
        true
    }
}

struct FrameBuffer {
    buffer: Buffer,
    /// Card rectangle last painted into this buffer, in surface pixels.
    drawn: Rect,
}

struct PopupState {
    registry_state: RegistryState,
    compositor_state: CompositorState,
    output_state: OutputState,
    seat_state: SeatState,
    shm_state: Shm,
    loop_handle: LoopHandle<'static, Self>,
    qh: QueueHandle<Self>,

    layer: LayerSurface,
    pool: Option<SlotPool>,
    buffers: Vec<FrameBuffer>,

    scale: i32,
    frame_pending: bool,
    dirty: bool,
    full_damage: bool,

    ctrl: Controller,
    colors: Colors,
    font: LabelFont,
    on_change: Box<dyn FnMut(volume::Update)>,

    keyboard: Option<wl_keyboard::WlKeyboard>,
    keyboard_seat: Option<wl_seat::WlSeat>,

    themed_pointer: Option<ThemedPointer>,
    pointer_seat: Option<wl_seat::WlSeat>,

    fatal_error: Option<anyhow::Error>,
}

impl PopupState {
    fn resize_buffers(&mut self) {
        self.buffers.clear();
        self.full_damage = true;
        self.dirty = true;
    }

    fn apply_outcome(&mut self, outcome: Outcome) {
        if outcome.buffers_invalidated {
            self.resize_buffers();
        }
        if let Some(update) = outcome.update {
            (self.on_change)(update);
        }
        if outcome.needs_draw {
            self.dirty = true;
            self.draw();
        }
    }

    fn fail(&mut self, err: anyhow::Error) {
        if self.fatal_error.is_none() {
            self.fatal_error = Some(err);
        }
        self.ctrl.exit = true;
    }

    fn draw(&mut self) {
        if self.frame_pending || self.ctrl.w <= 0 || self.ctrl.h <= 0 || self.ctrl.exit {
            return;
        }
        if let Err(err) = self.draw_inner() {
            self.fail(err);
        }
    }

    fn draw_inner(&mut self) -> Result<()> {
        let wl_surface_version = self.layer.wl_surface().version();
        let k = if wl_surface_version >= 3 {
            self.scale.max(1)
        } else {
            1
        };
        let bw = self
            .ctrl
            .w
            .checked_mul(k)
            .context("buffer width overflow")?;
        let bh = self
            .ctrl
            .h
            .checked_mul(k)
            .context("buffer height overflow")?;
        let stride_i32 = bw.checked_mul(4).context("buffer stride overflow")?;
        let stride = usize::try_from(stride_i32).context("negative stride")?;
        let buf_bytes = stride
            .checked_mul(usize::try_from(bh).context("negative height")?)
            .context("buffer size overflow")?;

        if self.pool.is_none() {
            let initial = buf_bytes.saturating_mul(2).max(4096);
            let pool =
                SlotPool::new(initial, &self.shm_state).context("create wl_shm slot pool")?;
            self.pool = Some(pool);
        }
        let pool = self.pool.as_mut().expect("pool initialized above");

        let free_idx = self
            .buffers
            .iter()
            .position(|fb| pool.canvas(&fb.buffer).is_some());

        let idx = match free_idx {
            Some(i) => i,
            None => {
                let (buffer, raw) = pool
                    .create_buffer(bw, bh, stride_i32, wl_shm::Format::Argb8888)
                    .context("create wl_shm buffer")?;
                // Clear recycled pool slots so non-card regions stay transparent.
                raw.fill(0);
                self.buffers.push(FrameBuffer {
                    buffer,
                    drawn: Rect::default(),
                });
                self.buffers.len() - 1
            }
        };

        let fb = &mut self.buffers[idx];
        let raw = pool
            .canvas(&fb.buffer)
            .context("buffer unexpectedly active")?;

        let mut damage = fb.drawn;
        {
            let mut canvas = Canvas {
                pix: raw,
                stride,
                w: bw,
                h: bh,
                scale: k,
            };
            if !fb.drawn.is_empty() && (!self.ctrl.placed || fb.drawn != self.ctrl.layout.card) {
                canvas.clear(fb.drawn);
            }
            if self.ctrl.placed {
                canvas.draw(self.ctrl.layout, self.ctrl.model, self.colors, &self.font);
                fb.drawn = self.ctrl.layout.card;
                damage = damage.union(fb.drawn);
            } else {
                fb.drawn = Rect::default();
            }
        }

        let wl_surface = self.layer.wl_surface();
        if wl_surface_version >= 3 {
            wl_surface.set_buffer_scale(k);
        }
        fb.buffer
            .attach_to(wl_surface)
            .context("attach wl_shm buffer")?;

        if self.full_damage || damage.is_empty() {
            // Initial frame or post-resize/scale change: damage the full buffer.
            if wl_surface_version >= 4 {
                wl_surface.damage_buffer(0, 0, bw, bh);
            } else {
                wl_surface.damage(0, 0, self.ctrl.w, self.ctrl.h);
            }
            self.full_damage = false;
        } else if wl_surface_version >= 4 {
            wl_surface.damage_buffer(
                damage.min_x * k,
                damage.min_y * k,
                damage.width() * k,
                damage.height() * k,
            );
        } else {
            wl_surface.damage(damage.min_x, damage.min_y, damage.width(), damage.height());
        }

        wl_surface.frame(&self.qh, FrameCallbackData(wl_surface.clone()));
        self.frame_pending = true;
        self.dirty = false;
        self.layer.commit();
        Ok(())
    }

    fn release_keyboard(&mut self) {
        if let Some(kbd) = self.keyboard.take()
            && kbd.version() >= 3
        {
            kbd.release();
        }
        self.keyboard_seat = None;
        self.ctrl.modifiers = Modifiers::default();
    }

    fn release_pointer(&mut self) {
        // ThemedPointer::drop destroys cursor shape device, releases wl_pointer
        // when version >= 3, and destroys the cursor surface in order.
        self.themed_pointer = None;
        self.pointer_seat = None;
        self.ctrl.dragging = false;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyAction {
    Close,
    VolumeUp,
    VolumeDown,
    ToggleMute,
}

/// Maps an XKB `Keysym` and modifier state to a slider action.
fn classify_key(keysym: Keysym, modifiers: Modifiers, is_repeat: bool) -> Option<KeyAction> {
    if keysym == Keysym::Escape {
        return (!is_repeat).then_some(KeyAction::Close);
    }
    if modifiers.ctrl || modifiers.alt || modifiers.logo {
        return None;
    }
    match keysym {
        Keysym::q | Keysym::Q | Keysym::Return | Keysym::KP_Enter | Keysym::space => {
            (!is_repeat).then_some(KeyAction::Close)
        }
        Keysym::Up | Keysym::k | Keysym::K => Some(KeyAction::VolumeUp),
        Keysym::Down | Keysym::j | Keysym::J => Some(KeyAction::VolumeDown),
        Keysym::m | Keysym::M => (!is_repeat).then_some(KeyAction::ToggleMute),
        _ => None,
    }
}

/// Safely converts a Wayland logical surface coordinate (`f64`) to `i32`.
fn surface_coord(v: f64) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    let clamped = v.floor().clamp(-1_000_000.0, 1_000_000.0);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "clamped to [-1_000_000.0, 1_000_000.0]"
    )]
    let out = clamped as i32;
    out
}

impl CompositorHandler for PopupState {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if surface == self.layer.wl_surface() && new_factor > 0 && new_factor != self.scale {
            self.scale = new_factor;
            self.resize_buffers();
            self.draw();
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        if surface != self.layer.wl_surface() {
            return;
        }
        self.frame_pending = false;
        if self.dirty {
            self.draw();
        }
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for PopupState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }
}

impl LayerShellHandler for PopupState {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _layer: &LayerSurface) {
        self.ctrl.exit = true;
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let new_w = i32::try_from(configure.new_size.0).unwrap_or(0);
        let new_h = i32::try_from(configure.new_size.1).unwrap_or(0);
        let outcome = self.ctrl.configure(new_w, new_h);
        self.apply_outcome(outcome);
    }
}

impl SeatHandler for PopupState {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            // SCTK disables its client-side repeat timer automatically when the
            // compositor sends repeat_info with rate == 0 (including wl_seat v10
            // compositors that send server-generated KeyState::Repeated events).
            match self.seat_state.get_keyboard_with_repeat(
                qh,
                &seat,
                None,
                self.loop_handle.clone(),
                Box::new(|state, kbd, event| {
                    if state.keyboard.as_ref() != Some(kbd) {
                        return;
                    }
                    let outcome = state.ctrl.key(event.keysym, true);
                    state.apply_outcome(outcome);
                }),
            ) {
                Ok(kbd) => {
                    self.keyboard = Some(kbd);
                    self.keyboard_seat = Some(seat.clone());
                }
                Err(err) => log::warn!("failed to create keyboard: {err}"),
            }
        }

        if capability == Capability::Pointer && self.themed_pointer.is_none() {
            let cursor_surface = self.compositor_state.create_surface(qh);
            match self.seat_state.get_pointer_with_theme::<_, ()>(
                qh,
                &seat,
                self.shm_state.wl_shm(),
                cursor_surface,
                ThemeSpec::default(),
            ) {
                Ok(pointer) => {
                    self.themed_pointer = Some(pointer);
                    self.pointer_seat = Some(seat);
                }
                Err(err) => log::warn!("failed to create pointer: {err}"),
            }
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard_seat.as_ref() == Some(&seat) {
            self.release_keyboard();
        }
        if capability == Capability::Pointer && self.pointer_seat.as_ref() == Some(&seat) {
            self.release_pointer();
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        if self.keyboard_seat.as_ref() == Some(&seat) {
            self.release_keyboard();
        }
        if self.pointer_seat.as_ref() == Some(&seat) {
            self.release_pointer();
        }
    }
}

impl KeyboardHandler for PopupState {
    fn enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
    }

    fn leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
        self.ctrl.modifiers = Modifiers::default();
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let outcome = self.ctrl.key(event.keysym, false);
        self.apply_outcome(outcome);
    }

    fn repeat_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let outcome = self.ctrl.key(event.keysym, true);
        self.apply_outcome(outcome);
    }

    fn release_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        _event: KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        modifiers: Modifiers,
        _raw_modifiers: RawModifiers,
        _layout: u32,
    ) {
        self.ctrl.modifiers = modifiers;
    }
}

impl PointerHandler for PopupState {
    fn pointer_frame(
        &mut self,
        conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if event.surface != *self.layer.wl_surface() {
                continue;
            }
            let (px, py) = (
                surface_coord(event.position.0),
                surface_coord(event.position.1),
            );
            let outcome = match event.kind {
                PointerEventKind::Enter { .. } => {
                    if let Some(pointer) = &self.themed_pointer {
                        let _ = pointer.set_cursor(conn, CursorIcon::Default);
                    }
                    self.ctrl.pointer_enter(px, py)
                }
                PointerEventKind::Leave { .. } => {
                    self.ctrl.pointer_leave();
                    Outcome::default()
                }
                PointerEventKind::Motion { .. } => self.ctrl.pointer_motion(px, py),
                PointerEventKind::Press { button, .. } => self.ctrl.pointer_press(px, py, button),
                PointerEventKind::Release { button, .. } => {
                    self.ctrl.pointer_release(button);
                    Outcome::default()
                }
                PointerEventKind::Axis { vertical, .. } => self.ctrl.pointer_axis(vertical),
            };
            self.apply_outcome(outcome);
        }
    }
}

impl ShmHandler for PopupState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm_state
    }
}

impl ProvidesRegistryState for PopupState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}

delegate_registry!(PopupState);
delegate_dispatch2!(PopupState);

#[cfg(test)]
mod tests {
    use smithay_client_toolkit::seat::pointer::BTN_RIGHT;

    use super::*;

    fn test_model() -> Model {
        Model {
            max: 150,
            step: 5,
            value: 50,
            muted: false,
            above_max: false,
        }
    }

    #[test]
    fn classify_keysyms_respects_modifiers_and_repeat() {
        let none = Modifiers::default();
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        let ctrl = Modifiers {
            ctrl: true,
            ..Default::default()
        };

        assert_eq!(
            classify_key(Keysym::Up, none, false),
            Some(KeyAction::VolumeUp)
        );
        assert_eq!(
            classify_key(Keysym::Up, none, true),
            Some(KeyAction::VolumeUp)
        );
        assert_eq!(
            classify_key(Keysym::k, none, false),
            Some(KeyAction::VolumeUp)
        );
        assert_eq!(
            classify_key(Keysym::K, shift, true),
            Some(KeyAction::VolumeUp)
        );

        assert_eq!(
            classify_key(Keysym::Down, none, false),
            Some(KeyAction::VolumeDown)
        );
        assert_eq!(
            classify_key(Keysym::j, none, true),
            Some(KeyAction::VolumeDown)
        );

        assert_eq!(
            classify_key(Keysym::m, none, false),
            Some(KeyAction::ToggleMute)
        );
        assert_eq!(classify_key(Keysym::m, none, true), None);

        for close_key in [
            Keysym::Escape,
            Keysym::q,
            Keysym::Return,
            Keysym::KP_Enter,
            Keysym::space,
        ] {
            assert_eq!(classify_key(close_key, none, false), Some(KeyAction::Close));
            assert_eq!(classify_key(close_key, none, true), None);
        }

        // Ctrl-modified letters are ignored; Escape always closes on initial press.
        assert_eq!(classify_key(Keysym::q, ctrl, false), None);
        assert_eq!(classify_key(Keysym::k, ctrl, false), None);
        assert_eq!(
            classify_key(Keysym::Escape, ctrl, false),
            Some(KeyAction::Close)
        );
    }

    #[test]
    fn surface_coord_handles_special_floats() {
        assert_eq!(surface_coord(123.9), 123);
        assert_eq!(surface_coord(-0.5), -1);
        assert_eq!(surface_coord(f64::NAN), 0);
        assert_eq!(surface_coord(f64::INFINITY), 0);
    }

    #[test]
    fn controller_pointer_drag_mute_scroll_and_outside_close() {
        let mut c = Controller::new(test_model());
        let cfg = c.configure(1920, 1080);
        assert!(cfg.needs_draw && cfg.buffers_invalidated);
        assert!(!c.placed);

        // First enter places card; subsequent enters do not relocate it.
        let entered = c.pointer_enter(1000, 12);
        assert!(entered.needs_draw);
        assert!(c.placed);
        let original_card = c.layout.card;
        assert!(!c.pointer_enter(200, 500).needs_draw);
        assert_eq!(c.layout.card, original_card);

        // Fallback timer after placement is a no-op.
        assert!(!c.fallback_timeout().needs_draw);
        assert_eq!(c.layout.card, original_card);

        let mid_x = c.layout.card.min_x + CARD_W / 2;

        // Click label toggles mute on and off.
        let mute_out = c.pointer_press(mid_x, c.layout.label.min_y + 1, BTN_LEFT);
        assert_eq!(mute_out.update, Some(volume::Update::set_muted(true)));
        assert!(mute_out.needs_draw);
        assert!(c.model.muted);

        // Fractional negative scroll-up (-0.25 x 60) unmutes and increases by 1 step.
        for _ in 0..59 {
            assert!(
                c.pointer_axis(AxisScroll {
                    absolute: -0.25,
                    ..Default::default()
                })
                .update
                .is_none()
            );
        }
        let scrolled = c.pointer_axis(AxisScroll {
            absolute: -0.25,
            ..Default::default()
        });
        assert_eq!(scrolled.update, Some(volume::Update::set_volume(55)));
        assert!(!c.model.muted);
        assert_eq!(c.model.value, 55);

        // Press on track starts drag; dragging near 100 snaps to 100; dragging top hits 150.
        let y_98 = c.layout.y_for(98, 150);
        assert_eq!(
            c.pointer_press(mid_x, y_98, BTN_LEFT).update,
            Some(volume::Update::set_volume(100))
        );
        assert!(c.dragging);
        assert_eq!(c.model.value, 100);

        let y_130 = c.layout.y_for(130, 150);
        assert_eq!(
            c.pointer_motion(mid_x, y_130).update,
            Some(volume::Update::set_volume(130))
        );
        assert_eq!(c.model.value, 130);

        // Releasing right button does not cancel a left-button drag.
        c.pointer_release(BTN_RIGHT);
        assert!(c.dragging);
        c.pointer_release(BTN_LEFT);
        assert!(!c.dragging);
        assert!(
            c.pointer_motion(mid_x, c.layout.y_for(20, 150))
                .update
                .is_none()
        );

        // Leave clears any active drag cleanly.
        assert!(c.pointer_press(mid_x, y_98, BTN_LEFT).update.is_some());
        assert!(c.dragging);
        c.pointer_leave();
        assert!(!c.dragging);

        // Right-clicking outside does not close; left-clicking outside closes.
        c.pointer_press(10, 10, BTN_RIGHT);
        assert!(!c.exit);
        c.pointer_press(10, 10, BTN_LEFT);
        assert!(c.exit);
    }

    #[test]
    fn controller_fallback_before_configure_and_resize_keeps_anchor() {
        let mut c = Controller::new(test_model());
        assert!(!c.fallback_timeout().needs_draw);
        assert!(!c.placed);

        // Configure after fallback timeout immediately places at top-right.
        let cfg = c.configure(1280, 720);
        assert!(cfg.needs_draw);
        assert!(c.placed);
        assert_eq!(c.layout, ui::place(1280 - CARD_W, FALLBACK_Y, 1280, 720));

        // Output resize re-clamps fallback placement to new output width.
        let resized = c.configure(800, 600);
        assert!(resized.buffers_invalidated);
        assert_eq!(c.layout, ui::place(800 - CARD_W, FALLBACK_Y, 800, 600));
    }

    #[test]
    fn controller_keyboard_actions() {
        let mut c = Controller::new(test_model());
        assert_eq!(
            c.key(Keysym::Up, false).update,
            Some(volume::Update::set_volume(55))
        );
        assert_eq!(c.model.value, 55);
        assert_eq!(
            c.key(Keysym::j, true).update,
            Some(volume::Update::set_volume(50))
        );
        assert_eq!(c.model.value, 50);
        assert_eq!(
            c.key(Keysym::m, false).update,
            Some(volume::Update::set_muted(true))
        );
        assert!(c.model.muted);
        assert!(c.key(Keysym::m, true).update.is_none());
        assert!(c.model.muted);
        c.key(Keysym::q, false);
        assert!(c.exit);
    }
}
