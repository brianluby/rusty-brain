//! `mcp` subcommand: run the MCP stdio adapter against the daemon.
//!
//! The namespace is resolved OFF the async runtime in `main.rs` (same as the
//! CLI path) and threaded into `run_mcp`. stdout carries ONLY JSON-RPC frames;
//! tracing goes to stderr.
//!
//! Transport resilience (W0.1): the daemon closes idle connections (60s
//! default), which is routine for an MCP session, so both the request proxy and
//! the background change subscriber reconnect instead of dying with the first
//! broken connection.

use crate::client::{connect_or_start, LOCAL_STARTUP_DEADLINE};
use async_trait::async_trait;
use rb_config::anchor_verify::DecisionRoot;
use rb_mcp::{serve_stdio_with_buffer, ChangeBuffer, DaemonProxy};
use rb_proto::{Client, Request, Response, SubscribeItem};
use rb_types::Decision;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::BufReader;
use tokio::sync::Mutex;
use tokio::time::Instant;

/// Sleeps between successive proxy reconnect attempts: one immediate attempt,
/// then one retry per entry. `connect_or_start` already retries auto-start
/// internally; this outer schedule only covers a daemon slow to die or rebind.
const RECONNECT_BACKOFF: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(300),
    Duration::from_millis(900),
];

/// Subscriber reconnect backoff: capped exponential, reset to the initial value
/// on each successful resubscribe.
const SUBSCRIBE_BACKOFF_INITIAL: Duration = Duration::from_millis(500);
const SUBSCRIBE_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// Adapts the daemon `rb_proto::Client` to the adapter's `DaemonProxy` seam,
/// reconnecting (with auto-start) when the connection has died between calls.
pub struct ClientProxy {
    /// `None` after a transport failure; rebuilt lazily by the next call.
    client: Option<Client>,
    socket_path: PathBuf,
    db_path: PathBuf,
    namespace: rb_types::Namespace,
    self_exe: PathBuf,
    startup_timeout: Duration,
    decision_root: Option<Arc<DecisionRoot>>,
}

/// Which phase of a request round-trip failed. See the retry rule on
/// [`ClientProxy::call`].
enum CallFailure {
    Send(rb_types::Error),
    Recv(rb_types::Error),
}

impl CallFailure {
    fn into_error(self) -> rb_types::Error {
        match self {
            CallFailure::Send(e) | CallFailure::Recv(e) => e,
        }
    }

    fn is_local_rejection(&self) -> bool {
        matches!(self, Self::Send(rb_types::Error::InvalidArgument(_)))
    }
}

/// One send+recv round trip with the failure phase preserved.
async fn attempt_call(
    client: &mut Client,
    request: &Request,
) -> std::result::Result<Response, CallFailure> {
    client
        .send_request(request)
        .await
        .map_err(CallFailure::Send)?;
    client.recv_response().await.map_err(CallFailure::Recv)
}

/// Whether `request` is safe to retry after a SUCCESSFUL send with a lost
/// response: only ops the daemon cannot have mutated state for. `Remember`
/// creates a new row per execution and is the canonical non-retryable case;
/// `Update`/`Delete`/`RunJob`/`Reembed` are conservatively excluded too.
fn retry_safe_after_send(request: &Request) -> bool {
    matches!(
        request,
        Request::Ping
            | Request::Recall { .. }
            | Request::Get { .. }
            | Request::List { .. }
            | Request::Graph { .. }
            | Request::Decision(Decision::Get { .. } | Decision::Impact { .. })
            | Request::Context
    )
}

impl ClientProxy {
    /// Wrap a connected daemon client plus everything needed to reconnect.
    pub fn new(
        client: Client,
        socket_path: PathBuf,
        db_path: PathBuf,
        namespace: rb_types::Namespace,
        self_exe: PathBuf,
        startup_timeout: Duration,
    ) -> Self {
        Self {
            client: Some(client),
            socket_path,
            db_path,
            namespace,
            self_exe,
            startup_timeout,
            decision_root: None,
        }
    }

