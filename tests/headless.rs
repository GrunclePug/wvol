use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1,
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::ZwlrOutputModeV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

const WVOL_BIN: &str = env!("CARGO_BIN_EXE_wvol");

/// Minimal XKB keymap with a remapped non-QWERTY key (evdev scancode 30 / QWERTY 'a' -> keysym 'k')
/// to prove end-to-end that wvol honors the compositor's XKB layout instead of raw scancodes.
const TEST_KEYMAP: &str = "\
xkb_keymap {
  xkb_keycodes \"wvol_test\" {
    minimum = 8;
    maximum = 255;
    <ESC>   = 9;
    <QKEY>  = 24;
    <REMAP> = 38;
    <JKEY>  = 44;
    <MKEY>  = 58;
    <UP>    = 111;
    <DOWN>  = 116;
  };
  xkb_types \"wvol_test\" {
    type \"ONE_LEVEL\" {
      modifiers = none;
      map[none] = Level1;
    };
  };
  xkb_compatibility \"wvol_test\" {
    interpret Any { action = NoAction(); };
  };
  xkb_symbols \"wvol_test\" {
    key <ESC>   { [ Escape ] };
    key <QKEY>  { [ q ] };
    key <REMAP> { [ k ] };
    key <JKEY>  { [ j ] };
    key <MKEY>  { [ m ] };
    key <UP>    { [ Up ] };
    key <DOWN>  { [ Down ] };
  };
};
\0";

/// Stops a spawned child process by PID on drop so tests never leak compositors or overlays.
struct ChildGuard {
    child: Option<Child>,
    stderr_path: Option<PathBuf>,
}

impl ChildGuard {
    fn new(child: Child, stderr_path: Option<PathBuf>) -> Self {
        Self {
            child: Some(child),
            stderr_path,
        }
    }

    fn id(&self) -> u32 {
        self.child.as_ref().expect("child still owned").id()
    }

