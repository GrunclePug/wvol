use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;

const WVOL_BIN: &str = env!("CARGO_BIN_EXE_wvol");

/// Stops a spawned child process by PID on drop so tests never leak compositors or overlays.
struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn id(&self) -> u32 {
        self.child.as_ref().expect("child still owned").id()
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
                panic!("child process did not exit within {timeout:?}");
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
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn write_fake_wpctl(bin_dir: &Path, output_line: &str) {
    let wpctl = bin_dir.join("wpctl");
    let script =
        format!("#!/bin/sh\nif [ \"$1\" = \"get-volume\" ]; then\n  echo '{output_line}'\nfi\n");
    fs::write(&wpctl, script).expect("write fake wpctl");
    fs::set_permissions(&wpctl, fs::Permissions::from_mode(0o755)).expect("chmod fake wpctl");
}

fn prepend_path(bin_dir: &Path) -> std::ffi::OsString {
    let mut paths = vec![bin_dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).expect("join PATH")
}

/// Starts an isolated headless `river` + `swm` session inside a short private `XDG_RUNTIME_DIR`.
struct HeadlessRiver {
    _runtime_dir: TempDir,
    runtime_path: PathBuf,
    wayland_display: String,
    _river: ChildGuard,
}

impl HeadlessRiver {
    fn start() -> Option<Self> {
        find_in_path("river")?;
        find_in_path("swm")?;
        find_in_path("grim")?;

        // Keep runtime dir short so Unix socket paths stay well below 108 bytes.
        let runtime_dir = tempfile::Builder::new()
            .prefix("wv-")
            .tempdir_in("/tmp")
            .expect("create short private runtime dir");
        let runtime_path = runtime_dir.path().to_path_buf();

        let river = Command::new("river")
            .args(["-no-xwayland", "-c", "swm"])
            .env("XDG_RUNTIME_DIR", &runtime_path)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WLR_RENDERER", "pixman")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn headless river");
        let river_guard = ChildGuard::new(river);

        let deadline = Instant::now() + Duration::from_secs(5);
        let wayland_display = loop {
            if let Some(sock) = find_wayland_socket(&runtime_path) {
                break sock;
            }
            assert!(
                Instant::now() < deadline,
                "headless river never created a Wayland socket in {}",
                runtime_path.display()
            );
            thread::sleep(Duration::from_millis(25));
        };

        // Give `swm` a brief moment to bind `river_layer_shell_v1`.
        thread::sleep(Duration::from_millis(200));

        Some(Self {
            _runtime_dir: runtime_dir,
            runtime_path,
            wayland_display,
            _river: river_guard,
        })
    }

    fn command(&self, bin: impl AsRef<OsStr>, path_env: &OsStr) -> Command {
        let mut cmd = Command::new(bin);
        cmd.env("XDG_RUNTIME_DIR", &self.runtime_path)
            .env("WAYLAND_DISPLAY", &self.wayland_display)
            .env("PATH", path_env)
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS");
        cmd
    }

    fn capture_png(&self, out_path: &Path, path_env: &OsStr) -> (u32, u32, Vec<u8>) {
        let status = self
            .command("grim", path_env)
            .arg(out_path)
            .status()
            .expect("run grim");
        assert!(status.success(), "grim failed: {status}");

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
    [
        ((hex >> 16) & 0xff) as u8,
        ((hex >> 8) & 0xff) as u8,
        (hex & 0xff) as u8,
    ]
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

#[test]
fn cli_flags_version_and_validation() {
    for flag in ["--version", "-V"] {
        let out = Command::new(WVOL_BIN)
            .arg(flag)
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
            .env_remove("WAYLAND_DISPLAY")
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
        eprintln!("skipping headless Wayland test: river, swm, or grim not found on PATH");
        return;
    };

    let bin_dir = river.runtime_path.join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    let path_env = prepend_path(&bin_dir);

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
        ("normal", "Volume: 0.65", accent, None),
        ("boosted", "Volume: 1.25", accent2, None),
        ("muted", "Volume: 0.65 [MUTED]", dim, Some(urgent)),
    ];

    for (name, wpctl_out, expected_fill, expected_urgent) in cases {
        write_fake_wpctl(&bin_dir, wpctl_out);

        let wvol = river
            .command(WVOL_BIN, &path_env)
            .env("XDG_CONFIG_HOME", &river.runtime_path) // ensure built-in defaults
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn wvol");
        let wvol_guard = ChildGuard::new(wvol);

        // Wait past PLACE_WAIT (150ms) so fallback placement renders and commits.
        thread::sleep(Duration::from_millis(350));

        // Verify wvol runs inside our isolated private XDG_RUNTIME_DIR before screenshotting.
        let environ = fs::read_to_string(format!("/proc/{}/environ", wvol_guard.id()))
            .expect("read /proc/<pid>/environ");
        let expected_xdg = format!("XDG_RUNTIME_DIR={}", river.runtime_path.display());
        assert!(
            environ.split('\0').any(|entry| entry == expected_xdg),
            "{name}: wvol not isolated in private XDG_RUNTIME_DIR"
        );

        let shot_path = river.runtime_path.join(format!("{name}.png"));
        let (w, h, pixels) = river.capture_png(&shot_path, &path_env);
        assert_eq!(
            (w, h),
            (1280, 720),
            "{name}: unexpected headless output size"
        );

        // 1-pixel accent border in every state (left edge mid-height) and base inside border.
        let mid_y = card_y + card_h / 2;
        assert_eq!(
            rgb_at(&pixels, w, card_x, mid_y),
            accent,
            "{name}: outer border pixel must be accent"
        );
        assert_eq!(
            rgb_at(&pixels, w, card_x + 1, mid_y),
            base,
            "{name}: pixel inside border must be base"
        );

        // Outside the card stays untouched background (all zeros in headless river).
        assert_eq!(
            rgb_at(&pixels, w, card_x - 10, mid_y),
            [0, 0, 0],
            "{name}: drew outside the card"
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

        if let Some(urgent_rgb) = expected_urgent {
            let urgent_pixels = count_color_in_rect(
                &pixels,
                w,
                card_x + 1,
                card_y + 1,
                card_x + card_w - 1,
                card_y + card_h - 1,
                urgent_rgb,
            );
            assert!(
                urgent_pixels > 10,
                "{name}: expected urgent pixels in muted state, found {urgent_pixels}"
            );
        }

        // Single-instance toggle: launching wvol again stops the open instance cleanly.
        let toggle_status = river
            .command(WVOL_BIN, &path_env)
            .env("XDG_CONFIG_HOME", &river.runtime_path)
            .status()
            .expect("run second wvol toggle");
        assert!(toggle_status.success(), "{name}: toggle invocation failed");

        let first_status = wvol_guard.wait_exit(Duration::from_secs(3));
        assert!(
            first_status.success(),
            "{name}: first wvol should exit 0 after toggle, got {first_status}"
        );
    }

    // Custom --colors theme check.
    write_fake_wpctl(&bin_dir, "Volume: 0.50");
    let custom_css = river.runtime_path.join("custom.css");
    fs::write(
        &custom_css,
        "@define-color base #102030;\n@define-color accent #ff5500;\n",
    )
    .expect("write custom colors.css");

    let wvol = river
        .command(WVOL_BIN, &path_env)
        .arg("--colors")
        .arg(&custom_css)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn wvol with custom colors");
    let wvol_guard = ChildGuard::new(wvol);
    thread::sleep(Duration::from_millis(350));

    let shot_path = river.runtime_path.join("custom.png");
    let (w, _h, pixels) = river.capture_png(&shot_path, &path_env);
    let mid_y = card_y + card_h / 2;
    assert_eq!(
        rgb_at(&pixels, w, card_x, mid_y),
        rgb_from_hex(0xff5500),
        "custom theme accent border mismatch"
    );
    assert_eq!(
        rgb_at(&pixels, w, card_x + 1, mid_y),
        rgb_from_hex(0x102030),
        "custom theme base mismatch"
    );

    let toggle = river
        .command(WVOL_BIN, &path_env)
        .arg("--colors")
        .arg(&custom_css)
        .status()
        .expect("toggle custom wvol");
    assert!(toggle.success());
    assert!(wvol_guard.wait_exit(Duration::from_secs(3)).success());
}

#[test]
fn headless_cage_reports_missing_layer_shell_cleanly() {
    if find_in_path("cage").is_none() {
        return;
    }

    let runtime_dir = tempfile::Builder::new()
        .prefix("wc-")
        .tempdir_in("/tmp")
        .expect("create short private runtime dir");
    let runtime_path = runtime_dir.path().to_path_buf();
    let bin_dir = runtime_path.join("bin");
    fs::create_dir_all(&bin_dir).expect("create fake bin dir");
    write_fake_wpctl(&bin_dir, "Volume: 0.50");
    let path_env = prepend_path(&bin_dir);

    let cage = Command::new("cage")
        .args(["--", "sleep", "5"])
        .env("XDG_RUNTIME_DIR", &runtime_path)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .env("WLR_RENDERER", "pixman")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn headless cage");
    let _cage_guard = ChildGuard::new(cage);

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
        .env("WAYLAND_DISPLAY", &wayland_display)
        .env("PATH", &path_env)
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
