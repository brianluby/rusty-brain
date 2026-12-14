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
use std::time::{Duration, Instant};

/// Default self-limit of one pass.
pub const DEFAULT_TIME_LIMIT: Duration = Duration::from_secs(10);
/// Anchors requested from the daemon per page of the work list.
const ANCHOR_PAGE: usize = 5_000;
/// Observations sent per report request.
const REPORT_BATCH: usize = 500;
/// Time held back from the comparison loop so that what was compared can
/// still be reported inside the limit.
const REPORT_RESERVE: Duration = Duration::from_secs(1);

/// What one pass did.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct VerifyReport {
    /// Hashed anchors the daemon listed (every page of the work list, unless
    /// the time limit stopped the listing, which sets `partial`).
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

/// Holds the per-namespace pass lock for as long as it lives.
///
/// The lock is an OS advisory lock on a stable per-namespace file, not the
/// existence of that file: the operating system releases it when the handle
/// closes, including when the holder crashes, so there is no stale lock to
/// detect and no window in which two starters can both take over. The file
/// itself is never deleted.
#[derive(Debug)]
pub struct PassLock(#[allow(dead_code)] std::fs::File);

impl PassLock {
    /// Path of the lock file for `namespace` in `dir`.
    pub fn path(dir: &Path, namespace: &str) -> PathBuf {
        dir.join(format!(
            "anchors-verify-{}.lock",
            &rb_types::content_hash(namespace.as_bytes())[..16]
        ))
    }

    /// Take the lock for `namespace` in `dir`, or `None` when a live pass
    /// holds it.
    pub fn acquire(dir: &Path, namespace: &str) -> std::io::Result<Option<PassLock>> {
        std::fs::create_dir_all(dir)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(Self::path(dir, namespace))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(PassLock(file))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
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
    collect_observations(
        anchors.len(),
        anchors
            .iter()
            .take_while(|_| !expired())
            .map(|a| anchor_verify::verify_anchor(root, &a.memory_id, &a.anchor)),
    )
}

fn collect_observations(
    count: usize,
    completed: impl Iterator<Item = Option<AnchorObservation>>,
) -> (Vec<AnchorObservation>, VerifyReport) {
    let mut report = VerifyReport {
        anchors: count,
        ..Default::default()
    };
    let mut observations = Vec::new();
    for observation in completed {
        report.verified += 1;
        match observation {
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
    report.partial = report.verified < count;
    (observations, report)
}

/// Run one pass for the client's namespace against the project at `cwd`.
///
/// `time_limit` bounds the whole pass, not just the comparisons: listing the
/// anchors and the git calls count against it, and the comparison loop stops
/// early enough to leave room to report. A pass that runs out of time
/// reports what it compared and says it was partial. The daemon lists the
/// longest-unverified anchors first, so the next pass starts with what this
/// one did not reach.
pub async fn verify_namespace(
    client: rb_proto::Client,
    cwd: &Path,
    socket: &Path,
    namespace: rb_types::Namespace,
    time_limit: Duration,
) -> anyhow::Result<VerifyReport> {
    verify_namespace_paged(client, cwd, socket, namespace, time_limit, ANCHOR_PAGE).await
}

/// [`verify_namespace`] with the work-list page size given.
pub async fn verify_namespace_paged(
    client: rb_proto::Client,
    cwd: &Path,
    socket: &Path,
    namespace: rb_types::Namespace,
    time_limit: Duration,
    page_size: usize,
) -> anyhow::Result<VerifyReport> {
    verify_with(
        client,
        cwd,
        socket,
        namespace,
        time_limit,
        page_size,
        anchor_verify::verify_anchor,
    )
    .await
}

async fn verify_with(
    mut client: rb_proto::Client,
    cwd: &Path,
    socket: &Path,
    namespace: rb_types::Namespace,
    time_limit: Duration,
    page_size: usize,
    mut compare: impl FnMut(&Path, &rb_types::MemoryId, &rb_types::MemoryAnchor) -> Option<AnchorObservation>
        + Send
        + 'static,
) -> anyhow::Result<VerifyReport> {
    let deadline = Instant::now() + time_limit;
    let lock_dir = socket.parent().unwrap_or(Path::new("."));
    let Some(lock) = PassLock::acquire(lock_dir, &namespace.as_db_string())
        .context("taking the verification lock")?
    else {
        return Ok(VerifyReport {
            already_running: true,
            ..Default::default()
        });
    };
    let mut reconnect = false;
    let list_until = deadline - time_limit / 2;
    let compare_until = deadline - REPORT_RESERVE.min(time_limit / 10);
    let out_of_time = || VerifyReport {
        partial: true,
        ..Default::default()
    };

    // Collect an ordered prefix before reporting (reports reorder the list).
    // Reserve half the pass for comparing and reporting even on large stores.
    let mut anchors = Vec::new();
    let mut partial = true;
    while Instant::now() < list_until {
        let page = client.hashed_anchors(page_size, anchors.len());
        match tokio::time::timeout_at(list_until.into(), page).await {
            Ok(listed) => {
                let listed = listed.context("listing hashed anchors")?;
                // The daemon may cap a page below the size asked for, so
                // only an empty page ends the list.
                if listed.is_empty() {
                    partial = false;
                    break;
                }
                anchors.extend(listed);
            }
            Err(_) => {
                if anchors.is_empty() {
                    return Ok(out_of_time());
                }
                // The stream may contain a half-read reply. Reconnect only after
                // starting comparisons, so a stalled handshake cannot starve them.
                reconnect = true;
                break;
            }
        }
    }
    let count = anchors.len();
    if count == 0 {
        return Ok(VerifyReport {
            partial,
            ..Default::default()
        });
    }
    let cwd = cwd.to_path_buf();
    // A blocking file read cannot be cancelled. Keep exclusivity even if the
    // caller times out, without making runtime shutdown wait on the read.
    let lock = std::sync::Arc::new(lock);
    let worker_lock = lock.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let (progress, completed) = std::sync::mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let _lock = worker_lock;
        let git_timeout =
            || Duration::from_secs(2).min(compare_until.saturating_duration_since(Instant::now()));
        let root = anchor_verify::project_root(&cwd, git_timeout());
        let before = anchor_verify::repo_snapshot(&root, git_timeout());
        // Publish each comparison before the next potentially blocking read.
        for anchor in anchors {
            if Instant::now() >= compare_until {
                break;
            }
            let observation = compare(&root, &anchor.memory_id, &anchor.anchor);
            if progress.send(observation).is_err() {
                return;
            }
        }
        // The observations describe the files as they were DURING the scan.
        // They may be labelled with a repository state only if that state
        // was the same before and after; a checkout that moved underneath
        // the scan leaves them with no state, so they are never trusted for
        // recall staleness.
        let after = (Instant::now() < compare_until)
            .then(|| anchor_verify::repo_snapshot(&root, git_timeout()))
            .flatten();
        let state = match (before, after) {
            (Some(before), Some(after)) if before == after => rb_types::ObservedRepoState {
                head_commit: after.head,
                worktree_clean: after.clean_worktree,
            },
            _ => rb_types::ObservedRepoState::default(),
        };
        // The state covers tracked files only: an untracked or ignored file
        // can change while HEAD and the worktree status stay the same, so
        // its observation is reported with no state and never trusted for
        // recall staleness.
        let tracked = (state.head_commit.is_some() && Instant::now() < compare_until)
            .then(|| anchor_verify::tracked_files(&root, git_timeout()))
            .flatten();
        let _ = tx.send((tracked, state));
    })?;
    let reporter = if reconnect {
        drop(client);
        let connect = rb_proto::Client::connect_with_identity(
            socket,
            namespace,
            Some(crate::client::client_identity("cli")),
        );
        match tokio::time::timeout_at(compare_until.into(), connect).await {
            Ok(Ok(fresh)) => Some(fresh),
            Ok(Err(error)) => {
                tracing::warn!(%error, "could not reconnect to report anchor observations");
                None
            }
            Err(_) => None,
        }
    } else {
        Some(client)
    };
    let (tracked, state) = match tokio::time::timeout_at(compare_until.into(), rx).await {
        Ok(result) => result.context("verification task failed")?,
        Err(_) => (None, rb_types::ObservedRepoState::default()),
    };
    let (observations, mut report) = collect_observations(count, completed.try_iter());
    report.partial |= partial;
    let Some(mut client) = reporter else {
        return Ok(report);
    };
    let (observations, unbound) = anchor_verify::split_state_bound(observations, tracked.as_ref());
    let (recorded, complete) = report_until(&observations, REPORT_BATCH, deadline, async |batch| {
        client
            .report_anchor_observations(batch, state.clone())
            .await
    })
    .await
    .context("reporting anchor observations")?;
    let (recorded_unbound, complete_unbound) =
        report_until(&unbound, REPORT_BATCH, deadline, async |batch| {
            client
                .report_anchor_observations(batch, rb_types::ObservedRepoState::default())
                .await
        })
        .await
        .context("reporting anchor observations")?;
    report.recorded = recorded + recorded_unbound;
    report.partial |= !(complete && complete_unbound);
    Ok(report)
}

/// Send `observations` in batches of `batch_size` through `send` until
/// `deadline`. Returns how many anchors the daemon recorded and whether every
/// batch was acknowledged in time. A batch that is not acknowledged by the
/// deadline ends the reporting; no later batch is sent.
async fn report_until(
    observations: &[AnchorObservation],
    batch_size: usize,
    deadline: Instant,
    mut send: impl AsyncFnMut(Vec<AnchorObservation>) -> rb_types::Result<u64>,
) -> rb_types::Result<(u64, bool)> {
    let mut recorded = 0;
    for batch in observations.chunks(batch_size) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok((recorded, false));
        }
        match tokio::time::timeout(left, send(batch.to_vec())).await {
            Ok(acknowledged) => recorded += acknowledged?,
            Err(_) => return Ok((recorded, false)),
        }
    }
    Ok((recorded, true))
}

