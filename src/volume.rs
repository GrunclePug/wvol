use std::ffi::OsString;
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result, anyhow, bail};

const SINK: &str = "@DEFAULT_AUDIO_SINK@";

/// Audio sink state: volume in percent and muted flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub value: i32,
    pub muted: bool,
}

/// Incremental change queued for [`Setter`].
///
/// Separate optional fields let rapid updates coalesce without losing an
/// explicit volume adjustment when a mute toggle follows immediately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Update {
    pub volume: Option<i32>,
    pub muted: Option<bool>,
}

impl Update {
    pub const fn set_volume(value: i32) -> Self {
        Self {
            volume: Some(value),
            muted: Some(false),
        }
    }

    pub const fn set_muted(muted: bool) -> Self {
        Self {
            volume: None,
            muted: Some(muted),
        }
    }

    fn is_empty(self) -> bool {
        self.volume.is_none() && self.muted.is_none()
    }

    fn merge(&mut self, next: Self) {
        if let Some(v) = next.volume {
            self.volume = Some(v);
        }
        if let Some(m) = next.muted {
            self.muted = Some(m);
        }
    }
}

/// Reads the default output's state through WirePlumber's `wpctl`.
pub fn get() -> Result<State> {
    get_with("wpctl")
}

fn get_with(cmd: impl AsRef<std::ffi::OsStr>) -> Result<State> {
    let output = Command::new(cmd)
        .args(["get-volume", SINK])
        .output()
        .context("wpctl get-volume")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.trim();
        if msg.is_empty() {
            bail!("wpctl get-volume: exited with {}", output.status);
        }
        bail!("wpctl get-volume: {}: {msg}", output.status);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse(&stdout)
}

/// Parses `wpctl`'s `"Volume: 0.45"` or `"Volume: 0.45 [MUTED]"` output.
pub fn parse(out: &str) -> Result<State> {
    let mut fields = out.split_whitespace();
    let Some("Volume:") = fields.next() else {
        bail!("wpctl get-volume: unexpected output {:?}", out.trim());
    };
    let Some(raw) = fields.next() else {
        bail!("wpctl get-volume: unexpected output {:?}", out.trim());
    };
    let v: f64 = raw
        .parse()
        .map_err(|_| anyhow!("wpctl get-volume: {raw:?} is not a volume"))?;
    if !v.is_finite() || v < 0.0 {
        bail!("wpctl get-volume: {raw:?} is not a valid volume");
    }
    let pct_f = (v * 100.0).round();
    if pct_f > f64::from(i32::MAX) {
        bail!("wpctl get-volume: {raw:?} is out of range");
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "pct_f is verified finite, >= 0.0, and <= i32::MAX"
    )]
    let value = pct_f as i32;
    let muted = fields.any(|tok| tok == "[MUTED]");
    Ok(State { value, muted })
}

struct Shared {
    pending: Update,
    closed: bool,
}

/// Cloneable handle for queueing updates on a running [`Setter`].
#[derive(Clone)]
pub struct SetterHandle {
    shared: Arc<(Mutex<Shared>, Condvar)>,
}

impl SetterHandle {
    /// Queues `update` to be applied, coalescing with any not-yet-applied update.
    pub fn apply(&self, update: Update) {
        if update.is_empty() {
            return;
        }
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.pending.merge(update);
        cvar.notify_one();
    }
}

/// Applies volume changes on a background worker thread, one `wpctl` invocation
/// at a time. Rapid updates (such as dragging) coalesce to the latest state.
pub struct Setter {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    handle: Option<JoinHandle<Result<()>>>,
}