    fn stderr_contents(&self) -> String {
        self.stderr_path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok())
            .unwrap_or_default()
    }

    fn wait_exit(mut self, timeout: Duration) -> std::process::ExitStatus {
        let mut child = self.child.take().expect("child still owned");
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait().expect("try_wait child") {
                return status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let stderr = self.stderr_contents();
                panic!("child process did not exit within {timeout:?}; stderr:\n{stderr}");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|candidate| {
            candidate.metadata().is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

fn headless_tool(name: &str) -> Option<PathBuf> {
    if let Some(path) = find_in_path(name) {
        return Some(path);
    }

    let message = format!("required headless test tool `{name}` was not found on PATH");
    if std::env::var_os("WVOL_ALLOW_SKIP_HEADLESS").as_deref() == Some(OsStr::new("1")) {
        eprintln!("skipping headless test: {message}");
        return None;
    }

    panic!("{message}. Install it or set WVOL_ALLOW_SKIP_HEADLESS=1 to skip tests that need it");
}

/// Writes the fake `wpctl` via a child shell so the test process never holds a
/// writable fd across a concurrent `fork()`, preventing Linux `ETXTBSY` races.
fn write_fake_wpctl(bin_dir: &Path, output_line: &str, log_path: &Path) {
    let wpctl = bin_dir.join("wpctl");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"get-volume\" ]; then\n  echo '{output_line}'\nelse\n  echo \"$*\" >> {:?}\nfi\n",
        log_path.as_os_str()
    );
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(&wpctl)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn sh to write fake wpctl");
    child
        .stdin
        .take()
        .expect("child stdin")
        .write_all(script.as_bytes())
        .expect("write fake wpctl script");
    assert!(child.wait().expect("wait sh").success());
}

/// Starts an isolated headless `river` + `swm` session inside a short private `XDG_RUNTIME_DIR`.
///
/// Field drop order is intentional: `_river` is stopped BEFORE `_runtime_dir` is deleted.
struct HeadlessRiver {
    _river: ChildGuard,
    runtime_path: PathBuf,
    wayland_display: String,
    grim_path: PathBuf,
    _runtime_dir: TempDir,
}

impl HeadlessRiver {
    fn start() -> Option<Self> {
        let river_path = headless_tool("river")?;
        headless_tool("swm")?;
        let grim_path = headless_tool("grim")?;

        // Keep runtime dir short so Unix socket paths stay well below 108 bytes.
        let runtime_dir = tempfile::Builder::new()
            .prefix("wv-")
            .tempdir_in("/tmp")
            .expect("create short private runtime dir");
        let runtime_path = runtime_dir.path().to_path_buf();

        let river_stderr_path = runtime_path.join("river.stderr");
        let river_stderr = fs::File::create(&river_stderr_path).expect("create river stderr log");

        let river = Command::new(&river_path)
            .args(["-no-xwayland", "-c", "exec swm -config /dev/null"])
            .env("XDG_RUNTIME_DIR", &runtime_path)
            .env("XDG_CONFIG_HOME", &runtime_path)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WLR_RENDERER", "pixman")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdout(Stdio::null())
            .stderr(Stdio::from(river_stderr))
            .spawn()
            .expect("spawn headless river");
        let river_guard = ChildGuard::new(river, Some(river_stderr_path));

        let deadline = Instant::now() + Duration::from_secs(5);
        let wayland_display = loop {
            if let Some(sock) = find_wayland_socket(&runtime_path) {
                break sock;
            }
            assert!(
                Instant::now() < deadline,
                "headless river never created a Wayland socket in {}; stderr:\n{}",
                runtime_path.display(),
                river_guard.stderr_contents()
            );
            thread::sleep(Duration::from_millis(25));
        };

        // Wait until `swm` has bound `river_layer_shell_v1` (confirmed by a successful grim frame).
        let probe_png = runtime_path.join("probe.png");
        let probe_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let ok = Command::new(&grim_path)
                .arg(&probe_png)
                .env("XDG_RUNTIME_DIR", &runtime_path)
                .env("WAYLAND_DISPLAY", &wayland_display)
                .env_remove("WAYLAND_SOCKET")
                .env_remove("DISPLAY")
                .env_remove("DBUS_SESSION_BUS_ADDRESS")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                break;
            }
            assert!(
                Instant::now() < probe_deadline,
                "headless river never became ready for grim; stderr:\n{}",
                river_guard.stderr_contents()
            );
            thread::sleep(Duration::from_millis(25));
        }
        // Small grace period so `swm` completes its initial registry roundtrip.
        thread::sleep(Duration::from_millis(150));

        Some(Self {
            _river: river_guard,
            runtime_path,
            wayland_display,
            grim_path,
            _runtime_dir: runtime_dir,
        })
    }

    /// Builds a hermetically isolated `wvol` command: PATH contains ONLY `fake_bin_dir`
    /// so real `wpctl` can never be reached even if the fake fails to execute.
    fn wvol_command(&self, fake_bin_dir: &Path) -> Command {
        let mut cmd = Command::new(WVOL_BIN);
        cmd.env("XDG_RUNTIME_DIR", &self.runtime_path)
            .env("XDG_CONFIG_HOME", &self.runtime_path)
            .env("WAYLAND_DISPLAY", &self.wayland_display)
            .env("PATH", fake_bin_dir)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS");
        cmd
    }

    fn spawn_wvol(&self, fake_bin_dir: &Path, extra_args: &[&OsStr], tag: &str) -> ChildGuard {
        let stderr_path = self.runtime_path.join(format!("wvol-{tag}.stderr"));
        let stderr_file = fs::File::create(&stderr_path).expect("create wvol stderr file");
        let child = self
            .wvol_command(fake_bin_dir)
            .args(extra_args)
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_file))
            .spawn()
            .expect("spawn wvol");
        ChildGuard::new(child, Some(stderr_path))
    }

    fn toggle_wvol(&self, fake_bin_dir: &Path, extra_args: &[&OsStr], tag: &str) {
        let guard = self.spawn_wvol(fake_bin_dir, extra_args, &format!("toggle-{tag}"));
        let status = guard.wait_exit(Duration::from_secs(3));
        assert!(status.success(), "{tag}: toggle wvol exited {status}");
    }

    fn assert_isolated(&self, pid: u32, tag: &str) {
        let environ =
            fs::read_to_string(format!("/proc/{pid}/environ")).expect("read /proc/<pid>/environ");
        let entries: Vec<&str> = environ.split('\0').collect();
        let expected_xdg = format!("XDG_RUNTIME_DIR={}", self.runtime_path.display());
        assert!(
            entries.contains(&expected_xdg.as_str()),
            "{tag}: wvol not isolated in private XDG_RUNTIME_DIR"
        );
        assert!(
            !entries.iter().any(|e| e.starts_with("WAYLAND_SOCKET=")),
            "{tag}: wvol inherited WAYLAND_SOCKET"
        );
    }

    fn capture_png(&self, out_path: &Path) -> (u32, u32, Vec<u8>) {
        let output = Command::new(&self.grim_path)
            .arg(out_path)
            .env("XDG_RUNTIME_DIR", &self.runtime_path)
            .env("WAYLAND_DISPLAY", &self.wayland_display)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .output()
            .expect("run grim");
        assert!(
            output.status.success(),
            "grim failed: {}; stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );

        let file = fs::File::open(out_path).expect("open grim screenshot");
        let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().expect("read png info");
        let mut buf = vec![0; reader.output_buffer_size().expect("png buffer size")];
        let info = reader.next_frame(&mut buf).expect("decode png frame");
        let bytes = &buf[..info.buffer_size()];
        let rgb = match info.color_type {
            png::ColorType::Rgb => bytes.to_vec(),
            png::ColorType::Rgba => bytes
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|px| [px[0], px[1], px[2]])
                .collect(),
            other => panic!("unexpected grim png color type: {other:?}"),
        };
        (info.width, info.height, rgb)
    }

    /// Polls `grim` until pixel `(x, y)` matches `expected`, avoiding flaky fixed sleeps.
    fn wait_for_pixel(
        &self,
        shot_path: &Path,
        x: u32,
        y: u32,
        expected: [u8; 3],
        wvol: &ChildGuard,
        tag: &str,
    ) -> (u32, u32, Vec<u8>) {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut last = [0, 0, 0];
        loop {
            let (w, h, pixels) = self.capture_png(shot_path);
            if x < w && y < h {
                last = rgb_at(&pixels, w, x, y);
                if last == expected {
                    return (w, h, pixels);
                }
            }
            if Instant::now() >= deadline {
                let mut bbox: Option<(u32, u32, u32, u32)> = None;
                for py in 0..h {
                    for px in 0..w {
                        if rgb_at(&pixels, w, px, py) != [0, 0, 0] {
                            bbox = Some(match bbox {
                                Some((x0, y0, x1, y1)) => {
                                    (x0.min(px), y0.min(py), x1.max(px), y1.max(py))
                                }
                                None => (px, py, px, py),
                            });
                        }
                    }
                }
                panic!(
                    "{tag}: pixel ({x},{y}) never reached {expected:?} (last={last:?}, screen={w}x{h}, non_black_bbox={bbox:?}); wvol stderr:\n{}",
                    wvol.stderr_contents()
                );
            }
            thread::sleep(Duration::from_millis(30));
        }
    }
}