    /// Drop any dead client and rebuild the connection (auto-starting the
    /// daemon if needed), backing off per [`RECONNECT_BACKOFF`].
    async fn reconnect(&mut self) -> rb_types::Result<()> {
        self.client = None;
        let deadline = Instant::now() + self.startup_timeout.min(LOCAL_STARTUP_DEADLINE);
        let mut last_err: Option<rb_types::Error> = None;
        for (attempt, backoff) in std::iter::once(None)
            .chain(RECONNECT_BACKOFF.iter().map(Some))
            .enumerate()
        {
            if let Some(backoff) = backoff {
                tokio::time::sleep_until((Instant::now() + *backoff).min(deadline)).await;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match connect_or_start(
                &self.socket_path,
                &self.db_path,
                self.namespace.clone(),
                self.self_exe.clone(),
                Some(crate::client::client_identity("mcp")),
                remaining,
            )
            .await
            {
                Ok(client) => {
                    self.client = Some(client);
                    return Ok(());
                }
                Err(e) => {
                    tracing::warn!(error = %e, attempt, "mcp proxy reconnect attempt failed");
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| rb_types::Error::Io("reconnect failed".into())))
    }

    /// Borrow the live client, reconnecting first if a previous failure (or a
    /// non-retryable lost-response) left the proxy without one.
    async fn ensure_connected(&mut self) -> rb_types::Result<&mut Client> {
        if self.client.is_none() {
            self.reconnect().await?;
        }
        self.client
            .as_mut()
            .ok_or_else(|| rb_types::Error::Io("not connected".into()))
    }
}

#[async_trait]
impl DaemonProxy for ClientProxy {
    // Materialize decision evidence once, then use raw send/recv so the daemon's
    // Response::Error stays a Response (surfaced as an isError tool result),
    // and local rejections or transport failures become Err.
    //
    // Local argument rejection writes no frame and leaves the connection reusable.
    // RETRY RULE (see rb_proto::Client::send_request / recv_response): a transport
    // SEND failure (commonly an idle timeout) gets one reconnect with the
    // original request, including the same decision receipt key and hashes.
    // A RECV failure after a successful send is ambiguous
    // for mutating ops (the daemon may have committed and only the response was
    // lost), so only read-only ops are retried; mutating ops return the error
    // and the NEXT call rebuilds the connection lazily.
    async fn call(&mut self, mut request: Request) -> rb_types::Result<Response> {
        if let Request::Decision(Decision::Write(mut write)) = request {
            let root = self.decision_root.clone().ok_or_else(|| {
                rb_types::Error::InvalidArgument(
                    "decision evidence project root unavailable".into(),
                )
            })?;
            let file = write.file;
            write.file = tokio::task::spawn_blocking(move || root.hash(file))
                .await
                .map_err(|_| rb_types::Error::Io("decision evidence task failed".into()))??;
            request = Request::Decision(Decision::Write(write));
        }
        let failure = {
            let client = self.ensure_connected().await?;
            // Anchor-capability gate (typed code anchors): this raw path
            // bypasses the typed Client wrappers, so it must apply the same
            // fail-fast rule — a daemon that did not advertise the `anchors`
            // capability would silently DROP `Remember.anchors` / IGNORE
            // anchor filters instead of erroring.
            if rb_proto::request_uses_anchors(&request) && !client.supports_anchors() {
                return Err(rb_types::Error::InvalidArgument(
                    "this daemon does not support typed code anchors (no `anchors` \
                     capability in its handshake); upgrade and restart the daemon"
                        .to_string(),
                ));
            }
            match attempt_call(client, &request).await {
                Ok(resp) => return Ok(resp),
                Err(f) => f,
            }
        };

        if failure.is_local_rejection() {
            return Err(failure.into_error());
        }

        // The connection is dead either way; never reuse a broken stream.
        self.client = None;

        let retryable = match &failure {
            CallFailure::Send(_) => true,
            CallFailure::Recv(_) => retry_safe_after_send(&request),
        };
        if !retryable {
            // Surface the ambiguous failure immediately. An eager reconnect
            // here can consume a whole startup budget while serial stdio dispatch
            // stalls every other tool call — and buys nothing: the next call
            // reconnects lazily via `ensure_connected`.
            return Err(failure.into_error());
        }

        tracing::warn!(
            error = %failure.into_error(),
            "mcp proxy connection dead; reconnecting and retrying once"
        );
        let client = self.ensure_connected().await?;
        match attempt_call(client, &request).await {
            Ok(resp) => Ok(resp),
            Err(f) => {
                if !f.is_local_rejection() {
                    self.client = None;
                }
                Err(f.into_error())
            }
        }
    }
}

/// Run the MCP adapter: connect (auto-start) a proxy connection, spawn a
/// background subscriber on a SECOND connection that feeds a bounded change
/// ring, then serve stdio with `poll_changes` draining that ring.
///
/// The `namespace` is resolved off the async runtime in `main.rs` (shells out to
/// git / reads files), consistent with the CLI path.
pub async fn run_mcp(
    socket_path: &Path,
    db_path: &Path,
    namespace: rb_types::Namespace,
    startup_timeout: Duration,
) -> anyhow::Result<()> {
    let self_exe =
        std::env::current_exe().map_err(|e| anyhow::anyhow!("locating own executable: {e}"))?;
    let decision_root = if rb_mcp::tools::full_toolset_enabled() {
        tokio::task::spawn_blocking(|| {
            let cwd = std::env::current_dir().ok()?;
            let root = rb_config::anchor_verify::project_root(&cwd, Duration::from_secs(2));
            if !cwd.starts_with(&root) {
                return None;
            }
            DecisionRoot::open(&root).ok().map(Arc::new)
        })
        .await?
    } else {
        None
    };
    let client = connect_or_start(
        socket_path,
        db_path,
        namespace.clone(),
        self_exe.clone(),
        Some(crate::client::client_identity("mcp")),
        startup_timeout,
    )
    .await
    .map_err(|e| anyhow::anyhow!("connecting to daemon: {e}"))?;

    // Bounded ring shared between the background subscriber and poll_changes.
    let buffer = Arc::new(Mutex::new(ChangeBuffer::new(1024)));

    // Background subscriber on a dedicated, read-only connection. It reconnects
    // with capped backoff for the adapter's lifetime; while down, poll_changes
    // reports `subscriber.status = "disconnected"` instead of going silently
    // deaf. A subscriber outage is never fatal to tool serving.
    let sub_buffer = Arc::clone(&buffer);
    let sub_socket = socket_path.to_path_buf();
    let sub_db = db_path.to_path_buf();
    let sub_ns = namespace.clone();
    let sub_exe = self_exe.clone();
    tokio::spawn(async move {
        run_subscriber(
            &sub_socket,
            &sub_db,
            sub_ns,
            sub_exe,
            sub_buffer,
            startup_timeout,
        )
        .await;
    });

    let mut proxy = ClientProxy::new(
        client,
        socket_path.to_path_buf(),
        db_path.to_path_buf(),
        namespace,
        self_exe,
        startup_timeout,
    );
    proxy.decision_root = decision_root;
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    serve_stdio_with_buffer(stdin, stdout, proxy, buffer)
        .await
        .map_err(|e| anyhow::anyhow!("mcp adapter failed: {e}"))?;
    Ok(())
}

/// Background loop: keep a subscriber connection alive for the adapter's
/// lifetime, pushing namespace-scoped change events into the shared ring.
/// Connect/subscribe/stream failures mark the buffer disconnected and retry
/// with capped exponential backoff (reset on each successful resubscribe);
/// the task ends only with the runtime.
async fn run_subscriber(
    socket_path: &Path,
    db_path: &Path,
    namespace: rb_types::Namespace,
    self_exe: std::path::PathBuf,
    buffer: Arc<Mutex<ChangeBuffer>>,
    startup_timeout: Duration,
) {
    let mut backoff = SUBSCRIBE_BACKOFF_INITIAL;
    // W2.7 replay cursor: the highest oplog seq this subscriber has pushed
    // into the ring. On reconnect we resubscribe `--since cursor`, so the
    // daemon replays whatever committed during the outage instead of those
    // changes being silently missed. `None` until the first seq-stamped event
    // (a first connect has nothing to resume; a pre-seq daemon never advances
    // it, which degrades to today's live-only behavior).
    let mut cursor: Option<u64> = None;
    loop {
        match connect_and_subscribe(
            socket_path,
            db_path,
            namespace.clone(),
            self_exe.clone(),
            cursor,
            startup_timeout,
        )
        .await
        {
            Ok(mut client) => {
                buffer.lock().await.set_connected();
                backoff = SUBSCRIBE_BACKOFF_INITIAL;
                pump_changes(&mut client, &buffer, &mut cursor).await;
                buffer.lock().await.set_disconnected();
            }
            Err(e) => {
                buffer.lock().await.set_disconnected();
                tracing::warn!(
                    error = %e,
                    retry_in = ?backoff,
                    "mcp change subscriber connect/subscribe failed"
                );
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(SUBSCRIBE_BACKOFF_MAX);
    }
}

/// Open a fresh connection (auto-starting the daemon if needed) and switch it
/// into the change stream, resuming from `since` when a cursor exists (W2.7).
async fn connect_and_subscribe(
    socket_path: &Path,
    db_path: &Path,
    namespace: rb_types::Namespace,
    self_exe: std::path::PathBuf,
    since: Option<u64>,
    startup_timeout: Duration,
) -> rb_types::Result<Client> {
    let mut client = connect_or_start(
        socket_path,
        db_path,
        namespace,
        self_exe,
        Some(crate::client::client_identity("mcp")),
        startup_timeout,
    )
    .await?;
    client.subscribe_since(since).await?;
    Ok(client)
}

/// Drain the live stream into the ring until it errors (daemon restart or
/// shutdown), advancing the replay cursor past every seq-stamped event; the
/// caller handles reconnect.
async fn pump_changes(
    client: &mut Client,
    buffer: &Arc<Mutex<ChangeBuffer>>,
    cursor: &mut Option<u64>,
) {
    loop {
        match client.recv_change().await {
            Ok(SubscribeItem::Change(evt)) => {
                if let Some(seq) = evt.seq {
                    *cursor = Some(cursor.unwrap_or(0).max(seq));
                }
                buffer.lock().await.push(evt);
            }
            Ok(SubscribeItem::Lagged(n)) => {
                buffer.lock().await.record_dropped(n);
            }
            Err(e) => {
                tracing::debug!(error = %e, "mcp change subscriber stream ended");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    async fn read_json(stream: &mut tokio::net::UnixStream) -> std::io::Result<serde_json::Value> {
        use tokio::io::AsyncReadExt;
        let length = stream.read_u32().await?;
        assert!(length <= 1024 * 1024);
        let mut bytes = vec![0; length as usize];
        stream.read_exact(&mut bytes).await?;
        serde_json::from_slice(&bytes).map_err(std::io::Error::other)
    }

    async fn write_json(stream: &mut tokio::net::UnixStream, value: serde_json::Value) {
        use tokio::io::AsyncWriteExt;
        let bytes = serde_json::to_vec(&value).unwrap();
        stream
            .write_u32(u32::try_from(bytes.len()).unwrap())
            .await
            .unwrap();
        stream.write_all(&bytes).await.unwrap();
    }

    #[tokio::test]
    async fn local_curation_rejections_preserve_the_legacy_connection() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("legacy.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let accepted = Arc::clone(&connections);
        let server = tokio::spawn(async move {
            let mut peers = tokio::task::JoinSet::new();
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                accepted.fetch_add(1, Ordering::SeqCst);
                peers.spawn(async move {
                    read_json(&mut stream).await.unwrap();
                    write_json(
                        &mut stream,
                        serde_json::json!({
                            "contract_version": rb_proto::CONTRACT_VERSION,
                            "ok": true, "message": null, "capabilities": []
                        }),
                    )
                    .await;
                    while let Ok(request) = read_json(&mut stream).await {
                        assert_eq!(request["op"], "Ping", "curation must not reach an old peer");
                        write_json(
                            &mut stream,
                            serde_json::json!({
                                "result": "Pong",
                                "contract_version": rb_proto::CONTRACT_VERSION,
                                "recall_channels": null
                            }),
                        )
                        .await;
                    }
                });
            }
        });
        let client = Client::connect(&socket, rb_types::Namespace::Global)
            .await
            .unwrap();
        let mut proxy = ClientProxy::new(
            client,
            socket,
            dir.path().join("unused.db"),
            rb_types::Namespace::Global,
            std::env::current_exe().unwrap(),
            Duration::from_secs(5),
        );
        let rejection = proxy
            .call(Request::Decision(Decision::Get {
                choice_key: "db".into(),
            }))
            .await;
        assert!(
            matches!(rejection, Err(rb_types::Error::InvalidArgument(msg)) if msg.contains("upgrade"))
        );
        for human_curated in [false, true] {
            let result = proxy
                .call(Request::Update {
                    id: rb_types::MemoryId::new(),
                    updates: rb_types::MemoryUpdates {
                        human_curated: Some(human_curated),
                        ..Default::default()
                    },
                })
                .await;
            assert!(matches!(result, Err(rb_types::Error::InvalidArgument(_))));
        }
        let response = proxy.call(Request::Ping).await;
        drop(proxy);
        server.abort();
        let _ = server.await;
        assert!(matches!(response, Ok(Response::Pong { .. })));
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }

    async fn decision_peer(
        listener: &tokio::net::UnixListener,
        legacy: bool,
    ) -> tokio::net::UnixStream {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_json(&mut stream).await.unwrap();
        let mut capabilities = vec![rb_proto::CAP_ANCHORS];
        if !legacy {
            capabilities.push(rb_proto::CAP_AGENT_DECISIONS);
        }
        write_json(
            &mut stream,
            serde_json::json!({
                "contract_version":rb_proto::CONTRACT_VERSION, "ok":true, "message":null,
                "capabilities":capabilities,
            }),
        )
        .await;
        stream
    }

    async fn expect_ping(stream: &mut tokio::net::UnixStream) {
        assert_eq!(read_json(stream).await.unwrap()["op"], "Ping");
        write_json(stream, serde_json::json!({
            "result":"Pong", "contract_version":rb_proto::CONTRACT_VERSION, "recall_channels":null
        })).await;
    }

    fn decision_write(content: &str) -> Request {
        rb_mcp::build_request(
            "decision_write",
            &serde_json::json!({
                "choice_key":"database/production", "request_id":"db:1", "file":"db.rs:1",
                "content":content, "rationale":"Transactional writes"
            }),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn decision_write_reuses_hashed_frame_on_send_failure_but_not_a_lost_reply() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let socket = dir.path().join("reconnect.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let file = root.join("db.rs");
        std::fs::write(&file, "abc").unwrap();
        let peer = tokio::spawn(async move {
            let mut initial = decision_peer(&listener, false).await;
            // The oversized request must leave this connection usable.
            expect_ping(&mut initial).await;
            drop(initial);
            let mut retry = decision_peer(&listener, false).await;
            std::fs::remove_file(file).unwrap();
            let frame = read_json(&mut retry).await.unwrap();
            assert_eq!(frame["op"], "Decision");
            assert_eq!(frame["request_id"], "db:1");
            let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
            assert_eq!(frame["file"]["file_hash"], digest);
            assert_eq!(frame["file"]["range_hash"], digest);
            assert!(!frame.to_string().contains("\"abc\""));
            drop(retry); // committed, response lost
            expect_ping(&mut decision_peer(&listener, false).await).await;
        });
        let mut proxy = ClientProxy {
            client: Some(
                Client::connect(&socket, rb_types::Namespace::Global)
                    .await
                    .unwrap(),
            ),
            socket_path: socket,
            db_path: dir.path().join("unused.db"),
            namespace: rb_types::Namespace::Global,
            self_exe: std::env::current_exe().unwrap(),
            startup_timeout: Duration::from_secs(2),
            decision_root: Some(Arc::new(DecisionRoot::open(&root).unwrap())),
        };
        let oversized = proxy
            .call(decision_write(&"x".repeat(rb_proto::MAX_FRAME_BYTES)))
            .await;
        assert!(
            matches!(oversized, Err(rb_types::Error::InvalidArgument(msg)) if msg.contains("frame"))
        );
        assert!(matches!(
            proxy.call(Request::Ping).await,
            Ok(Response::Pong { .. })
        ));
        let err = proxy.call(decision_write("PostgreSQL")).await.unwrap_err();
        assert!(matches!(err, rb_types::Error::Io(_)), "{err}");
        assert!(proxy.client.is_none(), "lost reply invalidates the stream");
        assert!(matches!(
            proxy.call(Request::Ping).await,
            Ok(Response::Pong { .. })
        ));
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn decision_read_rechecks_capability_on_reconnect_without_breaking_legacy_stream() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("read.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let peer = tokio::spawn(async move {
            let mut stream = decision_peer(&listener, false).await;
            assert_eq!(read_json(&mut stream).await.unwrap()["action"], "get");
            drop(stream);
            expect_ping(&mut decision_peer(&listener, true).await).await;
        });
        let mut proxy = ClientProxy::new(
            Client::connect(&socket, rb_types::Namespace::Global)
                .await
                .unwrap(),
            socket,
            dir.path().join("unused.db"),
            rb_types::Namespace::Global,
            std::env::current_exe().unwrap(),
            Duration::from_secs(2),
        );
        let err = proxy
            .call(Request::Decision(rb_types::Decision::Get {
                choice_key: "db".into(),
            }))
            .await
            .unwrap_err();
        assert!(matches!(err, rb_types::Error::InvalidArgument(msg) if msg.contains("upgrade")));
        assert!(matches!(
            proxy.call(Request::Ping).await,
            Ok(Response::Pong { .. })
        ));
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn reconnect_shares_one_deadline_across_attempts() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stalled.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let accepted = Arc::clone(&connections);
        let server = tokio::spawn(async move {
            let mut streams = Vec::new();
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                accepted.fetch_add(1, Ordering::SeqCst);
                streams.push(stream);
            }
        });
        let mut proxy = ClientProxy {
            client: None,
            socket_path: socket,
            db_path: dir.path().join("unused.db"),
            namespace: rb_types::Namespace::Global,
            self_exe: std::env::current_exe().unwrap(),
            startup_timeout: Duration::from_millis(100),
            decision_root: None,
        };
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(Duration::from_secs(3), proxy.call(Request::Ping)).await;
        let elapsed = started.elapsed();
        server.abort();
        let _ = server.await;
        assert!(matches!(result.unwrap(), Err(rb_types::Error::Io(_))));
        assert_eq!(connections.load(Ordering::SeqCst), 1);
        assert!(
            elapsed < Duration::from_secs(1),
            "reconnect took {elapsed:?}"
        );
    }

    // The retry rule's idempotency split: read-only ops may be retried after a
    // lost response; anything that writes (or streams) must not be, because the
    // daemon may already have executed it.
    #[test]
    fn lost_response_retry_is_limited_to_read_only_ops() {
        let id = rb_types::MemoryId::new;
        for req in [
            Request::Ping,
            Request::Recall {
                query: "q".into(),
                memory_type: None,
                tags: vec![],
                limit: 5,
                filter: rb_types::RecallFilter::default(),
            },
            Request::Get { id: id() },
            Request::Decision(rb_types::Decision::Get {
                choice_key: "db".into(),
            }),
            Request::Decision(rb_types::Decision::Impact {
                source_id: id(),
                after: None,
                limit: 50,
            }),
            Request::List {
                min_importance: None,
                limit: 10,
                filter: rb_types::RecallFilter::default(),
            },
            Request::Graph { id: id(), depth: 2 },
            Request::Context,
        ] {
            assert!(retry_safe_after_send(&req), "read-only must retry: {req:?}");
        }
        for req in [
            decision_write("PostgreSQL"),
            Request::Remember {
                choice_key: None,
                request_id: None,
                legacy_unknown: None,
                anchors: vec![],
                content: "c".into(),
                context: None,
                memory_type: rb_types::MemoryType::Insight,
                importance: 5,
                keywords: vec![],
                tags: vec![],
                related_files: vec![],
                confidence: None,
                supersedes: None,
                evidence: None,
                human_curated: None,
                allow_curated_supersede: None,
            },
            Request::Update {
                id: id(),
                updates: Default::default(),
            },
            Request::Delete { id: id() },
            Request::Subscribe { since: None },
            Request::RunJob {
                job: rb_types::JobKind::LinkDecay,
            },
            Request::Reembed { limit: None },
        ] {
            assert!(
                !retry_safe_after_send(&req),
                "mutating/streaming must not retry: {req:?}"
            );
        }
    }
}