impl Setter {
    /// Returns a handle that queues updates for this setter.
    pub fn handle(&self) -> SetterHandle {
        SetterHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    /// Starts a background setter for a sink currently in state `cur`, capping
    /// `wpctl set-volume` at `max` percent.
    pub fn start(cur: State, max: i32) -> Result<Self> {
        Self::start_with(OsString::from("wpctl"), cur, max)
    }

    fn start_with(cmd: OsString, mut cur: State, max: i32) -> Result<Self> {
        let shared = Arc::new((
            Mutex::new(Shared {
                pending: Update::default(),
                closed: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("wvol-setter".into())
            .spawn(move || -> Result<()> {
                let mut first_err: Option<anyhow::Error> = None;
                let mut desired_volume: Option<i32> = None;
                loop {
                    let next = {
                        let (lock, cvar) = &*worker_shared;
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while guard.pending.is_empty() && !guard.closed {
                            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        if guard.pending.is_empty() {
                            break;
                        }
                        std::mem::take(&mut guard.pending)
                    };
                    if let Err(err) = apply_with(&cmd, max, &mut cur, &mut desired_volume, next)
                        && first_err.is_none()
                    {
                        first_err = Some(err);
                    }
                }
                match first_err {
                    Some(err) => Err(err),
                    None => Ok(()),
                }
            })
            .context("spawn volume setter thread")?;

        Ok(Self {
            shared,
            handle: Some(handle),
        })
    }

    /// Applies the last requested update, joins the worker thread, and returns
    /// the first `wpctl` error if any occurred.
    pub fn close(mut self) -> Result<()> {
        self.signal_close();
        match self.handle.take() {
            Some(handle) => match handle.join() {
                Ok(res) => res,
                Err(_) => bail!("volume setter thread panicked"),
            },
            None => Ok(()),
        }
    }

    fn signal_close(&self) {
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.closed = true;
        cvar.notify_one();
    }
}

impl Drop for Setter {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            self.signal_close();
            let _ = handle.join();
        }
    }
}

/// Runs `wpctl` for fields requested by `update`.
///
/// `desired_volume` persists an unapplied explicit volume across retries so a
/// transient `set-volume` error never lets a subsequent unmute resume at a
/// stale level.
///
/// - When unmuting (or staying unmuted), `set-volume` runs before `set-mute 0`
///   so a muted sink never plays at its old volume, and an above-`--max` sink
///   is clamped to `max` before unmuting; a `set-volume` error aborts unmute.
/// - When muting, `set-mute 1` runs first so audio is silenced immediately even
///   if a coalesced `set-volume` fails, and then any explicitly queued volume
///   is still applied.
fn apply_with(
    cmd: &OsString,
    max: i32,
    cur: &mut State,
    desired_volume: &mut Option<i32>,
    update: Update,
) -> Result<()> {
    if let Some(v) = update.volume {
        *desired_volume = Some(v);
    }

    let target_muted = update.muted.unwrap_or(cur.muted);
    let target_volume = match *desired_volume {
        Some(v) => Some(v),
        None if !target_muted && cur.muted && cur.value > max => Some(max),
        None => None,
    };

    if target_muted {
        let mut first_err = None;
        if !cur.muted {
            match set_mute(cmd, true) {
                Ok(()) => cur.muted = true,
                Err(err) => first_err = Some(err),
            }
        }
        if let Some(v) = target_volume {
            if v == cur.value {
                *desired_volume = None;
            } else {
                match set_volume(cmd, max, v) {
                    Ok(()) => {
                        cur.value = v;
                        *desired_volume = None;
                    }
                    Err(err) if first_err.is_none() => first_err = Some(err),
                    Err(_) => {}
                }
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    } else {
        if let Some(v) = target_volume {
            if v == cur.value {
                *desired_volume = None;
            } else {
                set_volume(cmd, max, v)?;
                cur.value = v;
                *desired_volume = None;
            }
        }
        if cur.muted {
            set_mute(cmd, false)?;
            cur.muted = false;
        }
        Ok(())
    }
}

fn set_volume(cmd: &OsString, max: i32, value: i32) -> Result<()> {
    let limit = format!("{:.2}", f64::from(max) / 100.0);
    let level = format!("{:.2}", f64::from(value) / 100.0);
    run_wpctl(
        cmd,
        &["set-volume", "-l", &limit, SINK, &level],
        "set-volume",
    )
}

fn set_mute(cmd: &OsString, muted: bool) -> Result<()> {
    let mute = if muted { "1" } else { "0" };
    run_wpctl(cmd, &["set-mute", SINK, mute], "set-mute")
}

fn run_wpctl(cmd: &OsString, args: &[&str], label: &str) -> Result<()> {
    let output = Command::new(cmd)
        .args(args)
        .output()
        .with_context(|| format!("wpctl {label}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        if detail.is_empty() {
            bail!("wpctl {label}: exited with {}", output.status);
        }
        bail!("wpctl {label}: {}: {detail}", output.status);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::path::Path;
    use std::process::Stdio;
    use std::time::Duration;

    use tempfile::tempdir;

    use super::*;

    /// Writes an executable shell script from a child process so the test
    /// process never holds a writable fd across a concurrent `fork()`, avoiding
    /// intermittent Linux `ETXTBSY` errors under parallel `cargo test`.
    fn write_script(path: &Path, body: &str) {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn parse_valid_and_invalid_wpctl_output() {
        let valid = [
            (
                "Volume: 0.45\n",
                State {
                    value: 45,
                    muted: false,
                },
            ),
            (
                "Volume: 1.20 [MUTED]\n",
                State {
                    value: 120,
                    muted: true,
                },
            ),
            (
                "Volume: 0.07\n",
                State {
                    value: 7,
                    muted: false,
                },
            ),
            (
                "Volume: 0.00\n",
                State {
                    value: 0,
                    muted: false,
                },
            ),
            (
                "Volume: 1.50 [MUTED]\n",
                State {
                    value: 150,
                    muted: true,
                },
            ),
        ];
        for (raw, want) in valid {
            assert_eq!(parse(raw).unwrap(), want, "parse({raw:?})");
        }

        let invalid = [
            "",
            "Volume:",
            "Volume: loud",
            "Volume: -0.25",
            "Volume: NaN",
            "Volume: inf",
            "Error: no sink",
        ];
        for bad in invalid {
            assert!(parse(bad).is_err(), "parse({bad:?}) should fail");
        }
    }

    #[test]
    fn setter_applies_volume_before_unmute_and_coalesces() {
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("calls.log");
        let fake_wpctl = dir.path().join("wpctl");

        let script = format!("#!/bin/sh\necho \"$*\" >> {:?}\n", log_path.as_os_str());
        write_script(&fake_wpctl, &script);

        let setter = Setter::start_with(
            fake_wpctl.into_os_string(),
            State {
                value: 80,
                muted: true,
            },
            150,
        )
        .unwrap();

        // Changing volume while muted must set volume first, then unmute.
        setter.handle().apply(Update::set_volume(35));
        setter.close().unwrap();

        let calls = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        assert_eq!(
            lines,
            vec![
                "set-volume -l 1.50 @DEFAULT_AUDIO_SINK@ 0.35",
                "set-mute @DEFAULT_AUDIO_SINK@ 0",
            ]
        );
    }

    #[test]
    fn get_with_fake_wpctl() {
        let dir = tempdir().unwrap();
        let fake_wpctl = dir.path().join("wpctl");
        write_script(&fake_wpctl, "#!/bin/sh\necho 'Volume: 0.65 [MUTED]'\n");

        let st = get_with(&fake_wpctl).unwrap();
        assert_eq!(
            st,
            State {
                value: 65,
                muted: true,
            }
        );
    }

    #[test]
    fn setter_coalesces_rapid_updates_and_reports_errors() {
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("calls.log");
        let fake_wpctl = dir.path().join("wpctl");

        // Sleep briefly on each invocation so queued updates coalesce to the final one.
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> {:?}\nsleep 0.04\n",
            log_path.as_os_str()
        );
        write_script(&fake_wpctl, &script);

        let setter = Setter::start_with(
            fake_wpctl.into_os_string(),
            State {
                value: 50,
                muted: false,
            },
            150,
        )
        .unwrap();
        let h = setter.handle();
        for v in 51..=70 {
            h.apply(Update::set_volume(v));
        }
        setter.close().unwrap();

        let calls = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        assert!(
            lines.len() < 20,
            "expected rapid updates to coalesce, got {} calls",
            lines.len()
        );
        assert_eq!(
            lines.last().copied(),
            Some("set-volume -l 1.50 @DEFAULT_AUDIO_SINK@ 0.70")
        );

        // Failing wpctl propagates an error from close().
        let failing_wpctl = dir.path().join("wpctl-fail");
        write_script(&failing_wpctl, "#!/bin/sh\necho 'boom' >&2\nexit 1\n");

        let failing = Setter::start_with(
            failing_wpctl.into_os_string(),
            State {
                value: 50,
                muted: false,
            },
            150,
        )
        .unwrap();
        failing.handle().apply(Update::set_volume(60));
        let err = failing.close().unwrap_err();
        assert!(
            err.to_string().contains("boom"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn setter_above_max_skips_volume_on_pure_mute_but_clamps_on_explicit_or_unmute() {
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("above-max.log");
        let fake_wpctl = dir.path().join("wpctl");

        let script = format!("#!/bin/sh\necho \"$*\" >> {:?}\n", log_path.as_os_str());
        write_script(&fake_wpctl, &script);

        // Sink started unmuted at 200% with --max 150: pure mute must NOT rewrite volume.
        let setter = Setter::start_with(
            fake_wpctl.clone().into_os_string(),
            State {
                value: 200,
                muted: false,
            },
            150,
        )
        .unwrap();
        setter.handle().apply(Update::set_muted(true));
        setter.close().unwrap();

        let calls = fs::read_to_string(&log_path).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            vec!["set-mute @DEFAULT_AUDIO_SINK@ 1"]
        );

        // Sink started muted at 200% with --max 150: unmuting via pure toggle or
        // selecting 150% MUST write set-volume 1.50 before set-mute 0.
        for (name, update) in [
            ("pure unmute", Update::set_muted(false)),
            ("select max", Update::set_volume(150)),
        ] {
            fs::write(&log_path, "").unwrap();
            let setter = Setter::start_with(
                fake_wpctl.clone().into_os_string(),
                State {
                    value: 200,
                    muted: true,
                },
                150,
            )
            .unwrap();
            setter.handle().apply(update);
            setter.close().unwrap();

            let calls = fs::read_to_string(&log_path).unwrap();
            assert_eq!(
                calls.lines().collect::<Vec<_>>(),
                vec![
                    "set-volume -l 1.50 @DEFAULT_AUDIO_SINK@ 1.50",
                    "set-mute @DEFAULT_AUDIO_SINK@ 0",
                ],
                "{name}"
            );
        }

        // Sink started at 200% with --max 150: explicitly moving down, back to 150%,
        // and muting (even when coalesced) preserves the explicit 150% write.
        let slow_wpctl = dir.path().join("wpctl-slow");
        let slow_script = format!(
            "#!/bin/sh\necho \"$*\" >> {:?}\nsleep 0.04\n",
            log_path.as_os_str()
        );
        write_script(&slow_wpctl, &slow_script);
        fs::write(&log_path, "").unwrap();

        let setter = Setter::start_with(
            slow_wpctl.into_os_string(),
            State {
                value: 200,
                muted: false,
            },
            150,
        )
        .unwrap();
        let h = setter.handle();
        h.apply(Update::set_volume(140));
        thread::sleep(Duration::from_millis(10));
        h.apply(Update::set_volume(150));
        h.apply(Update::set_muted(true));
        setter.close().unwrap();

        let calls = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        assert!(
            lines.contains(&"set-volume -l 1.50 @DEFAULT_AUDIO_SINK@ 1.50"),
            "explicit 1.50 adjustment must not be dropped; log:\n{calls}"
        );
        assert!(
            lines.contains(&"set-mute @DEFAULT_AUDIO_SINK@ 1"),
            "mute must be applied; log:\n{calls}"
        );
    }

    #[test]
    fn setter_applies_volume_when_coalesced_with_mute_and_mutes_even_if_volume_fails() {
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("coalesce-mute.log");
        let fake_wpctl = dir.path().join("wpctl");

        let script = format!(
            "#!/bin/sh\necho \"$*\" >> {:?}\nsleep 0.04\n",
            log_path.as_os_str()
        );
        write_script(&fake_wpctl, &script);

        let setter = Setter::start_with(
            fake_wpctl.into_os_string(),
            State {
                value: 50,
                muted: false,
            },
            150,
        )
        .unwrap();
        let h = setter.handle();
        h.apply(Update::set_volume(60));
        thread::sleep(Duration::from_millis(10));
        h.apply(Update::set_volume(80));
        h.apply(Update::set_muted(true));
        setter.close().unwrap();

        let calls = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        assert!(
            lines.contains(&"set-volume -l 1.50 @DEFAULT_AUDIO_SINK@ 0.80"),
            "coalesced 0.80 volume change must not be dropped; log:\n{calls}"
        );
        assert!(
            lines.contains(&"set-mute @DEFAULT_AUDIO_SINK@ 1"),
            "mute must be applied; log:\n{calls}"
        );

        // If set-volume fails during a coalesced volume+mute update, set-mute 1
        // runs first so audio is silenced while the error is still reported.
        let partial_fail = dir.path().join("wpctl-vol-fail");
        let fail_log = dir.path().join("vol-fail.log");
        let fail_script = format!(
            "#!/bin/sh\necho \"$*\" >> {:?}\nif [ \"$1\" = \"set-volume\" ]; then\n  echo 'vol failed' >&2\n  exit 1\nfi\n",
            fail_log.as_os_str()
        );
        write_script(&partial_fail, &fail_script);

        let mut cur = State {
            value: 50,
            muted: false,
        };
        let mut desired = None;
        let err = apply_with(
            &partial_fail.into_os_string(),
            150,
            &mut cur,
            &mut desired,
            Update {
                volume: Some(80),
                muted: Some(true),
            },
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("vol failed"),
            "unexpected: {err:#}"
        );
        assert!(cur.muted, "sink should be muted despite set-volume error");
        assert_eq!(desired, Some(80), "unapplied volume should remain pending");
        let recorded = fs::read_to_string(&fail_log).unwrap();
        assert_eq!(
            recorded.lines().collect::<Vec<_>>(),
            vec![
                "set-mute @DEFAULT_AUDIO_SINK@ 1",
                "set-volume -l 1.50 @DEFAULT_AUDIO_SINK@ 0.80",
            ]
        );
    }

    #[test]
    fn setter_retries_failed_volume_before_later_unmute() {
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("retry-unmute.log");
        let marker = dir.path().join("failed-once");
        let fake_wpctl = dir.path().join("wpctl");

        // Fail the first set-volume call only; succeed thereafter.
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> {:?}\nif [ \"$1\" = \"set-volume\" ] && [ ! -f {:?} ]; then\n  : > {:?}\n  echo 'transient failure' >&2\n  exit 1\nfi\n",
            log_path.as_os_str(),
            marker.as_os_str(),
            marker.as_os_str()
        );
        write_script(&fake_wpctl, &script);
        let cmd = fake_wpctl.into_os_string();

        let mut cur = State {
            value: 100,
            muted: true,
        };
        let mut desired = None;

        // Selecting 20% while muted fails set-volume and must NOT unmute.
        assert!(apply_with(&cmd, 150, &mut cur, &mut desired, Update::set_volume(20)).is_err());
        assert!(cur.muted);
        assert_eq!(cur.value, 100);
        assert_eq!(desired, Some(20));

        // Subsequent pure mute toggle off must retry set-volume 0.20 before set-mute 0.
        apply_with(&cmd, 150, &mut cur, &mut desired, Update::set_muted(false)).unwrap();
        assert!(!cur.muted);
        assert_eq!(cur.value, 20);
        assert_eq!(desired, None);

        let recorded = fs::read_to_string(&log_path).unwrap();
        assert_eq!(
            recorded.lines().collect::<Vec<_>>(),
            vec![
                "set-volume -l 1.50 @DEFAULT_AUDIO_SINK@ 0.20",
                "set-volume -l 1.50 @DEFAULT_AUDIO_SINK@ 0.20",
                "set-mute @DEFAULT_AUDIO_SINK@ 0",
            ]
        );
    }
}