/// Direct Wayland client for injecting real virtual pointer, virtual keyboard, and
/// HiDPI output scale changes into our isolated headless `river` session.
struct WaylandDriver {
    queue: EventQueue<DriverState>,
    state: DriverState,
    pointer: ZwlrVirtualPointerV1,
    keyboard: ZwpVirtualKeyboardV1,
    output_manager: ZwlrOutputManagerV1,
    time_ms: u32,
}

#[derive(Default)]
struct DriverState {
    head: Option<ZwlrOutputHeadV1>,
    head_scale: f64,
    output_serial: Option<u32>,
    config_done: Option<bool>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for DriverState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_registry::WlRegistry,
        _event: wl_registry::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(DriverState: ignore wl_seat::WlSeat);
delegate_noop!(DriverState: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(DriverState: ignore ZwlrVirtualPointerV1);
delegate_noop!(DriverState: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(DriverState: ignore ZwpVirtualKeyboardV1);
delegate_noop!(DriverState: ignore ZwlrOutputModeV1);
delegate_noop!(DriverState: ignore ZwlrOutputConfigurationHeadV1);

impl Dispatch<ZwlrOutputManagerV1, ()> for DriverState {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => {
                if state.head.is_none() {
                    state.head = Some(head);
                }
            }
            zwlr_output_manager_v1::Event::Done { serial } => {
                state.output_serial = Some(serial);
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(DriverState, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for DriverState {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let zwlr_output_head_v1::Event::Scale { scale } = event {
            state.head_scale = scale;
        }
    }

    wayland_client::event_created_child!(DriverState, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputConfigurationV1, ()> for DriverState {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_configuration_v1::Event::Succeeded => state.config_done = Some(true),
            zwlr_output_configuration_v1::Event::Failed
            | zwlr_output_configuration_v1::Event::Cancelled => state.config_done = Some(false),
            _ => {}
        }
    }
}

impl WaylandDriver {
    fn connect(river: &HeadlessRiver) -> Self {
        let stream = UnixStream::connect(river.runtime_path.join(&river.wayland_display))
            .expect("connect directly to private river Wayland socket");
        let conn = Connection::from_socket(stream).expect("create Wayland connection");
        let (globals, mut queue) =
            registry_queue_init::<DriverState>(&conn).expect("init driver Wayland registry");
        let qh = queue.handle();

        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=9, ()).expect("bind wl_seat");
        let vp_mgr: ZwlrVirtualPointerManagerV1 = globals
            .bind(&qh, 1..=2, ())
            .expect("bind zwlr_virtual_pointer_manager_v1");
        let vk_mgr: ZwpVirtualKeyboardManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .expect("bind zwp_virtual_keyboard_manager_v1");
        let output_manager: ZwlrOutputManagerV1 = globals
            .bind(&qh, 1..=4, ())
            .expect("bind zwlr_output_manager_v1");

        let pointer = vp_mgr.create_virtual_pointer(Some(&seat), &qh, ());
        let keyboard = vk_mgr.create_virtual_keyboard(&seat, &qh, ());

        // Install our test XKB keymap on the virtual keyboard.
        let keymap_path = river.runtime_path.join("test.xkb");
        let mut km_file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&keymap_path)
            .expect("create keymap file");
        km_file
            .write_all(TEST_KEYMAP.as_bytes())
            .expect("write keymap");
        km_file.flush().expect("flush keymap");
        let km_size = u32::try_from(TEST_KEYMAP.len()).expect("keymap size fits u32");
        keyboard.keymap(1, km_file.as_fd(), km_size);

        let mut state = DriverState::default();
        queue
            .roundtrip(&mut state)
            .expect("driver initial roundtrip");

        Self {
            queue,
            state,
            pointer,
            keyboard,
            output_manager,
            time_ms: 100,
        }
    }

    fn next_time(&mut self) -> u32 {
        self.time_ms += 10;
        self.time_ms
    }

    fn move_abs(&mut self, x: u32, y: u32, w: u32, h: u32) {
        let t = self.next_time();
        self.pointer.motion_absolute(t, x, y, w, h);
        self.pointer.frame();
        self.queue
            .roundtrip(&mut self.state)
            .expect("move_abs roundtrip");
    }

    fn press_button(&mut self, button: u32) {
        let t = self.next_time();
        self.pointer
            .button(t, button, wl_pointer::ButtonState::Pressed);
        self.pointer.frame();
        self.queue
            .roundtrip(&mut self.state)
            .expect("press_button roundtrip");
    }

    fn release_button(&mut self, button: u32) {
        let t = self.next_time();
        self.pointer
            .button(t, button, wl_pointer::ButtonState::Released);
        self.pointer.frame();
        self.queue
            .roundtrip(&mut self.state)
            .expect("release_button roundtrip");
    }

    fn click(&mut self, button: u32) {
        self.press_button(button);
        self.release_button(button);
    }

    fn scroll_vertical(&mut self, value: f64) {
        let t = self.next_time();
        self.pointer.axis_source(wl_pointer::AxisSource::Finger);
        self.pointer
            .axis(t, wl_pointer::Axis::VerticalScroll, value);
        self.pointer.frame();
        self.queue
            .roundtrip(&mut self.state)
            .expect("scroll roundtrip");
    }

    fn tap_key(&mut self, evdev_code: u32) {
        let t1 = self.next_time();
        self.keyboard.key(t1, evdev_code, 1);
        let t2 = self.next_time();
        self.keyboard.key(t2, evdev_code, 0);
        self.queue
            .roundtrip(&mut self.state)
            .expect("tap_key roundtrip");
    }

    fn set_output_scale(&mut self, scale: f64) {
        let head = self
            .state
            .head
            .clone()
            .expect("headless river advertised output head");
        let serial = self
            .state
            .output_serial
            .expect("headless river sent output serial");
        self.state.config_done = None;
        let qh = self.queue.handle();
        let cfg = self.output_manager.create_configuration(serial, &qh, ());
        let cfg_head = cfg.enable_head(&head, &qh, ());
        cfg_head.set_scale(scale);
        cfg.apply();

        let deadline = Instant::now() + Duration::from_secs(3);
        while self.state.config_done.is_none() {
            assert!(Instant::now() < deadline, "output scale change timed out");
            self.queue
                .roundtrip(&mut self.state)
                .expect("output config roundtrip");
        }
        assert_eq!(
            self.state.config_done,
            Some(true),
            "setting headless output scale to {scale} failed"
        );
        cfg.destroy();
        // Wait until the compositor advertises the updated head scale so subsequent
        // absolute pointer coordinates map against the new logical output bounds.
        let scale_deadline = Instant::now() + Duration::from_secs(3);
        while (self.state.head_scale - scale).abs() > 0.01 {
            assert!(
                Instant::now() < scale_deadline,
                "output head scale never updated to {scale} (still {})",
                self.state.head_scale
            );
            self.queue
                .roundtrip(&mut self.state)
                .expect("wait-scale roundtrip");
            thread::sleep(Duration::from_millis(10));
        }
        // Let swm finish its manage cycle on the resized logical output.
        thread::sleep(Duration::from_millis(100));
    }
}

fn find_wayland_socket(dir: &Path) -> Option<String> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if s.starts_with("wayland-") && !s.ends_with(".lock") {
            return Some(s.to_owned());
        }
    }
    None
}

fn rgb_at(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 3] {
    let idx = (usize::try_from(y).unwrap() * usize::try_from(width).unwrap()
        + usize::try_from(x).unwrap())
        * 3;
    [pixels[idx], pixels[idx + 1], pixels[idx + 2]]
}

fn rgb_from_hex(hex: u32) -> [u8; 3] {
    let [_, r, g, b] = hex.to_be_bytes();
    [r, g, b]
}

fn count_color_in_rect(
    pixels: &[u8],
    width: u32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    target: [u8; 3],
) -> usize {
    let mut count = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            if rgb_at(pixels, width, x, y) == target {
                count += 1;
            }
        }
    }
    count
}

