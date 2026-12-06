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
    pending: Option<State>,
    closed: bool,
}

/// Cloneable handle for queueing states on a running [`Setter`].
#[derive(Clone)]
pub struct SetterHandle {
    shared: Arc<(Mutex<Shared>, Condvar)>,
}

impl SetterHandle {
    /// Queues `st` to be applied, replacing any not-yet-applied state.
    pub fn set(&self, st: State) {
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.pending = Some(st);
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
    /// Returns a handle that queues states for this setter.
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
                pending: None,
                closed: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("wvol-setter".into())
            .spawn(move || -> Result<()> {
                let mut first_err: Option<anyhow::Error> = None;
                loop {
                    let next = {
                        let (lock, cvar) = &*worker_shared;
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while guard.pending.is_none() && !guard.closed {
                            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        guard.pending.take()
                    };
                    let Some(st) = next else {
                        break;
                    };
                    if let Err(err) = apply_with(&cmd, max, &mut cur, st)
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

    /// Applies the last requested state, joins the worker thread, and returns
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

/// Runs `wpctl` for fields that differ between `cur` and `st`.
///
/// Updating volume runs before unmuting so a muted sink never plays briefly at
/// its previous level. When `st.muted` is true and the only difference is that
/// the slider clamped an above-`--max` starting volume to `max`, `set-volume`
/// is skipped so muting never rewrites the sink's volume, while coalesced
/// volume changes followed by mute are still applied.
fn apply_with(cmd: &OsString, max: i32, cur: &mut State, st: State) -> Result<()> {
    let clamp_only = st.muted && st.value == cur.value.min(max);
    if !clamp_only && st.value != cur.value {
        let limit = format!("{:.2}", f64::from(max) / 100.0);
        let level = format!("{:.2}", f64::from(st.value) / 100.0);
        run_wpctl(
            cmd,
            &["set-volume", "-l", &limit, SINK, &level],
            "set-volume",
        )?;
        cur.value = st.value;
    }
    if st.muted != cur.muted {
        let mute = if st.muted { "1" } else { "0" };
        run_wpctl(cmd, &["set-mute", SINK, mute], "set-mute")?;
        cur.muted = st.muted;
    }
    Ok(())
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
        setter.handle().set(State {
            value: 35,
            muted: false,
        });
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

        // Sleep briefly on each invocation so queued states coalesce to the final one.
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> {:?}\nsleep 0.04\n",
            log_path.as_os_str()
        );
        write_script(&fake_wpctl, &script);

        let setter = Setter::start_with(
            fake_wpctl.clone().into_os_string(),
            State {
                value: 50,
                muted: false,
            },
            150,
        )
        .unwrap();
        let h = setter.handle();
        for v in 51..=70 {
            h.set(State {
                value: v,
                muted: false,
            });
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
        failing.handle().set(State {
            value: 60,
            muted: false,
        });
        let err = failing.close().unwrap_err();
        assert!(
            err.to_string().contains("boom"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn setter_above_max_skips_volume_on_mute_but_clamps_before_unmute() {
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("above-max.log");
        let fake_wpctl = dir.path().join("wpctl");

        let script = format!("#!/bin/sh\necho \"$*\" >> {:?}\n", log_path.as_os_str());
        write_script(&fake_wpctl, &script);

        // Sink started unmuted at 200% with --max 150: muting must NOT rewrite volume.
        let setter = Setter::start_with(
            fake_wpctl.clone().into_os_string(),
            State {
                value: 200,
                muted: false,
            },
            150,
        )
        .unwrap();
        setter.handle().set(State {
            value: 150,
            muted: true,
        });
        setter.close().unwrap();

        let calls = fs::read_to_string(&log_path).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            vec!["set-mute @DEFAULT_AUDIO_SINK@ 1"]
        );

        // Sink started muted at 200% with --max 150: selecting 150% / unmuting MUST
        // write set-volume 1.50 before set-mute 0 so it never unmutes at 200%.
        fs::write(&log_path, "").unwrap();
        let setter = Setter::start_with(
            fake_wpctl.into_os_string(),
            State {
                value: 200,
                muted: true,
            },
            150,
        )
        .unwrap();
        setter.handle().set(State {
            value: 150,
            muted: false,
        });
        setter.close().unwrap();

        let calls = fs::read_to_string(&log_path).unwrap();
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            vec![
                "set-volume -l 1.50 @DEFAULT_AUDIO_SINK@ 1.50",
                "set-mute @DEFAULT_AUDIO_SINK@ 0",
            ]
        );
    }

    #[test]
    fn setter_applies_volume_when_coalesced_with_mute() {
        let dir = tempdir().unwrap();
        let log_path = dir.path().join("coalesce-mute.log");
        let fake_wpctl = dir.path().join("wpctl");

        // Sleep briefly so subsequent set-volume + mute coalesce while the first call runs.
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
        h.set(State {
            value: 60,
            muted: false,
        });
        thread::sleep(Duration::from_millis(10));
        // Coalesce a volume change to 80% immediately followed by mute.
        h.set(State {
            value: 80,
            muted: false,
        });
        h.set(State {
            value: 80,
            muted: true,
        });
        setter.close().unwrap();

        let calls = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        let vol80 = lines
            .iter()
            .position(|&l| l == "set-volume -l 1.50 @DEFAULT_AUDIO_SINK@ 0.80")
            .expect("coalesced 0.80 volume change must not be dropped");
        let mute1 = lines
            .iter()
            .position(|&l| l == "set-mute @DEFAULT_AUDIO_SINK@ 1")
            .expect("mute must be applied");
        assert!(vol80 < mute1, "expected 0.80 before mute; log:\n{calls}");
    }
}
