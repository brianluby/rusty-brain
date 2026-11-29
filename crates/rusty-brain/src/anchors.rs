//! `rusty-brain anchors verify`: the client verification pass (openspec
//! `anchor-drift`).
//!
//! The pass asks the daemon for the namespace's hashed file anchors, compares
//! each with the working tree, and reports what it found. It runs here, in
//! the project, because the daemon never reads project files. It is safe to
//! run from a hook in the background: it limits its own run time and never
//! overlaps another pass for the same namespace.

use anyhow::Context as _;
use rb_config::anchor_verify;
use rb_types::{AnchorObservation, AnchorStatus, HashedAnchor};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Default self-limit of one pass.
pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(10);
/// Most anchors requested from the daemon for one pass.
const ANCHOR_LIMIT: usize = 5_000;
/// Observations sent per report request.
const REPORT_BATCH: usize = 500;
/// A lock older than this belongs to a pass that died without cleaning up
/// (a live pass limits itself to seconds), so it is taken over.
const STALE_LOCK: Duration = Duration::from_secs(120);

/// What one pass did.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct VerifyReport {
    /// Hashed anchors the daemon listed.
    pub anchors: usize,
    /// Anchors compared with the working tree before the time limit.
    pub verified: usize,
    pub unchanged: usize,
    pub changed: usize,
    pub missing: usize,
    /// Anchors whose file could not be read; nothing is reported for them.
    pub unreadable: usize,
    /// Stored anchors the daemon updated.
    pub recorded: u64,
    /// True when the time limit stopped the pass before every anchor was
    /// compared. What was compared is still reported.
    pub partial: bool,
    /// True when another pass for this namespace was running, so this one
    /// did nothing.
    pub already_running: bool,
}

/// Holds the per-namespace pass lock; released on drop.
#[derive(Debug)]
pub struct PassLock(PathBuf);

impl PassLock {
    /// Take the lock for `namespace` in `dir`, or `None` when a live pass
    /// holds it. Created with `create_new`, so two starters cannot both win.
    pub fn acquire(dir: &Path, namespace: &str) -> std::io::Result<Option<PassLock>> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!(
            "anchors-verify-{}.lock",
            &rb_types::content_hash(namespace.as_bytes())[..16]
        ));
        for _ in 0..2 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(Some(PassLock(path))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let age = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|modified| SystemTime::now().duration_since(modified).ok());
                    match age {
                        // Abandoned by a pass that died: clear it and retry once.
                        Some(age) if age > STALE_LOCK => {
                            let _ = std::fs::remove_file(&path);
                        }
                        _ => return Ok(None),
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }
}

impl Drop for PassLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Compare `anchors` with the working tree under `root`, in the given order,
/// until `expired` says the time is up. Returns the observations and the
/// report counts; `partial` is set when anchors were left uncompared.
pub fn verify_until(
    anchors: &[HashedAnchor],
    root: &Path,
    mut expired: impl FnMut() -> bool,
) -> (Vec<AnchorObservation>, VerifyReport) {
    let mut report = VerifyReport {
        anchors: anchors.len(),
        ..Default::default()
    };
    let mut observations = Vec::new();
    for hashed in anchors {
        if expired() {
            report.partial = true;
            break;
        }
        report.verified += 1;
        match anchor_verify::verify_anchor(root, &hashed.memory_id, &hashed.anchor) {
            Some(observation) => {
                match observation.status {
                    AnchorStatus::Unchanged => report.unchanged += 1,
                    AnchorStatus::Changed => report.changed += 1,
                    AnchorStatus::Missing => report.missing += 1,
                }
                observations.push(observation);
            }
            None => report.unreadable += 1,
        }
    }
    (observations, report)
}