fn wait_for_log_line(log_path: &Path, needle: &str, timeout: Duration) -> Vec<String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(contents) = fs::read_to_string(log_path) {
            let lines: Vec<String> = contents.lines().map(str::to_owned).collect();
            if lines.iter().any(|l| l == needle) {
                return lines;
            }
        }
        assert!(
            Instant::now() < deadline,
            "wpctl log never recorded {needle:?}; contents:\n{}",
            fs::read_to_string(log_path).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn cli_flags_version_and_validation() {
    let isolated = tempfile::Builder::new()
        .prefix("wvc-")
        .tempdir_in("/tmp")
        .expect("create isolated cli tempdir");
    let fake_bin = isolated.path().join("bin");
    fs::create_dir_all(&fake_bin).expect("create fake bin dir");

    for flag in ["--version", "-V"] {
        let out = Command::new(WVOL_BIN)
            .arg(flag)
            .env("XDG_RUNTIME_DIR", isolated.path())
            .env("XDG_CONFIG_HOME", isolated.path())
            .env("PATH", &fake_bin)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .output()
            .expect("run wvol --version");
        assert!(out.status.success(), "{flag} failed");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(stdout.trim(), format!("wvol {}", env!("CARGO_PKG_VERSION")));
    }

    for args in [
        &["--max", "99"][..],
        &["--max", "301"][..],
        &["--step", "0"][..],
        &["--step", "51"][..],
        &["unexpected-arg"][..],
        &["--colors", "/nonexistent/wvol-colors.css"][..],
    ] {
        let out = Command::new(WVOL_BIN)
            .args(args)
            .env("XDG_RUNTIME_DIR", isolated.path())
            .env("XDG_CONFIG_HOME", isolated.path())
            .env("PATH", &fake_bin)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .output()
            .expect("run wvol with invalid args");
        assert!(
            !out.status.success(),
            "expected failure for args {args:?}, got success"
        );
    }
}

#[test]
fn headless_wayland_renders_all_states_custom_theme_and_toggles() {
    let Some(river) = HeadlessRiver::start() else {
        return;
    };

    let bin_dir = river.runtime_path.join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let wpctl_log = river.runtime_path.join("wpctl.log");

    // Fallback placement on default 1280x720 headless output:
    // place(1280 - 40, 16, 1280, 720) -> card.min_x = 1220, card.min_y = 30, size 40x184.
    let card_x = 1220_u32;
    let card_y = 30_u32;
    let card_w = 40_u32;
    let card_h = 184_u32;

    let accent = rgb_from_hex(0x3fa9f5);
    let accent2 = rgb_from_hex(0x8fe3f0);
    let base = rgb_from_hex(0x0b1826);
    let dim = rgb_from_hex(0x8eabc4);
    let urgent = rgb_from_hex(0xf2707a);

    let cases = [
        ("normal", "Volume: 0.65", accent, accent),
        ("boosted", "Volume: 1.25", accent2, accent2),
        ("muted", "Volume: 0.65 [MUTED]", dim, urgent),
    ];

    for (name, wpctl_out, expected_fill, expected_mark) in cases {
        write_fake_wpctl(&bin_dir, wpctl_out, &wpctl_log);

        let wvol_guard = river.spawn_wvol(&bin_dir, &[], name);
        let shot_path = river.runtime_path.join(format!("{name}.png"));
        let mid_y = card_y + card_h / 2;

        let (w, h, pixels) =
            river.wait_for_pixel(&shot_path, card_x, mid_y, accent, &wvol_guard, name);
        river.assert_isolated(wvol_guard.id(), name);
        assert_eq!(
            (w, h),
            (1280, 720),
            "{name}: unexpected headless output size"
        );

        // 1-pixel accent border in every state and base inside border.
        assert_eq!(
            rgb_at(&pixels, w, card_x + 1, mid_y),
            base,
            "{name}: pixel inside border must be base"
        );

        // Outside the card stays untouched background.
        assert_eq!(
            rgb_at(&pixels, w, card_x - 10, mid_y),
            [0, 0, 0],
            "{name}: drew outside the card"
        );

        // Label hits exact full mark colour (verifying crisp 1x rendering).
        let label_mark_pixels = count_color_in_rect(
            &pixels,
            w,
            card_x + 1,
            card_y + 1,
            card_x + card_w - 1,
            card_y + 22,
            expected_mark,
        );
        assert!(
            label_mark_pixels >= 15,
            "{name}: expected >=15 crisp full-mark pixels in label, found {label_mark_pixels}"
        );

        // Track fill reflects normal / boosted / muted state.
        let fill_pixels = count_color_in_rect(
            &pixels,
            w,
            card_x + 1,
            card_y + 25,
            card_x + card_w - 1,
            card_y + card_h - 1,
            expected_fill,
        );
        assert!(
            fill_pixels > 50,
            "{name}: expected >50 track fill pixels of {expected_fill:?}, found {fill_pixels}"
        );

        // Single-instance toggle: launching wvol again stops the open instance cleanly.
        river.toggle_wvol(&bin_dir, &[], name);
        let first_status = wvol_guard.wait_exit(Duration::from_secs(3));
        assert!(
            first_status.success(),
            "{name}: first wvol should exit 0 after toggle, got {first_status}"
        );
    }

    // Custom --colors theme check.
    write_fake_wpctl(&bin_dir, "Volume: 0.50", &wpctl_log);
    let custom_css = river.runtime_path.join("custom.css");
    fs::write(
        &custom_css,
        "@define-color base #102030;\n@define-color accent #ff5500;\n",
    )
    .expect("write custom colors.css");

    let custom_args = [OsStr::new("--colors"), custom_css.as_os_str()];
    let wvol_guard = river.spawn_wvol(&bin_dir, &custom_args, "custom");
    let shot_path = river.runtime_path.join("custom.png");
    let mid_y = card_y + card_h / 2;
    let (w, _h, pixels) = river.wait_for_pixel(
        &shot_path,
        card_x,
        mid_y,
        rgb_from_hex(0xff5500),
        &wvol_guard,
        "custom",
    );
    assert_eq!(
        rgb_at(&pixels, w, card_x + 1, mid_y),
        rgb_from_hex(0x102030),
        "custom theme base mismatch"
    );

    river.toggle_wvol(&bin_dir, &custom_args, "custom");
    assert!(wvol_guard.wait_exit(Duration::from_secs(3)).success());
}

#[test]
fn headless_wayland_pointer_scroll_keyboard_and_hidpi() {
    let Some(river) = HeadlessRiver::start() else {
        return;
    };

    let bin_dir = river.runtime_path.join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let wpctl_log = river.runtime_path.join("input-wpctl.log");
    write_fake_wpctl(&bin_dir, "Volume: 0.65", &wpctl_log);

    let mut driver = WaylandDriver::connect(&river);
    let accent = rgb_from_hex(0x3fa9f5);
    let base = rgb_from_hex(0x0b1826);
    let urgent = rgb_from_hex(0xf2707a);

    // Position the virtual pointer at (600, 12) before launching wvol so the card
    // opens directly under the pointer at card.min = (600 - 20, 12 + 14) = (580, 26).
    driver.move_abs(600, 12, 1280, 720);

    let wvol_guard = river.spawn_wvol(&bin_dir, &[], "input");
    let shot_placed = river.runtime_path.join("input-placed.png");
    let card_x = 580_u32;
    let card_y = 26_u32;
    let mid_y = card_y + 92;

    let (w, h, pixels) = river.wait_for_pixel(
        &shot_placed,
        card_x,
        mid_y,
        accent,
        &wvol_guard,
        "pointer-place",
    );
    river.assert_isolated(wvol_guard.id(), "input");
    assert_eq!((w, h), (1280, 720));
    assert_eq!(rgb_at(&pixels, w, card_x + 1, mid_y), base);

    // End-to-end issue #1 regression: 60 fractional negative scroll-up deltas (-0.25)
    // through real Wayland wl_fixed -> river -> wvol must step 65 -> 70.
    for _ in 0..60 {
        driver.scroll_vertical(-0.25);
    }
    wait_for_log_line(
        &wpctl_log,
        "set-volume -l 1.50 @DEFAULT_AUDIO_SINK@ 0.70",
        Duration::from_secs(3),
    );

    // Real XKB keyboard check: evdev scancode 30 (QWERTY 'a', remapped to 'k' in TEST_KEYMAP)
    // must increase volume 70 -> 75, proving compositor XKB keymaps are used.
    driver.tap_key(30);
    wait_for_log_line(
        &wpctl_log,
        "set-volume -l 1.50 @DEFAULT_AUDIO_SINK@ 0.75",
        Duration::from_secs(3),
    );

    // Click the percentage label to mute; verify wpctl set-mute 1 and urgent label pixels.
    driver.move_abs(card_x + 20, card_y + 12, 1280, 720);
    driver.click(0x110); // BTN_LEFT
    wait_for_log_line(
        &wpctl_log,
        "set-mute @DEFAULT_AUDIO_SINK@ 1",
        Duration::from_secs(3),
    );
    let shot_muted = river.runtime_path.join("input-muted.png");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let (mw, _mh, mpix) = river.capture_png(&shot_muted);
        if count_color_in_rect(
            &mpix,
            mw,
            card_x + 1,
            card_y + 1,
            card_x + 39,
            card_y + 22,
            urgent,
        ) >= 15
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "muted label never rendered urgent pixels"
        );
        thread::sleep(Duration::from_millis(30));
    }

    // Press the top of the track while muted -> must set volume 1.50 BEFORE unmuting (set-mute 0).
    driver.move_abs(card_x + 20, card_y + 42, 1280, 720);
    driver.click(0x110);
    let lines = wait_for_log_line(
        &wpctl_log,
        "set-mute @DEFAULT_AUDIO_SINK@ 0",
        Duration::from_secs(3),
    );
    let vol_idx = lines
        .iter()
        .rposition(|l| l.starts_with("set-volume "))
        .expect("set-volume logged before unmute");
    let unmute_idx = lines
        .iter()
        .rposition(|l| l == "set-mute @DEFAULT_AUDIO_SINK@ 0")
        .expect("set-mute 0 logged");
    assert!(
        vol_idx < unmute_idx,
        "set-volume must precede set-mute 0; log:\n{}",
        lines.join("\n")
    );

    // Click outside the card -> closes wvol cleanly with exit 0.
    driver.move_abs(50, 50, 1280, 720);
    driver.click(0x110);
    assert!(
        wvol_guard.wait_exit(Duration::from_secs(3)).success(),
        "outside click should close wvol with exit 0"
    );

    // Real 2x HiDPI output test via zwlr_output_manager_v1:
    // Logical size becomes 640x360 while physical pixels stay 1280x720 (scale = 2).
    driver.set_output_scale(2.0);
    driver.move_abs(640, 24, 1280, 720); // logical (320, 12) -> card logical (300, 26) -> physical (600, 52)
    write_fake_wpctl(&bin_dir, "Volume: 1.00", &wpctl_log);

    let hidpi_guard = river.spawn_wvol(&bin_dir, &[], "hidpi");
    let shot_hidpi = river.runtime_path.join("hidpi-2x.png");
    let phys_x = 600_u32;
    let phys_y = 52_u32;
    let phys_mid_y = phys_y + 184; // mid-height of 368px-tall 2x card

    let (hw, hh, hpix) = river.wait_for_pixel(
        &shot_hidpi,
        phys_x,
        phys_mid_y,
        accent,
        &hidpi_guard,
        "hidpi-2x",
    );
    assert_eq!((hw, hh), (1280, 720));

    // At scale 2, the 1-surface-pixel border is 2 physical pixels wide, followed by base.
    assert_eq!(rgb_at(&hpix, hw, phys_x, phys_mid_y), accent);
    assert_eq!(rgb_at(&hpix, hw, phys_x + 1, phys_mid_y), accent);
    assert_eq!(rgb_at(&hpix, hw, phys_x + 2, phys_mid_y), base);

    // Crisp 2x label must contain dense full-accent pixels.
    let hidpi_label = count_color_in_rect(
        &hpix,
        hw,
        phys_x + 2,
        phys_y + 2,
        phys_x + 78,
        phys_y + 44,
        accent,
    );
    assert!(
        hidpi_label >= 60,
        "2x HiDPI label expected >=60 exact accent pixels, found {hidpi_label}"
    );

    // Close via real XKB 'q' key (evdev scancode 16 -> XKB keycode 24 -> Keysym::q).
    driver.tap_key(16);
    assert!(
        hidpi_guard.wait_exit(Duration::from_secs(3)).success(),
        "pressing 'q' should close wvol with exit 0"
    );
}

