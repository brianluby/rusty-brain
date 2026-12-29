//! Strictly fail-open best-effort client over `rb_proto::Client`. Every method
//! wraps the underlying call in a timeout and maps ANY error (connect failure,
//! contract-version mismatch, timeout, wire error) to `None`. The hook surface
//! continues on handled failure; this client does not bound whole-process latency.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

// Auto-start env allowlist + override var names are owned by rb-config so the
// hooks spawner and the CLI spawner can never disagree. The forwarded set is
// secrets + identity + XDG/HOME plus the frozen legacy knobs (C1): config-file
// knobs need no forwarding — the spawned daemon re-reads config.toml itself.
use rb_config::{spawn_forward_env, DB_ENV, SOCKET_ENV};
use rb_proto::{Client, ClientIdentity};
use rb_types::{MemoryId, MemoryType, Namespace, ProjectContext, SearchResult};

/// Auto-start parameters. Provided ONLY for `SessionStart`; any other event
/// passes `None` so non-session hooks never spawn a daemon.
#[derive(Debug, Clone)]
pub struct AutoStart {
    pub self_exe: PathBuf,
    pub db: PathBuf,
}

/// Most hashed anchors requested for an injection-time check. Matches the
/// daemon's own listing cap.
const HASHED_ANCHOR_FETCH_LIMIT: usize = 5_000;

/// Outcome of an idempotent capture ([`DaemonClient::remember_anchored_keyed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyedCapture {
    /// Stored now, or replayed from an identical earlier attempt; either way
    /// this is the id of the one stored memory.
    Stored(MemoryId),
    /// An earlier attempt with the same request id but different content was
    /// already stored. Nothing was written now. Carries the id of the memory
    /// that earlier attempt stored, when the daemon reported it.
    AlreadyCaptured(Option<MemoryId>),
    /// Not stored (no daemon, timeout, or a daemon error). Safe to retry.
    Failed,
}

/// A connected, fail-open daemon client. Holds the live `rb_proto::Client` and a
/// per-call timeout. All methods return `Option`, never `Result`.
pub struct DaemonClient {
    client: Client,
    timeout: Duration,
}