/// Human / JSON rendering of a pass.
/// What the drifted anchors of an `anchor_changed` review item look like in
/// the working tree right now: the observations a `keep` (reaffirm) must
/// carry. Fails, naming the anchor, when a drifted file is missing or cannot
/// be read: such a memory cannot be reaffirmed, only archived, superseded or
/// re-anchored.
///
/// Also returns the repository state the files were read in, when it was
/// the same before and after reading them (the background pass's rule), so
/// the reaffirmed anchors count for recall staleness at once.
pub async fn fresh_observations(
    client: &mut rb_proto::Client,
    cwd: &Path,
    item: &rb_types::ReviewItem,
) -> anyhow::Result<(Vec<AnchorObservation>, Option<rb_types::ObservedRepoState>)> {
    let ids: Vec<rb_types::MemoryId> = item.members.iter().map(|m| m.id.clone()).collect();
    let anchors = client
        .hashed_anchors_for(ANCHOR_PAGE, ids)
        .await
        .context("listing the memory's hashed anchors")?;
    let git_timeout = Duration::from_secs(2);
    let root = anchor_verify::project_root(cwd, git_timeout);
    let before = anchor_verify::observed_repo_state(&root, git_timeout);
    let fresh = observe_drift(&root, &anchors, item)?;
    let after = anchor_verify::observed_repo_state(&root, git_timeout);
    // One state covers every observation of the keep, so it is sent only
    // when it was stable while the files were read and git tracks every one
    // of them: the state says nothing about an untracked or ignored file.
    let stable = before == after && after.head_commit.is_some();
    let all_tracked = stable
        && anchor_verify::tracked_files(&root, git_timeout)
            .is_some_and(|tracked| fresh.iter().all(|o| tracked.contains(&o.path)));
    Ok((fresh, all_tracked.then_some(after)))
}

