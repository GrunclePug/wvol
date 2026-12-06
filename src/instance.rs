use std::env;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process};

/// Outcome of attempting to acquire the single-instance lock.
#[derive(Debug)]
pub enum AcquireOutcome {
    /// No other copy was running; keep this guard alive until exit.
    Acquired(InstanceLock),
    /// Another copy held the lock and was sent `SIGTERM`.
    StoppedExisting,
}

/// Lock held by the running instance; released automatically when dropped.
#[derive(Debug)]
pub struct InstanceLock {
    file: File,
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // Clear the PID before unlocking so a concurrent launcher in the window
        // between flock acquisition and writing its PID cannot read a stale PID,
        // and unlock explicitly so the flock drops even across a sibling fork/exec.
        let _ = self.file.set_len(0);
        let _ = self.file.unlock();
    }
}

/// Acquires the single-instance lock for `name` in `$XDG_RUNTIME_DIR`.
///
/// If another copy holds the lock, sends it `SIGTERM` and returns
/// [`AcquireOutcome::StoppedExisting`].
pub fn acquire(name: &str) -> Result<AcquireOutcome> {
    let Some(dir) = env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) else {
        bail!("XDG_RUNTIME_DIR is not set");
    };
    let path = Path::new(&dir).join(format!("{name}.lock"));
    acquire_at(&path)
}

fn acquire_at(path: &Path) -> Result<AcquireOutcome> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;

    // Retry briefly when the lock is contended with an empty PID file: either
    // the holder just acquired the lock and has not flushed its PID yet, or it
    // just cleared the PID in Drop and is about to release the lock.
    for attempt in 0..20 {
        match file.try_lock() {
            Ok(()) => {
                file.set_len(0)
                    .with_context(|| format!("truncate {}", path.display()))?;
                file.seek(SeekFrom::Start(0))
                    .with_context(|| format!("seek {}", path.display()))?;
                writeln!(file, "{}", std::process::id())
                    .with_context(|| format!("write pid to {}", path.display()))?;
                file.flush()
                    .with_context(|| format!("flush {}", path.display()))?;
                return Ok(AcquireOutcome::Acquired(InstanceLock { file }));
            }
            Err(TryLockError::WouldBlock) => {
                if let Some(pid) = read_pid(&mut file, path)? {
                    if pid == std::process::id() {
                        bail!("{} is locked by the current process", path.display());
                    }
                    let raw_pid = i32::try_from(pid)
                        .ok()
                        .filter(|&p| p > 1)
                        .and_then(Pid::from_raw)
                        .with_context(|| format!("{} holds invalid pid {pid}", path.display()))?;
                    return match kill_process(raw_pid, Signal::TERM) {
                        Ok(()) | Err(Errno::SRCH) => Ok(AcquireOutcome::StoppedExisting),
                        Err(err) => bail!("stop the running copy (pid {pid}): {err}"),
                    };
                }
                if attempt < 19 {
                    thread::sleep(Duration::from_millis(5));
                }
            }
            Err(TryLockError::Error(err)) => {
                bail!("lock {}: {err}", path.display());
            }
        }
    }

    bail!("{} is locked but holds no pid", path.display())
}

fn read_pid(file: &mut File, path: &Path) -> Result<Option<u32>> {
    file.seek(SeekFrom::Start(0))
        .with_context(|| format!("seek {}", path.display()))?;
    let mut buf = String::new();
    file.read_to_string(&mut buf)
        .with_context(|| format!("read {}", path.display()))?;
    Ok(buf.trim().parse::<u32>().ok().filter(|&pid| pid > 0))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;
    use std::time::Instant;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn acquire_writes_pid_and_releases_on_drop() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("x.lock");

        let lock = match acquire_at(&path).unwrap() {
            AcquireOutcome::Acquired(lock) => lock,
            AcquireOutcome::StoppedExisting => panic!("expected fresh lock"),
        };
        let contents = fs::read_to_string(&path).unwrap();
        assert_eq!(contents.trim(), std::process::id().to_string());

        drop(lock);

        // Lock can be re-acquired cleanly after drop.
        assert!(matches!(
            acquire_at(&path).unwrap(),
            AcquireOutcome::Acquired(_)
        ));
    }

    #[test]
    fn acquire_succeeds_if_holder_clears_pid_and_unlocks_mid_retry() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("release-race.lock");

        // Simulate a holder that has already cleared its PID in Drop and unlocks
        // shortly after a second launcher observes contention.
        let holder = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        holder.try_lock().unwrap();

        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(15));
            let _ = holder.unlock();
        });

        let outcome = acquire_at(&path).unwrap();
        releaser.join().unwrap();
        assert!(matches!(outcome, AcquireOutcome::Acquired(_)));
    }

    #[test]
    fn acquire_stops_running_copy() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("x.lock");

        // Hold an exclusive flock with `flock -o` while sleeping.
        let mut child = match Command::new("flock")
            .arg("-o")
            .arg(&path)
            .args(["sleep", "5"])
            .spawn()
        {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => panic!("spawn flock: {err}"),
        };

        let deadline = Instant::now() + Duration::from_secs(5);
        while Command::new("flock")
            .arg("-n")
            .arg(&path)
            .arg("true")
            .status()
            .is_ok_and(|s| s.success())
        {
            assert!(Instant::now() < deadline, "flock never took the lock");
            thread::sleep(Duration::from_millis(10));
        }

        fs::write(&path, format!("{}\n", child.id())).unwrap();

        let outcome = acquire_at(&path).unwrap();
        assert!(matches!(outcome, AcquireOutcome::StoppedExisting));

        let status = child.wait().unwrap();
        assert!(
            !status.success(),
            "running copy should have been terminated by SIGTERM"
        );
    }
}