/// Run one pass for the client's namespace against the project at `cwd`.
pub async fn verify_namespace(
    client: &mut rb_proto::Client,
    cwd: &Path,
    lock_dir: &Path,
    namespace: &str,
    time_limit: Duration,
) -> anyhow::Result<VerifyReport> {
    let Some(_lock) =
        PassLock::acquire(lock_dir, namespace).context("taking the verification lock")?
    else {
        return Ok(VerifyReport {
            already_running: true,
            ..Default::default()
        });
    };
    let started = Instant::now();
    let anchors = client
        .hashed_anchors(ANCHOR_LIMIT)
        .await
        .context("listing hashed anchors")?;

    let cwd = cwd.to_path_buf();
    let (observations, mut report, state) = tokio::task::spawn_blocking(move || {
        let git_timeout = Duration::from_secs(2).min(time_limit);
        let root = anchor_verify::project_root(&cwd, git_timeout);
        let state = anchor_verify::observed_repo_state(&root, git_timeout);
        let (observations, report) =
            verify_until(&anchors, &root, || started.elapsed() >= time_limit);
        (observations, report, state)
    })
    .await
    .context("verification task failed")?;

    // Whatever was compared is reported, even when the limit cut the pass short.
    for batch in observations.chunks(REPORT_BATCH) {
        report.recorded += client
            .report_anchor_observations(batch.to_vec(), state.clone())
            .await
            .context("reporting anchor observations")?;
    }
    Ok(report)
}

/// Human / JSON rendering of a pass.
pub fn render(report: &VerifyReport, json: bool) -> String {
    if json {
        return serde_json::to_string(report).unwrap_or_else(|_| "{}".to_string());
    }
    if report.already_running {
        return "Another verification pass is running for this namespace; nothing done".to_string();
    }
    let mut out = format!(
        "Verified {} of {} hashed anchors: {} unchanged, {} changed, {} missing",
        report.verified, report.anchors, report.unchanged, report.changed, report.missing
    );
    if report.unreadable > 0 {
        out.push_str(&format!(", {} unreadable", report.unreadable));
    }
    if report.partial {
        out.push_str(" (stopped at the time limit; run again to continue)");
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use rb_types::{MemoryAnchor, MemoryId};

    fn hashed(root: &Path, name: &str, body: &str) -> HashedAnchor {
        std::fs::write(root.join(name), body).unwrap();
        HashedAnchor {
            memory_id: MemoryId::new(),
            anchor: anchor_verify::hash_anchor(root, MemoryAnchor::parse_file_spec(name).unwrap()),
        }
    }

    #[test]
    fn a_pass_counts_each_outcome_and_reports_only_what_it_could_read() {
        let dir = tempfile::tempdir().unwrap();
        let same = hashed(dir.path(), "same.rs", "a\n");
        let edited = hashed(dir.path(), "edited.rs", "a\n");
        let gone = hashed(dir.path(), "gone.rs", "a\n");
        std::fs::write(dir.path().join("edited.rs"), "b\n").unwrap();
        std::fs::remove_file(dir.path().join("gone.rs")).unwrap();
        let mut escaping = same.clone();
        escaping.anchor.value = "../outside.rs".into();

        let (observations, report) =
            verify_until(&[same, edited, gone, escaping], dir.path(), || false);
        assert_eq!(
            (
                report.anchors,
                report.verified,
                report.unchanged,
                report.changed,
                report.missing,
                report.unreadable
            ),
            (4, 4, 1, 1, 1, 1)
        );
        assert!(!report.partial);
        assert_eq!(
            observations.len(),
            3,
            "an unreadable anchor is never reported"
        );
    }

    #[test]
    fn the_time_limit_stops_the_pass_and_keeps_what_was_verified() {
        let dir = tempfile::tempdir().unwrap();
        let anchors: Vec<_> = (0..5)
            .map(|i| hashed(dir.path(), &format!("f{i}.rs"), "a\n"))
            .collect();
        let mut calls = 0;
        let (observations, report) = verify_until(&anchors, dir.path(), || {
            calls += 1;
            calls > 2
        });
        assert!(report.partial, "anchors were left uncompared");
        assert_eq!(report.verified, 2);
        assert_eq!(
            observations.len(),
            2,
            "the two verified anchors are still reported"
        );
        // The first anchors in the list (most recently recalled) went first.
        assert_eq!(observations[0].path, "f0.rs");
        assert_eq!(observations[1].path, "f1.rs");
    }

    #[test]
    fn a_second_pass_cannot_take_the_lock_until_the_first_releases_it() {
        let dir = tempfile::tempdir().unwrap();
        let first = PassLock::acquire(dir.path(), "project:a").unwrap();
        assert!(first.is_some());
        assert!(PassLock::acquire(dir.path(), "project:a")
            .unwrap()
            .is_none());
        assert!(
            PassLock::acquire(dir.path(), "project:b")
                .unwrap()
                .is_some(),
            "another namespace is independent"
        );
        drop(first);
        assert!(PassLock::acquire(dir.path(), "project:a")
            .unwrap()
            .is_some());
    }
}
