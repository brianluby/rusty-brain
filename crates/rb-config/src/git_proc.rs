//! Bounded git subprocess helpers.
//!
//! Shared by the agent adapters, the hooks, and the daemon: every path that
//! shells out to git goes through the same kill-bounded, fail-open helpers so
//! a hung git can never wedge a hook, a connection handshake, or the runtime
//! (Vikunja #63 moved them here so the daemon can read repo state without a
//! cycle through rb-agents).
//!
//! Detection paths shell out to `git`; a hung or runaway git must never block,
//! hang, or otherwise wedge the agent hook. [`run_git_bounded`] spawns `git`
//! with no stdin and a discarded stderr, polls for completion against a
//! wall-clock deadline, and on timeout (or any spawn/wait error) kills+reaps the
//! child and fails open (returns `None`). NEVER panics.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long to sleep between non-blocking `try_wait` polls.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Run `git -C <dir> <args...>` under a wall-clock `timeout`, fail-open.
///
/// Returns `Some(stdout_bytes)` only on a clean, successful exit within the
/// deadline. On timeout, spawn failure, wait failure, or a non-success exit
/// status, the child is killed + reaped (best-effort) and `None` is returned.
/// `stdin` is `/dev/null` and `stderr` is discarded so git can never block on
/// input or pollute the hook channel. NEVER panics.
#[must_use]
pub fn run_git_bounded(dir: &Path, args: &[&str], timeout: Duration) -> Option<Vec<u8>> {
    run_git_bounded_with_output_limit(dir, args, timeout, None)
}

/// Share the subprocess lifecycle, optionally rejecting stdout beyond a byte cap.
pub(crate) fn run_git_bounded_with_output_limit(
    dir: &Path,
    args: &[&str],
    timeout: Duration,
    max_stdout_bytes: Option<u64>,
) -> Option<Vec<u8>> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    let (status, out) = bounded_output(&mut command, timeout, max_stdout_bytes)?;
    (status == 0).then_some(out)
}

#[cfg(target_os = "macos")]
fn developer_git_available(status: i32, output: &[u8]) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Some(root) = std::str::from_utf8(output)
        .ok()
        .and_then(|s| s.strip_suffix('\n'))
    else {
        return false;
    };
    status == 0
        && Path::new(root).is_absolute()
        && !root.contains(['\r', '\n'])
        && Path::new(root)
            .join("usr/bin/git")
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Only fixed, local plumbing commands. No inherited executable search paths,
/// user config, repository overrides, optional index updates or transports.
pub(crate) fn inspection_git(dir: &Path, args: &[&str], limit: u64) -> Option<(i32, Vec<u8>)> {
    const GIT: &str = "/usr/bin/git";
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(GIT).ok()?;
        if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            return None;
        }
    }
    #[cfg(target_os = "macos")]
    {
        // Apple's launcher can prompt for installation. Check the active CLT or Xcode first.
        let mut selector = Command::new("/usr/bin/xcode-select");
        selector.env_clear().current_dir("/").arg("--print-path");
        let (status, path) = bounded_output(&mut selector, Duration::from_secs(1), Some(4096))?;
        if !developer_git_available(status, &path) {
            return None;
        }
    }
    let mut command = Command::new(GIT);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .arg("-C")
        .arg(dir)
        .args([
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "credential.helper=",
        ])
        .args(args);
    bounded_output(&mut command, Duration::from_secs(1), Some(limit))
}

fn bounded_output(
    command: &mut Command,
    timeout: Duration,
    max_stdout_bytes: Option<u64>,
) -> Option<(i32, Vec<u8>)> {
    let mut child = match command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return None,
    };

    // Drain stdout CONCURRENTLY with the wait loop. If we waited for exit before
    // reading, a large `git` stdout (more than the OS pipe buffer) would block
    // git's write while we block on exit — a deadlock that only resolves when the
    // timeout kills the child, so large outputs would never succeed. Moving the
    // pipe into a reader thread lets git keep writing while we poll for exit.
    let reader = child.stdout.take().map(|mut out| {
        std::thread::spawn(move || {
            use std::io::Read as _;
            let mut buf = Vec::new();
            if let Some(limit) = max_stdout_bytes {
                // Read one overflow byte, never an unbounded blob or a usable prefix.
                out.take(limit + 1).read_to_end(&mut buf).ok()?;
                if buf.len() as u64 > limit {
                    return None;
                }
            } else {
                // Preserve existing callers' partial-output behavior on read errors.
                let _ = out.read_to_end(&mut buf);
            }
            Some(buf)
        })
    });

    // Read errors/overflow in the bounded path and reader panics reject output.
    let join_reader =
        |reader: Option<std::thread::JoinHandle<Option<Vec<u8>>>>| -> Option<Vec<u8>> {
            match reader {
                Some(handle) => handle.join().ok().flatten(),
                None => Some(Vec::new()),
            }
        };

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let bytes = join_reader(reader)?;
                return Some((status.code()?, bytes));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // Closing the child's stdout (on kill/reap) lets the reader
                    // hit EOF; join it so the thread never leaks.
                    let _ = join_reader(reader);
                    return None;
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = join_reader(reader);
                return None;
            }
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
#[allow(clippy::unwrap_used)]
fn inspection_requires_selected_developer_tools_with_git() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!developer_git_available(1, b""));
    assert!(!developer_git_available(0, b"relative\n"));
    for name in ["CommandLineTools", "Xcode.app/Contents/Developer"] {
        let root = dir.path().join(name);
        let output = format!("{}\n", root.display());
        std::fs::create_dir_all(root.join("usr/bin")).unwrap();
        assert!(!developer_git_available(0, output.as_bytes()));
        std::os::unix::fs::symlink("/usr/bin/true", root.join("usr/bin/git")).unwrap();
        assert!(developer_git_available(0, output.as_bytes()));
        assert!(!developer_git_available(1, output.as_bytes()));
    }
}

#[cfg(all(test, unix))]
#[test]
fn inspection_timeout_and_overflow_are_not_empty_success() {
    let mut hung = Command::new("/bin/sleep");
    hung.arg("5");
    assert!(bounded_output(&mut hung, Duration::from_millis(20), Some(1)).is_none());
    let mut excess = Command::new("/bin/echo");
    excess.arg("too long");
    assert!(bounded_output(&mut excess, Duration::from_secs(1), Some(1)).is_none());
}

/// Run `git -C <dir> <args...>` under a wall-clock `timeout` and report its
/// EXIT STATUS only (Vikunja #63). For git's `--quiet` probes (`diff-index
/// --quiet HEAD`) the exit code IS the answer: 0 = clean, non-zero = dirty.
/// Returns `Some(success)` when git ran to completion within the deadline
/// (the status' success flag), or `None` on timeout / spawn / wait failure —
/// the caller fails open on `None`. Same stdio posture as
/// [`run_git_bounded`]. NEVER panics.
#[must_use]
pub fn run_git_status_bounded(dir: &Path, args: &[&str], timeout: Duration) -> Option<bool> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status.success()),
            Ok(None) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}