/// Compare each drifted anchor of `item` with the working tree under `root`,
/// using the stored `anchors` (which carry the hashes) of its memory.
fn observe_drift(
    root: &Path,
    anchors: &[HashedAnchor],
    item: &rb_types::ReviewItem,
) -> anyhow::Result<Vec<AnchorObservation>> {
    let mut fresh = Vec::new();
    for drifted in &item.drift {
        let name = match (drifted.start_line, drifted.end_line) {
            (Some(start), Some(end)) => format!("{}:{start}-{end}", drifted.path),
            _ => drifted.path.clone(),
        };
        let stored = anchors.iter().find(|hashed| {
            hashed.memory_id == drifted.memory_id
                && hashed.anchor.value == drifted.path
                && hashed.anchor.start_line == drifted.start_line
                && hashed.anchor.end_line == drifted.end_line
        });
        let Some(stored) = stored else {
            anyhow::bail!("{name} is no longer a hashed anchor of this memory; re-run review");
        };
        match anchor_verify::verify_anchor(root, &stored.memory_id, &stored.anchor) {
            Some(observation) if observation.status == AnchorStatus::Missing => {
                anyhow::bail!("{name} is missing; archive, supersede or re-anchor the memory")
            }
            Some(observation) => fresh.push(observation),
            None => anyhow::bail!("{name} cannot be read from {}", root.display()),
        }
    }
    Ok(fresh)
}