#[test]
fn headless_cage_reports_missing_layer_shell_cleanly() {
    let Some(cage_path) = headless_tool("cage") else {
        return;
    };

    let runtime_dir = tempfile::Builder::new()
        .prefix("wc-")
        .tempdir_in("/tmp")
        .expect("create short private runtime dir");
    let runtime_path = runtime_dir.path().to_path_buf();
    let bin_dir = runtime_path.join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let wpctl_log = runtime_path.join("wpctl.log");
    write_fake_wpctl(&bin_dir, "Volume: 0.50", &wpctl_log);

    let cage = Command::new(&cage_path)
        .args(["--", "/usr/bin/sleep", "5"])
        .env("XDG_RUNTIME_DIR", &runtime_path)
        .env("XDG_CONFIG_HOME", &runtime_path)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .env("WLR_RENDERER", "pixman")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn headless cage");
    let _cage_guard = ChildGuard::new(cage, None);

    let deadline = Instant::now() + Duration::from_secs(5);
    let wayland_display = loop {
        if let Some(sock) = find_wayland_socket(&runtime_path) {
            break sock;
        }
        assert!(
            Instant::now() < deadline,
            "cage never created Wayland socket"
        );
        thread::sleep(Duration::from_millis(25));
    };

    let output = Command::new(WVOL_BIN)
        .env("XDG_RUNTIME_DIR", &runtime_path)
        .env("XDG_CONFIG_HOME", &runtime_path)
        .env("WAYLAND_DISPLAY", &wayland_display)
        .env("PATH", &bin_dir)
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .output()
        .expect("run wvol under cage");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("wlr-layer-shell"),
        "expected wlr-layer-shell error message, got: {stderr}"
    );
}