impl DaemonClient {
    /// Connect with the rb-proto handshake inside `timeout`. ANY failure (IO,
    /// timeout, contract-version mismatch) yields `None`. When `auto_start` is
    /// `Some` (SessionStart only) and the first connect fails, spawn a detached
    /// daemon then retry the connect briefly; otherwise never spawn. `identity`
    /// is the hook's provenance declaration (source/agent/session), stamped by
    /// the daemon onto every memory this connection writes.
    pub async fn connect(
        socket: &Path,
        namespace: Namespace,
        timeout: Duration,
        auto_start: Option<AutoStart>,
        identity: Option<ClientIdentity>,
    ) -> Option<DaemonClient> {
        if let Some(client) = try_connect(socket, &namespace, timeout, identity.clone()).await {
            return Some(DaemonClient { client, timeout });
        }
        let auto = auto_start?;
        // SessionStart-only path: spawn a detached daemon, then retry connect a
        // bounded number of times. Spawn failure => degrade to None.
        if spawn_daemon(&auto.self_exe, socket, &auto.db).is_err() {
            return None;
        }
        for _ in 0..50 {
            if let Some(client) = try_connect(socket, &namespace, timeout, identity.clone()).await {
                return Some(DaemonClient { client, timeout });
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        None
    }

    /// Best-effort `remember`. Returns the new id, or `None` on any error/timeout.
    /// `confidence` is the EXPLICIT trust prior in `0.0..=1.0`, or `None` for no
    /// prior (the daemon applies the 1.0 baseline). Hook captures pass
    /// `Some(0.7)`.
    pub async fn remember(
        &mut self,
        content: String,
        context: Option<String>,
        memory_type: MemoryType,
        importance: u8,
        tags: Vec<String>,
        confidence: Option<f32>,
    ) -> Option<MemoryId> {
        self.remember_anchored(
            content,
            context,
            memory_type,
            importance,
            tags,
            confidence,
            Vec::new(),
            None,
            None,
        )
        .await
    }

    /// Best-effort `remember` that ATOMICALLY supersedes `supersedes` with the
    /// new memory (W3.1 update-as-supersede): the SessionEnd flow uses it to
    /// keep ONE live summary per session as the session is re-summarized.
    /// Returns the NEW memory's id, or `None` on any error/timeout.
    #[allow(clippy::too_many_arguments)]
    pub async fn remember_superseding(
        &mut self,
        content: String,
        context: Option<String>,
        memory_type: MemoryType,
        importance: u8,
        tags: Vec<String>,
        confidence: Option<f32>,
        supersedes: MemoryId,
    ) -> Option<MemoryId> {
        self.remember_anchored(
            content,
            context,
            memory_type,
            importance,
            tags,
            confidence,
            Vec::new(),
            Some(supersedes),
            None,
        )
        .await
    }

    /// Best-effort `remember` carrying typed code anchors (PRD 2026-07-02)
    /// and an optional atomic supersede. STRICTLY FAIL-OPEN like the rest of
    /// the hook surface: when the daemon did not advertise anchor support,
    /// the anchors are DROPPED (logged at debug) and the memory is stored
    /// un-anchored — a summary must never be lost over an old daemon.
    #[allow(clippy::too_many_arguments)]
    pub async fn remember_anchored(
        &mut self,
        content: String,
        context: Option<String>,
        memory_type: MemoryType,
        importance: u8,
        tags: Vec<String>,
        confidence: Option<f32>,
        anchors: Vec<rb_types::MemoryAnchor>,
        supersedes: Option<MemoryId>,
        evidence: Option<rb_types::CaptureEvidence>,
    ) -> Option<MemoryId> {
        self.remember_anchored_result(
            content,
            context,
            memory_type,
            importance,
            tags,
            confidence,
            anchors,
            supersedes,
            evidence,
        )
        .await
        .ok()
    }

    /// Resolve a lost summary acknowledgement without replaying missing evidence.
    /// No verified receipt (including an old daemon) leaves the reservation pending.
    pub async fn fold_receipt(&mut self, request_id: String) -> Option<MemoryId> {
        let lookup = self
            .client
            .request(rb_proto::Request::FoldReceipt { request_id });
        match tokio::time::timeout(self.timeout, lookup).await {
            Ok(Ok(rb_proto::Response::FoldReceipt { id })) => id,
            _ => None,
        }
    }

    /// [`Self::remember_anchored`] made idempotent with a request id
    /// (openspec `idempotent-writes`): every attempt to store the same
    /// capture sends the same id, so a retry after a lost response cannot
    /// store a second copy. Still fail-open. A daemon that does not advertise
    /// request-id support is sent a plain write, exactly as before.
    #[allow(clippy::too_many_arguments)]
    pub async fn remember_anchored_keyed(
        &mut self,
        request_id: String,
        content: String,
        context: Option<String>,
        memory_type: MemoryType,
        importance: u8,
        tags: Vec<String>,
        confidence: Option<f32>,
        anchors: Vec<rb_types::MemoryAnchor>,
        supersedes: Option<MemoryId>,
        evidence: Option<rb_types::CaptureEvidence>,
    ) -> KeyedCapture {
        // A malformed id (never expected from a derived one) degrades to a
        // plain write instead of losing the capture.
        if let Err(e) = self.client.set_next_request_id(request_id) {
            tracing::debug!(error = %e, "request id rejected locally; storing without one");
        }
        match self
            .remember_anchored_result(
                content,
                context,
                memory_type,
                importance,
                tags,
                confidence,
                anchors,
                supersedes,
                evidence,
            )
            .await
        {
            Ok(id) => KeyedCapture::Stored(id),
            // The id is taken by an earlier attempt whose content differed
            // (the fold changed between retries). The first capture stands.
            Err(Some(rb_types::Error::RequestIdReused { memory_id, .. })) => {
                KeyedCapture::AlreadyCaptured(memory_id)
            }
            Err(_) => KeyedCapture::Failed,
        }
    }

    /// Shared body: `Err(Some(e))` is a daemon/transport error, `Err(None)` a
    /// timeout.
    #[allow(clippy::too_many_arguments)]
    async fn remember_anchored_result(
        &mut self,
        content: String,
        context: Option<String>,
        memory_type: MemoryType,
        importance: u8,
        tags: Vec<String>,
        confidence: Option<f32>,
        anchors: Vec<rb_types::MemoryAnchor>,
        supersedes: Option<MemoryId>,
        evidence: Option<rb_types::CaptureEvidence>,
    ) -> Result<MemoryId, Option<rb_types::Error>> {
        let anchors = if anchors.is_empty() || self.client.supports_anchors() {
            anchors
        } else {
            tracing::debug!(
                dropped = anchors.len(),
                "daemon lacks anchor support; storing without anchors"
            );
            Vec::new()
        };
        let fut = self.client.remember_anchored(
            content,
            context,
            memory_type,
            importance,
            Vec::new(),
            tags,
            Vec::new(),
            confidence,
            anchors,
            supersedes,
            evidence,
        );
        match tokio::time::timeout(self.timeout, fut).await {
            Ok(Ok(id)) => Ok(id),
            Ok(Err(e)) => Err(Some(e)),
            Err(_) => Err(None),
        }
    }

    /// Link `from` to each of `targets` with `derived_from` (openspec
    /// `session-read-set`): the summary `from` was produced by a session
    /// that read those memories. Best-effort and bounded by `budget` as a
    /// whole. Returns the count created or already present and the unresolved
    /// targets in their original order. Archived, missing and self targets
    /// are settled. A timeout or transport failure leaves the current target
    /// and the unsent tail unresolved: the connection may carry a late reply.
    pub async fn link_derived_from(
        &mut self,
        from: &MemoryId,
        targets: Vec<MemoryId>,
        budget: Duration,
    ) -> (usize, Vec<MemoryId>) {
        let deadline = tokio::time::Instant::now() + budget;
        let mut linked = 0;
        let mut unresolved = Vec::new();
        let mut targets = targets.into_iter().filter(|target| target != from);
        for target in targets.by_ref() {
            let wait = deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .min(self.timeout);
            if wait.is_zero() {
                unresolved.push(target);
                break;
            }
            let fut = self.client.link(
                from.clone(),
                target.clone(),
                rb_types::LinkType::DerivedFrom,
                Some("session read set".to_string()),
            );
            match tokio::time::timeout(wait, fut).await {
                Ok(Ok(())) => linked += 1,
                // An identical retry can hit either the engine or store duplicate guard.
                Ok(Err(rb_types::Error::InvalidArgument(message)))
                    if message
                        == rb_types::LinkType::DerivedFrom.duplicate_message(from, &target) =>
                {
                    linked += 1
                }
                Ok(Err(rb_types::Error::InvalidArgument(message)))
                    if message
                        == format!("cannot record derived_from to {target}: it is archived") => {}
                // The wire preserves not_found as the original message in Storage.
                Ok(Err(rb_types::Error::Storage(message)))
                    if message == rb_types::Error::NotFound(target.clone()).to_string() => {}
                Ok(Err(
                    rb_types::Error::Io(_)
                    | rb_types::Error::IoKind { .. }
                    | rb_types::Error::Serialization(_),
                ))
                | Err(_) => {
                    unresolved.push(target);
                    break;
                }
                Ok(Err(_)) => unresolved.push(target),
            }
        }
        unresolved.extend(targets);
        (linked, unresolved)
    }

    /// Hashed file anchors of `memory_ids` (openspec `anchor-drift`), for the
    /// injection-time check, waiting at most `wait` (and never longer than
    /// the client's own timeout). `None` means "no answer": a failure, a
    /// timeout, or a list that may be incomplete. After a timeout the
    /// connection may still carry the late reply, so the caller must not
    /// send another request that expects one.
    pub async fn hashed_anchors_for(
        &mut self,
        memory_ids: Vec<MemoryId>,
        wait: Duration,
    ) -> Option<Vec<rb_types::HashedAnchor>> {
        if memory_ids.is_empty() {
            return Some(Vec::new());
        }
        // Ask for every anchor of these memories. A reply that fills the
        // limit may have been cut off, and a partial anchor set must never be
        // mistaken for a complete one (an unseen anchor could have drifted),
        // so it is treated as "no answer".
        let fut = self
            .client
            .hashed_anchors_for(HASHED_ANCHOR_FETCH_LIMIT, memory_ids);
        match tokio::time::timeout(self.timeout.min(wait), fut).await {
            Ok(Ok(anchors)) if anchors.len() < HASHED_ANCHOR_FETCH_LIMIT => Some(anchors),
            Ok(Ok(_)) => {
                tracing::debug!("hashed anchor list may be truncated; skipping the check");
                None
            }
            Ok(Err(_)) | Err(_) => None,
        }
    }

    /// Send anchor observations WITHOUT waiting for the daemon's reply, so
    /// the caller is not delayed. Best-effort: any failure is ignored. This
    /// must be the LAST use of the client; the connection cannot carry
    /// another request afterwards.
    pub async fn report_anchor_observations_no_reply(
        &mut self,
        observations: Vec<rb_types::AnchorObservation>,
        state: rb_types::ObservedRepoState,
    ) {
        if observations.is_empty() {
            return;
        }
        let fut = self
            .client
            .report_anchor_observations_no_reply(observations, state);
        let _ = tokio::time::timeout(self.timeout, fut).await;
    }

    /// `Some(false)` is an answered refusal. Never reuse the stream on `None`.
    pub async fn archive(&mut self, id: MemoryId) -> Option<bool> {
        match tokio::time::timeout(self.timeout, self.client.delete(id)).await {
            Ok(Ok(())) => Some(true),
            Ok(Err(
                rb_types::Error::Io(_)
                | rb_types::Error::IoKind { .. }
                | rb_types::Error::Serialization(_),
            ))
            | Err(_) => None,
            Ok(Err(_)) => Some(false),
        }
    }

    /// Best-effort stable project context fetch, or `None` on failure.
    pub async fn context(&mut self) -> Option<ProjectContext> {
        match tokio::time::timeout(self.timeout, self.client.context()).await {
            Ok(Ok(context)) => Some(context),
            Ok(Err(_)) | Err(_) => None,
        }
    }

    /// Best-effort hybrid recall on `query` (W3.2(a): the user's prompt). Returns
    /// up to `limit` ranked results, or `None` on any error/timeout. Drops the
    /// W1.6d degraded flag like [`Self::context`] — the hook surface degrades
    /// silently on handled failure. Issues NO writer ops (W1.8: recall is
    /// read-only), so a UserPromptSubmit on every turn stays cheap.
    pub async fn recall(&mut self, query: String, limit: usize) -> Option<Vec<SearchResult>> {
        let fut = self.client.recall(query, None, Vec::new(), limit);
        match tokio::time::timeout(self.timeout, fut).await {
            Ok(Ok(results)) => Some(results),
            Ok(Err(_)) | Err(_) => None,
        }
    }

    /// [`DaemonClient::recall`] that also surfaces the ABSTAIN verdict
    /// (Vikunja #62): the calibrated gate refusing to serve a weak match is
    /// a distinct outcome from an empty hit list — the injection contract
    /// renders an explicit no-memory path instead of ambiguous silence. A
    /// degraded transport/error still returns `None` (fail-open, unchanged).
    pub async fn recall_with_abstain(
        &mut self,
        query: String,
        limit: usize,
    ) -> Option<(Vec<SearchResult>, Option<rb_types::AbstainReason>)> {
        let fut = self.client.recall_filtered_with_status(
            query,
            rb_types::RecallFilter::default(),
            limit,
        );
        match tokio::time::timeout(self.timeout, fut).await {
            Ok(Ok((results, _degraded, abstained, _snapshot))) => Some((results, abstained)),
            Ok(Err(_)) | Err(_) => None,
        }
    }
}

/// Connect + handshake within `timeout`; any error or timeout => `None`.
async fn try_connect(
    socket: &Path,
    namespace: &Namespace,
    timeout: Duration,
    identity: Option<ClientIdentity>,
) -> Option<Client> {
    match tokio::time::timeout(
        timeout,
        Client::connect_with_identity(socket, namespace.clone(), identity),
    )
    .await
    {
        Ok(Ok(client)) => Some(client),
        Ok(Err(_)) | Err(_) => None,
    }
}

/// Spawn `rusty-brain serve` as a detached child with a cleared environment
/// (only the resolved socket/db paths plus allowlisted vars are forwarded).
fn spawn_daemon(self_exe: &Path, socket: &Path, db: &Path) -> std::io::Result<()> {
    let mut cmd = Command::new(self_exe);
    cmd.arg("serve");
    cmd.env_clear();
    cmd.env(SOCKET_ENV, socket);
    cmd.env(DB_ENV, db);
    for key in spawn_forward_env() {
        if let Ok(value) = std::env::var(key) {
            cmd.env(key, value);
        }
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    cmd.spawn().map(|_child| ())
}

/// Launch the background anchor verification pass (openspec `anchor-drift`):
/// `<self_exe> --namespace <project> anchors verify --no-autostart`, run in the project
/// directory as a DETACHED process. The flag takes the bare project name
/// (the CLI treats whatever it is given as a project name).
///
/// Only a project namespace launches a pass; for any other namespace this
/// does nothing and succeeds. That is deliberate for the global namespace:
/// outside a repository anchor paths are relative to the directory the
/// capture ran in, and the global namespace is shared by all of them, so a
/// pass from one directory would report every other directory's files as
/// missing. See `docs/follow-ups/2026-11-29-global-namespace-anchor-verification.md`. Returns as soon as the process is
/// spawned; the caller never waits for it and its failure cannot affect the
/// session. The pass limits its own run time and refuses to overlap another
/// pass for the same namespace, so starting one per session is safe.
///
/// The environment is rebuilt like the daemon auto-start's, plus `PATH`: the
/// pass asks git for the worktree root and state.
pub fn spawn_anchor_verify(
    self_exe: &Path,
    socket: &Path,
    db: Option<&Path>,
    cwd: &Path,
    namespace: &Namespace,
) -> std::io::Result<()> {
    let Namespace::Project(project) = namespace else {
        return Ok(());
    };
    let mut cmd = Command::new(self_exe);
    cmd.arg("--namespace")
        .arg(project)
        // The daemon reached by the hook may already have shut down.
        .args(["anchors", "verify", "--no-autostart"]);
    cmd.current_dir(cwd);
    cmd.env_clear();
    cmd.env(SOCKET_ENV, socket);
    if let Some(db) = db {
        cmd.env(DB_ENV, db);
    }
    for key in spawn_forward_env().chain(["PATH"]) {
        if let Ok(value) = std::env::var(key) {
            cmd.env(key, value);
        }
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    cmd.spawn().map(|_child| ())
}

#[cfg(all(test, unix))]
mod anchor_verify_spawn_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::{Duration, Instant};

    #[test]
    fn the_pass_is_launched_detached_and_the_caller_does_not_wait() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let record = dir.path().join("record");
        // A stand-in binary that records how it was started, then lingers
        // far longer than the caller may wait.
        let exe = dir.path().join("fake-rusty-brain");
        std::fs::write(
            &exe,
            format!(
                "#!/bin/sh\nprintf '%s|%s|%s' \"$*\" \"$(pwd -P)\" \"$RUSTY_BRAIN_SOCKET\" > '{}'\nsleep 30\n",
                record.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        let started = Instant::now();
        spawn_anchor_verify(
            &exe,
            Path::new("/tmp/rb-test.sock"),
            None,
            &project,
            &Namespace::Project("spawned".into()),
        )
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the caller returns without waiting for the pass"
        );

        let mut recorded = String::new();
        for _ in 0..200 {
            recorded = std::fs::read_to_string(&record).unwrap_or_default();
            if recorded.matches('|').count() == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let parts: Vec<&str> = recorded.split('|').collect();
        // The bare project name: the CLI would read `project:spawned` as a
        // project literally named that, and verify the wrong namespace.
        assert_eq!(
            parts[0],
            "--namespace spawned anchors verify --no-autostart"
        );
        assert_eq!(
            Path::new(parts[1]),
            project.canonicalize().unwrap(),
            "the pass runs in the project directory"
        );
        assert_eq!(parts[2], "/tmp/rb-test.sock");
    }

    #[test]
    fn a_missing_binary_is_an_error_the_caller_can_ignore() {
        let dir = tempfile::tempdir().unwrap();
        assert!(spawn_anchor_verify(
            &dir.path().join("absent"),
            Path::new("/tmp/rb-test.sock"),
            None,
            dir.path(),
            &Namespace::Project("spawned".into()),
        )
        .is_err());
    }

    #[test]
    fn only_a_project_namespace_launches_a_pass() {
        // Nothing is spawned, so even an absent binary is not an error.
        let dir = tempfile::tempdir().unwrap();
        for namespace in [
            Namespace::Global,
            Namespace::Session {
                project: "p".into(),
                session_id: "s".into(),
            },
        ] {
            spawn_anchor_verify(
                &dir.path().join("absent"),
                Path::new("/tmp/rb-test.sock"),
                None,
                dir.path(),
                &namespace,
            )
            .unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use rb_daemon::{Daemon, DaemonConfig, JobsConfig, SharedEmbedder};
    use rb_embed::DeterministicProvider;
    use rb_types::{MemoryType, Namespace};
    use std::time::Duration;
    use tokio::sync::oneshot;

    const DIM: usize = 8;

    // Bind + run an in-process daemon on a temp UDS. Returns the dir guard, the
    // socket path, a shutdown sender, and the run JoinHandle.
    async fn start_daemon() -> (
        tempfile::TempDir,
        PathBuf,
        oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        let dir = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
        // The daemon creates this `runtime/` subdir itself at 0700, so the parent
        // perms are guaranteed private regardless of the tempdir root's mode.
        let socket = dir.path().join("runtime").join("sock");
        let db = dir.path().join("rb.db");
        let config = DaemonConfig {
            socket_path: socket.clone(),
            db_path: db,
            read_pool_size: 2,
            jobs_config: JobsConfig::default(),
            retention_policy: None,
            request_idle_timeout: None,
            enrich: None,
            fusion_mode: rb_daemon::FusionMode::Linear,
            abstain_threshold: None,
            write_gate: rb_types::WriteGateConfig::default(),
            http: None,
        };
        let embedder = SharedEmbedder::new(DeterministicProvider::new(DIM));
        let daemon = Daemon::bind(config, embedder).await.unwrap();
        let (tx, rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = daemon
                .run(async move {
                    let _ = rx.await;
                })
                .await;
        });
        // Give the accept loop a moment to be ready.
        tokio::time::sleep(Duration::from_millis(50)).await;
        (dir, socket, tx, handle)
    }

    #[tokio::test]
    async fn abstain_keeps_the_wire_reason_when_the_agent_drops_the_flag() {
        use rb_proto::{read_frame, write_frame, Handshake, HandshakeAck, Request, Response};
        use rb_types::AbstainReason::{BelowThreshold, DegradedBackend};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let peer = tokio::spawn(async move {
            let mut framed = rb_proto::bounded_framed(listener.accept().await.unwrap().0);
            let hello: Handshake = read_frame(&mut framed).await.unwrap();
            write_frame(
                &mut framed,
                &HandshakeAck {
                    contract_version: hello.contract_version,
                    ok: true,
                    message: None,
                    capabilities: vec![],
                },
            )
            .await
            .unwrap();
            for reason in [BelowThreshold, DegradedBackend] {
                let req: Request = read_frame(&mut framed).await.unwrap();
                assert!(matches!(req, Request::Recall { .. }));
                write_frame(
                    &mut framed,
                    &Response::Recalled {
                        results: vec![],
                        degraded: reason == DegradedBackend,
                        abstained: Some(reason),
                        snapshot: None,
                    },
                )
                .await
                .unwrap();
            }
        });
        let mut client =
            DaemonClient::connect(&path, Namespace::Global, Duration::from_secs(5), None, None)
                .await
                .unwrap();
        for expected in [BelowThreshold, DegradedBackend] {
            let (hits, reason) = client.recall_with_abstain("query".into(), 5).await.unwrap();
            assert!(hits.is_empty());
            assert_eq!(reason, Some(expected));
        }
        peer.await.unwrap();
    }

    /// openspec `session-read-set` against a real daemon: the summary is
    /// linked to what the session read, an archived member is skipped, and
    /// the links are what later puts the summary up for dependency review.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_summary_is_linked_to_its_read_set_and_flagged_when_a_source_is_retired() {
        let (_dir, socket, shutdown, handle) = start_daemon().await;
        let mut client = DaemonClient::connect(
            &socket,
            Namespace::Project("rb-agents-read-set".to_string()),
            Duration::from_secs(5),
            None,
            Some(ClientIdentity {
                source: Some("hook".to_string()),
                ..Default::default()
            }),
        )
        .await
        .expect("connect must succeed against a live daemon");
        let mut remember = async |text: &str| {
            client
                .remember(
                    text.to_string(),
                    None,
                    MemoryType::Insight,
                    5,
                    vec![],
                    Some(0.9),
                )
                .await
                .expect("remember must return an id")
        };
        let source = remember("the ledger stores integer cents").await;
        let other = remember("exports run nightly at two").await;
        let gone = remember("an idea that was dropped").await;
        let summary = remember("Session summary: reworked the ledger export").await;
        client.client.delete(gone.clone()).await.unwrap();

        let linked = client
            .link_derived_from(
                &summary,
                vec![
                    source.clone(),
                    gone.clone(),
                    summary.clone(),
                    other.clone(),
                    MemoryId::new(),
                ],
                Duration::from_secs(5),
            )
            .await;
        assert_eq!(
            linked,
            (2, vec![]),
            "the archived, self and unknown targets are skipped"
        );
        let stored = client.client.get(summary.clone()).await.unwrap().unwrap();
        let mut targets: Vec<MemoryId> = stored
            .links
            .iter()
            .filter(|l| l.link_type == rb_types::LinkType::DerivedFrom)
            .map(|l| l.target_id.clone())
            .collect();
        targets.sort_by_key(ToString::to_string);
        let mut expected = vec![source.clone(), other.clone()];
        expected.sort_by_key(ToString::to_string);
        assert_eq!(targets, expected);
        // An existing link satisfies a replay; it is not a degraded capture.
        assert_eq!(
            client
                .link_derived_from(&summary, vec![source.clone()], Duration::from_secs(5))
                .await,
            (1, vec![])
        );
        // No time left: nothing is sent, but a self target still needs no retry.
        let unsent = MemoryId::new();
        assert_eq!(
            client
                .link_derived_from(
                    &summary,
                    vec![unsent.clone(), summary.clone(), other.clone()],
                    Duration::ZERO
                )
                .await,
            (0, vec![unsent, other])
        );

        // The source is marked wrong: the summary comes up for review.
        client
            .client
            .feedback(source.clone(), rb_types::FeedbackKind::Wrong)
            .await
            .unwrap();
        let plan = client
            .client
            .review_plan(None, None, None, None)
            .await
            .unwrap();
        let item = plan
            .items
            .iter()
            .find(|item| item.reason == rb_types::ReviewReason::DependencyChanged)
            .expect("the summary is listed");
        assert_eq!(item.members[0].id, summary);
        assert_eq!(item.dependencies[0].id, source);
        let _ = shutdown.send(());
        let _ = handle.await;
    }

    /// The injection-time anchor fetch: nothing to ask for is an empty
    /// answer without a round trip, and a real daemon is always asked
    /// (there is no capability to check first).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hashed_anchors_for_asks_the_daemon_unless_there_is_nothing_to_ask() {
        let (_dir, socket, shutdown, handle) = start_daemon().await;
        let mut client = DaemonClient::connect(
            &socket,
            Namespace::Project("rb-agents-anchors".to_string()),
            Duration::from_secs(5),
            None,
            None,
        )
        .await
        .expect("connect must succeed against a live daemon");
        assert_eq!(
            client
                .hashed_anchors_for(Vec::new(), Duration::from_secs(5))
                .await,
            Some(Vec::new())
        );

        let mut anchor =
            rb_types::MemoryAnchor::new(rb_types::AnchorKind::File, "src/db.rs").unwrap();
        anchor.file_hash = Some(rb_types::content_hash(b"fn open() {}\n"));
        let id = client
            .client
            .remember_anchored(
                "the pool is opened lazily".to_string(),
                None,
                MemoryType::Insight,
                5,
                vec![],
                vec![],
                vec![],
                None,
                vec![anchor.clone()],
                None,
                None,
            )
            .await
            .unwrap();
        let anchors = client
            .hashed_anchors_for(vec![id.clone()], Duration::from_secs(5))
            .await
            .expect("the daemon answers");
        assert_eq!(anchors.len(), 1);
        assert_eq!(anchors[0].memory_id, id);
        assert_eq!(anchors[0].anchor.file_hash, anchor.file_hash);
        let _ = shutdown.send(());
        let _ = handle.await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remember_then_context_round_trip_over_real_daemon() {
        let (_dir, socket, shutdown, handle) = start_daemon().await;

        let mut client = DaemonClient::connect(
            &socket,
            Namespace::Project("rb-agents-test".to_string()),
            Duration::from_secs(5),
            None,
            Some(ClientIdentity {
                agent: Some("claude-code".to_string()),
                session_id: Some("sess-42".to_string()),
                source: Some("hook".to_string()),
                ..Default::default()
            }),
        )
        .await
        .expect("connect must succeed against a live daemon");

        let id = client
            .remember(
                "always run one writer thread".to_string(),
                Some("daemon design".to_string()),
                MemoryType::ArchitectureDecision,
                9,
                vec!["daemon".to_string()],
                Some(0.7),
            )
            .await
            .expect("remember must return an id");
        assert_eq!(id.to_string().len(), 36, "id is a uuid");

        let context = client
            .context()
            .await
            .expect("context must return stable entries");
        assert!(context.stable.iter().any(|entry| entry.id == id));
        let note = client
            .client
            .get(id)
            .await
            .unwrap()
            .expect("full stored detail");

        // W0.5: the handshake identity is stamped onto the write, and the
        // declared confidence (0.7 for hook captures) is persisted.
        assert_eq!(note.origin_source.as_deref(), Some("hook"));
        assert_eq!(note.origin_agent.as_deref(), Some("claude-code"));
        assert_eq!(note.session_id.as_deref(), Some("sess-42"));
        assert!((note.confidence - 0.7).abs() < f32::EPSILON);
        // user/host were not declared: the daemon fell back to its own whoami.
        assert_eq!(note.origin_user, rb_config::current_user());
        assert_eq!(note.origin_host, rb_config::current_hostname());

        // Typed code anchors: the real daemon advertises the capability, so
        // an anchored best-effort remember persists its anchors.
        let anchors = vec![
            rb_types::MemoryAnchor::parse_file_spec("src/server.rs:1-9").unwrap(),
            rb_types::MemoryAnchor::new(rb_types::AnchorKind::Symbol, "Server::run").unwrap(),
        ];
        let anchored_id = client
            .remember_anchored(
                "anchored constraint".to_string(),
                None,
                MemoryType::Constraint,
                6,
                vec!["hook".to_string()],
                Some(0.7),
                anchors.clone(),
                None,
                None,
            )
            .await
            .expect("anchored remember must return an id");
        let context = client.context().await.expect("context");
        assert!(context.stable.iter().any(|entry| entry.id == anchored_id));
        let anchored_note = client
            .client
            .get(anchored_id)
            .await
            .unwrap()
            .expect("full anchored detail");
        assert_eq!(
            anchored_note.anchors, anchors,
            "anchors must persist through the fail-open hook client"
        );

        let _ = shutdown.send(());
        let _ = handle.await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn old_client_without_identity_gets_whoami_fallback_provenance() {
        let (_dir, socket, shutdown, handle) = start_daemon().await;

        // identity=None is exactly the pre-W0.5 handshake wire shape.
        let mut client = DaemonClient::connect(
            &socket,
            Namespace::Project("rb-agents-old".to_string()),
            Duration::from_secs(5),
            None,
            None,
        )
        .await
        .expect("old-shape connect must still succeed");

        let id = client
            .remember(
                "legacy client write".to_string(),
                None,
                MemoryType::Preference,
                8,
                vec![],
                Some(1.0),
            )
            .await
            .expect("remember must return an id");

        let context = client.context().await.expect("context");
        assert!(context.stable.iter().any(|entry| entry.id == id));
        let note = client
            .client
            .get(id)
            .await
            .unwrap()
            .expect("full stored provenance");
        assert_eq!(note.origin_user, rb_config::current_user());
        assert_eq!(note.origin_host, rb_config::current_hostname());
        assert!(note.origin_agent.is_none());
        assert!(
            note.origin_source.is_none(),
            "source is client-declared only"
        );
        assert!(note.session_id.is_none());

        let _ = shutdown.send(());
        let _ = handle.await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connect_to_dead_socket_returns_none_without_panic_or_hang() {
        let dir = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
        let socket = dir.path().join("absent.sock"); // never bound

        let result = DaemonClient::connect(
            &socket,
            Namespace::Global,
            Duration::from_millis(200),
            None, // no auto-start: must not spawn, must degrade to None
            None,
        )
        .await;
        assert!(result.is_none(), "dead socket must degrade to None");
    }
}