/// The action to send for `action` on `item`. Keeping a memory whose
/// anchored file changed is a reaffirmation, so that one action is filled
/// with what the files look like now ([`fresh_observations`]); every other
/// action, and keep on any other reason, is returned as it is.
pub async fn reaffirm_action(
    client: &mut rb_proto::Client,
    cwd: &Path,
    item: &rb_types::ReviewItem,
    action: rb_types::ReviewAction,
) -> anyhow::Result<rb_types::ReviewAction> {
    match action {
        rb_types::ReviewAction::Keep { bump, .. }
            if item.reason == rb_types::ReviewReason::AnchorChanged =>
        {
            let (observations, state) = fresh_observations(client, cwd, item).await?;
            Ok(rb_types::ReviewAction::Keep {
                bump,
                observations,
                state,
            })
        }
        other => Ok(other),
    }
}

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

    fn drift_item(drifted: &[&HashedAnchor]) -> rb_types::ReviewItem {
        rb_types::ReviewItem {
            reason: rb_types::ReviewReason::AnchorChanged,
            drift: drifted
                .iter()
                .map(|h| {
                    AnchorObservation::of(
                        h.memory_id.clone(),
                        &h.anchor,
                        AnchorStatus::Changed,
                        Some(rb_types::content_hash(b"observed earlier")),
                        None,
                    )
                })
                .collect(),
            ..Default::default()
        }
    }

    /// PR #119 review: every way a reaffirm can fail before it is sent.
    #[test]
    fn drift_is_observed_fresh_or_the_reaffirm_stops_with_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let edited = hashed(root, "edited.rs", "before\n");
        let back = hashed(root, "back.rs", "same\n");
        let gone = hashed(root, "gone.rs", "soon gone\n");
        let huge = hashed(root, "huge.rs", "small for now\n");
        std::fs::write(root.join("edited.rs"), "after\n").unwrap();
        std::fs::remove_file(root.join("gone.rs")).unwrap();

        // Readable files give one fresh observation each, whatever was
        // observed earlier: changed stays changed, a restored file is
        // unchanged again.
        let anchors = vec![edited.clone(), back.clone(), gone.clone(), huge.clone()];
        let fresh = observe_drift(root, &anchors, &drift_item(&[&edited, &back])).unwrap();
        assert_eq!(fresh.len(), 2);
        assert_eq!(fresh[0].status, AnchorStatus::Changed);
        assert_eq!(
            fresh[0].current_hash,
            Some(rb_types::content_hash(b"after\n"))
        );
        assert_eq!(fresh[1].status, AnchorStatus::Unchanged);

        // A missing file cannot be reaffirmed, and the message says what to
        // do instead.
        let missing = observe_drift(root, &anchors, &drift_item(&[&edited, &gone])).unwrap_err();
        let message = missing.to_string();
        assert!(message.contains("gone.rs is missing"), "{message}");
        assert!(
            message.contains("archive")
                && message.contains("supersede")
                && message.contains("re-anchor")
        );

        // A file that cannot be read (here: over the hashing size limit) is
        // an unknown, never reported as drift or as fine.
        let file = std::fs::File::create(root.join("huge.rs")).unwrap();
        file.set_len(rb_types::ANCHOR_HASH_MAX_BYTES + 1).unwrap();
        let unreadable = observe_drift(root, &anchors, &drift_item(&[&huge])).unwrap_err();
        assert!(
            unreadable.to_string().contains("huge.rs cannot be read"),
            "{unreadable}"
        );

        // The memory's anchors changed since the queue was listed.
        let stale =
            observe_drift(root, std::slice::from_ref(&back), &drift_item(&[&edited])).unwrap_err();
        assert!(
            stale.to_string().contains("no longer a hashed anchor"),
            "{stale}"
        );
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
        // The first anchors in the list (longest unverified) went first.
        assert_eq!(observations[0].path, "f0.rs");
        assert_eq!(observations[1].path, "f1.rs");
    }

    #[tokio::test]
    async fn verification_deadline_keeps_a_prefix_and_bounds_slow_reports() {
        use rb_proto::{
            bounded_framed, read_frame, write_frame, Handshake, HandshakeAck, Request, Response,
        };
        #[derive(Clone, Copy, Debug)]
        enum Stall {
            Read,
            Listing,
            Report,
            Reconnect,
            Refused,
        }
        use Stall::*;
        for stall in [Read, Listing, Report, Reconnect, Refused] {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("rb.sock");
            let listener = tokio::net::UnixListener::bind(&socket).unwrap();
            let anchor = hashed(dir.path(), "one", "content");
            std::fs::write(dir.path().join("one"), "changed").unwrap();
            let second = hashed(dir.path(), "two", "content");
            let server = tokio::spawn(async move {
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut framed = bounded_framed(stream);
                    let hello: Handshake = read_frame(&mut framed).await.unwrap();
                    assert_eq!(hello.namespace, rb_types::Namespace::Global);
                    write_frame(
                        &mut framed,
                        &HandshakeAck {
                            contract_version: rb_proto::CONTRACT_VERSION,
                            ok: true,
                            message: None,
                            capabilities: vec![rb_proto::CAP_ANCHORS.into()],
                        },
                    )
                    .await
                    .unwrap();
                    while let Ok(request) = read_frame::<_, Request>(&mut framed).await {
                        let reply = match request {
                            Request::HashedAnchors { offset: 0, .. } => Response::HashedAnchors {
                                anchors: vec![anchor.clone()],
                            },
                            Request::HashedAnchors { offset: 1, .. } if matches!(stall, Read) => {
                                Response::HashedAnchors {
                                    anchors: vec![second.clone()],
                                }
                            }
                            Request::HashedAnchors { .. } if matches!(stall, Listing) => continue,
                            Request::HashedAnchors { .. }
                                if matches!(stall, Reconnect | Refused) =>
                            {
                                if matches!(stall, Refused) {
                                    drop(listener);
                                }
                                return std::future::pending::<()>().await;
                            }
                            Request::HashedAnchors { .. } => {
                                Response::HashedAnchors { anchors: vec![] }
                            }
                            Request::ReportAnchorObservations { observations, .. } => {
                                assert_eq!(observations[0].memory_id, anchor.memory_id);
                                if matches!(stall, Report) {
                                    continue;
                                }
                                Response::AnchorObservationsRecorded { recorded: 1 }
                            }
                            _ => unreachable!(),
                        };
                        write_frame(&mut framed, &reply).await.unwrap();
                    }
                }
            });
            let client = rb_proto::Client::connect(&socket, rb_types::Namespace::Global)
                .await
                .unwrap();
            let (release, blocked) = std::sync::mpsc::channel::<()>();
            let pass = verify_with(
                client,
                dir.path(),
                &socket,
                rb_types::Namespace::Global,
                Duration::from_millis(600),
                1,
                move |root, id, anchor| {
                    if anchor.value == "two" {
                        let _ = blocked.recv();
                    }
                    anchor_verify::verify_anchor(root, id, anchor)
                },
            );
            let report = tokio::time::timeout(Duration::from_secs(1), pass)
                .await
                .expect("no reporting grace beyond the pass deadline")
                .unwrap();
            assert!(report.partial);
            if matches!(stall, Read) {
                assert!(PassLock::acquire(dir.path(), "global").unwrap().is_none());
            }
            drop(release);
            assert_eq!(
                report.recorded,
                u64::from(matches!(stall, Listing | Read)),
                "{stall:?}"
            );
            assert_eq!((report.verified, report.changed), (1, 1), "{stall:?}");
            server.abort();
        }
    }

    #[tokio::test]
    async fn slow_report_acknowledgements_share_one_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let anchors: Vec<_> = (0..10)
            .map(|i| hashed(dir.path(), &format!("f{i}.rs"), "a\n"))
            .collect();
        let (observations, _) = verify_until(&anchors, dir.path(), || false);

        // Each batch is acknowledged in 40 ms, well inside a per-request
        // allowance, but ten of them do not fit in 150 ms overall.
        let started = Instant::now();
        let mut sent = 0;
        let (recorded, complete) = report_until(
            &observations,
            1,
            started + Duration::from_millis(150),
            async |batch| {
                sent += 1;
                tokio::time::sleep(Duration::from_millis(40)).await;
                Ok(batch.len() as u64)
            },
        )
        .await
        .unwrap();
        assert!(!complete, "the pass is reported as partial");
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "reporting ran {:?} past one shared deadline",
            started.elapsed()
        );
        assert!((1..10).contains(&recorded), "recorded {recorded}");
        assert!(sent < 10, "no batch is sent after the deadline");

        // With time to spare every batch is delivered.
        let (recorded, complete) = report_until(
            &observations,
            4,
            Instant::now() + Duration::from_secs(5),
            async |batch| Ok(batch.len() as u64),
        )
        .await
        .unwrap();
        assert_eq!((recorded, complete), (10, true));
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
