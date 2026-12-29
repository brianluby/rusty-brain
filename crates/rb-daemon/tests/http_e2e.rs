//! End-to-end tests for the opt-in loopback HTTP listener (HTTP PRD
//! HTTP-1/HTTP-2): op mirroring against the UDS path, and the fail-closed
//! security matrix (loopback-only bind, admin gating, Host/Origin checks,
//! body/timeout/connection bounds, zero footprint when disabled, graceful
//! shutdown).
//!
//! Requests are built and parsed RAW over `TcpStream` (no HTTP client
//! library) so hostile shapes — foreign Host, oversized bodies, stalled
//! connections — are exactly what goes on the wire.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use rb_daemon::{Daemon, DaemonConfig, HttpListenerConfig, SharedEmbedder};
use rb_embed::DeterministicProvider;
use rb_proto::{Client, Request, Response};
use rb_store::{SqliteStore, Store};
use rb_types::{AbstainReason, MemoryType, Namespace};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

#[path = "support/recall.rs"]
pub mod recall_fixture;
use recall_fixture::{seed_hit, CalibratedVectors, DIM};

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::temp_dir()).unwrap()
}

fn loopback_ephemeral() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

struct RunningDaemon {
    socket: PathBuf,
    http_addr: Option<SocketAddr>,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

impl RunningDaemon {
    async fn start(http: Option<HttpListenerConfig>) -> RunningDaemon {
        Self::configured(
            http,
            SharedEmbedder::new(DeterministicProvider::new(DIM)),
            rb_engine::FusionMode::Linear,
            None,
        )
        .await
    }

    fn config(dir: &tempfile::TempDir, http: Option<HttpListenerConfig>) -> DaemonConfig {
        DaemonConfig {
            socket_path: dir.path().join("runtime/sock"),
            db_path: dir.path().join("memory.db"),
            read_pool_size: 4,
            jobs_config: rb_daemon::JobsConfig::default(),
            retention_policy: None,
            request_idle_timeout: None,
            enrich: None,
            fusion_mode: rb_engine::FusionMode::Linear,
            abstain_threshold: None,
            write_gate: rb_types::WriteGateConfig::default(),
            http,
        }
    }

    async fn configured(
        http: Option<HttpListenerConfig>,
        embedder: SharedEmbedder,
        fusion_mode: rb_engine::FusionMode,
        abstain_threshold: Option<f32>,
    ) -> Self {
        let dir = tempdir();
        let cfg = DaemonConfig {
            fusion_mode,
            abstain_threshold,
            ..Self::config(&dir, http)
        };
        let socket = cfg.socket_path.clone();
        let mut daemon = Daemon::bind(cfg, embedder).await.unwrap();
        daemon.set_audit_timeout_for_test(Duration::from_secs(5));
        let http_addr = daemon.http_addr();

        let (tx, rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            daemon
                .run(async move {
                    let _ = rx.await;
                })
                .await
                .unwrap();
        });

        let mut ready = false;
        for _ in 0..200 {
            if tokio::net::UnixStream::connect(&socket).await.is_ok() {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(ready, "daemon socket not reachable at startup");

        RunningDaemon {
            socket,
            http_addr,
            shutdown: Some(tx),
            task: Some(task),
            _dir: dir,
        }
    }

    fn http_addr(&self) -> SocketAddr {
        self.http_addr.expect("daemon started with http enabled")
    }

    async fn stop(mut self) {
        self.shutdown().await;
    }

    async fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("daemon task did not shut down within 5s")
                .expect("daemon task failed during shutdown");
        }
    }
}

/// Build a raw HTTP/1.1 request. `host: None` omits the Host header entirely.
fn build_request(
    method: &str,
    path: &str,
    host: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: Option<&str>,
) -> Vec<u8> {
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    if let Some(host) = host {
        req.push_str(&format!("Host: {host}\r\n"));
    }
    for (name, value) in extra_headers {
        req.push_str(&format!("{name}: {value}\r\n"));
    }
    req.push_str("Connection: close\r\n");
    if let Some(body) = body {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    let mut bytes = req.into_bytes();
    if let Some(body) = body {
        bytes.extend_from_slice(body.as_bytes());
    }
    bytes
}

/// Send raw bytes, read to EOF, return (status, head, body). `Connection:
/// close` makes read-to-EOF well-defined. `head` is the status line plus
/// response headers (lowercased for case-insensitive header assertions).
async fn raw_round_trip_full(addr: SocketAddr, request: &[u8]) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(request).await.unwrap();
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut buf))
        .await
        .expect("server did not respond within 10s")
        .unwrap();
    let text = String::from_utf8_lossy(&buf).to_string();
    let status: u16 = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("no status line in response: {text:?}"));
    let (head, body) = text
        .split_once("\r\n\r\n")
        .map(|(h, b)| (h.to_ascii_lowercase(), b.to_string()))
        .unwrap_or_default();
    (status, head, body)
}

/// Send raw bytes, read to EOF, return (status, body).
async fn raw_round_trip(addr: SocketAddr, request: &[u8]) -> (u16, String) {
    let (status, _head, body) = raw_round_trip_full(addr, request).await;
    (status, body)
}

/// The custom header REQUIRED on every route: it scopes the request AND (as
/// a non-simple header) forces browsers into a failing CORS preflight.
const NS_HEADER: (&str, &str) = ("x-rusty-brain-namespace", "global");

/// JSON POST with well-formed loopback Host, JSON content type, and the
/// required namespace header.
async fn post_json(addr: SocketAddr, path: &str, body: &str) -> (u16, String) {
    let host = addr.to_string();
    let req = build_request(
        "POST",
        path,
        Some(&host),
        &[("Content-Type", "application/json"), NS_HEADER],
        Some(body),
    );
    raw_round_trip(addr, &req).await
}

async fn get(addr: SocketAddr, path: &str) -> (u16, String) {
    let host = addr.to_string();
    let req = build_request("GET", path, Some(&host), &[NS_HEADER], None);
    raw_round_trip(addr, &req).await
}

/// Serialize an `rb_proto::Request` to its tagged wire JSON (the `/ops` body
/// and — with the tag stripped — the shortcut-endpoint bodies), so tests never
/// hand-write wire shapes.
fn op_json(req: &Request) -> serde_json::Value {
    serde_json::to_value(req).unwrap()
}

fn shortcut_body(req: &Request) -> String {
    let mut v = op_json(req);
    v.as_object_mut().unwrap().remove("op");
    v.to_string()
}

fn recall_request(query: &str) -> Request {
    Request::Recall {
        query: query.to_string(),
        memory_type: None,
        tags: vec![],
        limit: 10,
        filter: rb_types::RecallFilter::default(),
    }
}

fn remember_request(content: &str) -> Request {
    Request::Remember {
        choice_key: None,
        request_id: None,
        legacy_unknown: None,
        content: content.to_string(),
        context: None,
        memory_type: MemoryType::Insight,
        importance: 6,
        keywords: vec![],
        tags: vec![],
        related_files: vec![],
        confidence: None,
        supersedes: None,
        anchors: vec![],
        evidence: None,
        human_curated: None,
        allow_curated_supersede: None,
    }
}

// ---------------------------------------------------------------------------
// Off-by-default / bind validation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn abstain_threshold_bind_rejects_invalid_before_admission() {
    for accept in [false, true] {
        for http in [false, true] {
            for t in [
                f32::NAN,
                f32::INFINITY,
                f32::NEG_INFINITY,
                -0.1,
                1.1,
                0.0,
                1.0,
            ] {
                let dir = tempdir();
                let config = DaemonConfig {
                    abstain_threshold: Some(t),
                    fusion_mode: rb_engine::FusionMode::Rrf,
                    ..RunningDaemon::config(&dir, http.then(HttpListenerConfig::default))
                };
                let provider = SharedEmbedder::new(DeterministicProvider::new(DIM));
                let bound = if accept {
                    Daemon::bind_accepting_model_change(config, provider).await
                } else {
                    Daemon::bind(config, provider).await
                };
                if t == 0.0 || t == 1.0 {
                    let daemon = bound.unwrap();
                    assert_eq!(daemon.http_addr().is_some(), http);
                    daemon.run(async {}).await.unwrap();
                } else {
                    let err = bound.unwrap_err();
                    assert!(
                        matches!(err, rb_types::Error::InvalidArgument(msg) if msg.contains("[search] abstain_threshold"))
                    );
                    assert!(dir.path().read_dir().unwrap().next().is_none());
                }
            }
        }
    }
}

#[tokio::test]
async fn abstain_threshold_bind_rejects_invalid_before_model_cutover() {
    let dir = tempdir();
    let mut cfg = RunningDaemon::config(&dir, Some(HttpListenerConfig::default()));
    cfg.abstain_threshold = Some(f32::NAN);
    let db = cfg.db_path.clone();
    let mut note = rb_types::MemoryNote::new(
        Namespace::Global,
        "Preserve the old embedding space".into(),
        MemoryType::Insight,
        5,
    );
    note.embedding_model = "old-model".into();
    note.embedding_input_version = "v2-composite".into();
    let vector = [1.0; DIM];
    let old = SqliteStore::open_with_model(&db, DIM, "old-model").unwrap();
    old.insert_memory(&note, Some(&vector)).unwrap();
    drop(old);
    let err = Daemon::bind_accepting_model_change(
        cfg,
        SharedEmbedder::new(DeterministicProvider::new(DIM * 2)),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, rb_types::Error::InvalidArgument(_)));
    assert!(!dir.path().join("runtime").exists());
    let old = SqliteStore::open_with_model(&db, DIM, "old-model").unwrap();
    let stored = old.get_memory(&note.id).unwrap().unwrap();
    assert_eq!(stored.embedding_model, note.embedding_model);
    assert_eq!(stored.embedding_input_version, note.embedding_input_version);
    assert_eq!(
        old.vector_search(&Namespace::Global, &vector, 1).unwrap()[0].0,
        note.id
    );
}

/// SECURITY: no HTTP config means ZERO footprint — no TCP socket is bound and
/// no listener task exists. The UDS path is untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disabled_http_has_zero_footprint() {
    let daemon = RunningDaemon::start(None).await;
    assert!(
        daemon.http_addr.is_none(),
        "no http config must mean no bound address"
    );
    // UDS still serves.
    let mut client = Client::connect(&daemon.socket, Namespace::Global)
        .await
        .unwrap();
    client.ping().await.unwrap();
    daemon.stop().await;
}

/// SECURITY (fail closed): the daemon re-validates the bind address itself —
/// a non-loopback address is refused at bind even if a caller bypassed the
/// config-layer validation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn non_loopback_bind_fails_closed_at_daemon_bind() {
    let dir = tempdir();
    let cfg = DaemonConfig {
        socket_path: dir.path().join("runtime").join("sock"),
        db_path: dir.path().join("memory.db"),
        read_pool_size: 2,
        jobs_config: rb_daemon::JobsConfig::default(),
        retention_policy: None,
        request_idle_timeout: None,
        enrich: None,
        fusion_mode: rb_engine::FusionMode::Linear,
        abstain_threshold: None,
        write_gate: rb_types::WriteGateConfig::default(),
        http: Some(HttpListenerConfig {
            bind: "0.0.0.0:0".parse().unwrap(),
            ..Default::default()
        }),
    };
    let err = Daemon::bind(cfg, SharedEmbedder::new(DeterministicProvider::new(DIM)))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("loopback"),
        "must refuse non-loopback bind: {err}"
    );
}

// ---------------------------------------------------------------------------
// Op mirroring (parity with UDS)
// ---------------------------------------------------------------------------

async fn recall_routes(
    daemon: &RunningDaemon,
    uds: &mut Client,
    query: &str,
    filter: rb_types::RecallFilter,
) -> Vec<(Vec<rb_types::SearchResult>, bool, Option<AbstainReason>)> {
    let start = std::time::Instant::now();
    let (hits, degraded, reason, snapshot) = uds
        .recall_filtered_with_status(query.into(), filter.clone(), 10)
        .await
        .unwrap();
    eprintln!("latency_us uds {}", start.elapsed().as_micros());
    assert!(snapshot.is_some(), "stable corpus must be auditable");
    let mut routes = vec![(hits, degraded, reason)];
    let mut req = recall_request(query);
    if let Request::Recall { filter: f, .. } = &mut req {
        *f = filter;
    }
    for (path, json) in [
        ("/recall", shortcut_body(&req)),
        ("/ops", op_json(&req).to_string()),
    ] {
        let start = std::time::Instant::now();
        let (status, body) = post_json(daemon.http_addr(), path, &json).await;
        assert_eq!(status, 200, "{body}");
        let Response::Recalled {
            results,
            degraded,
            abstained,
            snapshot: http_snapshot,
        } = serde_json::from_str(&body).unwrap()
        else {
            panic!("unexpected response: {body}");
        };
        eprintln!("latency_us {path} {}", start.elapsed().as_micros());
        assert_eq!(http_snapshot, snapshot, "{path} {query}");
        routes.push((results, degraded, abstained));
    }
    routes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abstain_threshold_transport_matrix() {
    use rb_engine::FusionMode::{Linear, Rrf};
    let mut failures = Vec::new();
    for (fusion, threshold, weak, strong) in [
        (Linear, None, false, true),
        (Linear, Some(0.22), false, true),
        (Linear, Some(0.0), true, true),
        (Linear, Some(0.18), true, true),
        (Linear, Some(1.0), false, false),
        (Rrf, None, true, true),
        (Rrf, Some(0.0), true, true),
        (Rrf, Some(1.0), true, true),
    ] {
        let start = std::time::Instant::now();
        let mut daemon = RunningDaemon::configured(
            Some(HttpListenerConfig::default()),
            SharedEmbedder::new(CalibratedVectors),
            fusion,
            threshold,
        )
        .await;
        let mut uds = Client::connect(&daemon.socket, Namespace::Global)
            .await
            .unwrap();
        eprintln!("latency_us cold {}", start.elapsed().as_micros());
        for (hits, degraded, reason) in
            recall_routes(&daemon, &mut uds, "weak", Default::default()).await
        {
            assert!(hits.is_empty() && !degraded);
            assert_eq!(reason, Some(AbstainReason::NoCandidates));
        }
        let id = seed_hit(&mut uds, "a cobalt lantern", 1.0).await;
        let mut expected_credits = 0;
        for (query, serve) in [("weak", weak), ("strong", strong), ("floor", fusion == Rrf)] {
            let routes = recall_routes(&daemon, &mut uds, query, Default::default()).await;
            for (path, (hits, degraded, reason)) in
                ["uds", "/recall", "/ops"].into_iter().zip(routes)
            {
                let ids = hits.iter().map(|hit| &hit.memory.id).collect::<Vec<_>>();
                eprintln!("{fusion:?} {threshold:?} {path} {query}: {ids:?} {reason:?}");
                assert!(!degraded);
                if serve {
                    assert_eq!(ids, [&id]);
                    assert!(reason.is_none());
                    let channels = &hits[0].channels;
                    assert!(channels.vector && !channels.fts && !channels.graph);
                    expected_credits += 1;
                } else if !hits.is_empty() || reason != Some(AbstainReason::BelowThreshold) {
                    failures.push(format!(
                        "{fusion:?} {threshold:?} {query} {path}: {ids:?} {reason:?}"
                    ));
                }
            }
        }
        if fusion == Rrf {
            let other = seed_hit(&mut uds, "orthogonal census", 1.0).await;
            for (hits, degraded, reason) in
                recall_routes(&daemon, &mut uds, "strong", Default::default()).await
            {
                assert!(!degraded && reason.is_none());
                assert_eq!(
                    hits.iter().map(|r| &r.memory.id).collect::<Vec<_>>(),
                    [&id, &other]
                );
                expected_credits += 1;
            }
        }
        drop(uds);
        daemon.shutdown().await;
        let db = SqliteStore::open(&daemon._dir.path().join("memory.db"), DIM).unwrap();
        let actual = db.get_memory(&id).unwrap().unwrap().access_count;
        if actual != expected_credits {
            failures.push(format!(
                "{fusion:?} {threshold:?}: {actual} credits instead of {expected_credits}"
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abstain_threshold_transport_serves_equality_and_lower_runner_up() {
    let mut daemon = RunningDaemon::configured(
        Some(HttpListenerConfig::default()),
        SharedEmbedder::new(CalibratedVectors),
        rb_engine::FusionMode::Linear,
        Some(0.5),
    )
    .await;
    let mut uds = Client::connect(&daemon.socket, Namespace::Global)
        .await
        .unwrap();
    let top = seed_hit(&mut uds, "a cobalt lantern", 1.0).await;
    let next = seed_hit(&mut uds, "a quiet stream", 0.8).await;
    // Age both rows until recency contributes zero: perfect vector + importance = 0.50.
    let db = daemon._dir.path().join("memory.db");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("UPDATE memories SET created_at = 1", [])
        .unwrap();
    for (hits, degraded, reason) in
        recall_routes(&daemon, &mut uds, "strong", Default::default()).await
    {
        assert!(!degraded && reason.is_none());
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].memory.id, top);
        assert_eq!(hits[1].memory.id, next);
        let bar = 0.5 * hits[0].memory.trust_class.score_multiplier();
        assert_eq!(hits[0].score, bar);
        assert!(hits[1].score < bar);
    }
    drop(uds);
    daemon.shutdown().await;
    let store = SqliteStore::open(&db, DIM).unwrap();
    for id in [top, next] {
        assert_eq!(store.get_memory(&id).unwrap().unwrap().access_count, 3);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recall_delivery_agrees_across_uds_and_http() {
    let mut daemon = RunningDaemon::configured(
        Some(HttpListenerConfig::default()),
        SharedEmbedder::new(CalibratedVectors),
        rb_engine::FusionMode::Linear,
        None,
    )
    .await;
    let mut uds = Client::connect(&daemon.socket, Namespace::Global)
        .await
        .unwrap();
    let dispute = recall_fixture::seed_dispute(&mut uds).await;
    for (query, expected_reason, expected_degraded) in recall_fixture::CASES {
        for (hits, degraded, reason) in
            recall_routes(&daemon, &mut uds, query, Default::default()).await
        {
            assert_eq!(degraded, expected_degraded, "{query}");
            assert_eq!(reason, expected_reason, "{query}");
            if expected_reason.is_some() {
                assert!(hits.is_empty(), "{query}: {hits:?}");
            } else {
                dispute.assert_hits(&hits, degraded);
            }
        }
    }
    drop(uds);
    daemon.shutdown().await;
    dispute.assert_credits(&daemon._dir, 6).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abstain_threshold_transport_opt_out_preserves_eligibility_and_labels() {
    let mut daemon = RunningDaemon::configured(
        Some(HttpListenerConfig::default()),
        SharedEmbedder::new(CalibratedVectors),
        rb_engine::FusionMode::Linear,
        Some(0.0),
    )
    .await;
    let mut uds = Client::connect(&daemon.socket, Namespace::Global)
        .await
        .unwrap();
    let id = seed_hit(&mut uds, "a cobalt lantern", 1.0).await;
    let low = seed_hit(&mut uds, "abandoned staircase", 0.0).await;
    let floor = seed_hit(&mut uds, "orthogonal census", 1.0).await;
    let dependency = seed_hit(&mut uds, "retired manual", 1.0).await;
    uds.link(
        id.clone(),
        floor.clone(),
        rb_types::LinkType::Contradicts,
        None,
    )
    .await
    .unwrap();
    uds.link(
        id.clone(),
        dependency.clone(),
        rb_types::LinkType::DerivedFrom,
        None,
    )
    .await
    .unwrap();
    uds.delete(dependency).await.unwrap();
    let mut req = remember_request("unattributed archive");
    if let Request::Remember { legacy_unknown, .. } = &mut req {
        *legacy_unknown = Some(true);
    }
    let Response::Remembered { id: legacy, .. } = uds.request(req).await.unwrap() else {
        panic!("legacy seed rejected");
    };
    let (status, body) = post_json(
        daemon.http_addr(),
        "/remember",
        &shortcut_body(&remember_request("hostile decoy")),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let Response::Remembered { id: http, .. } = serde_json::from_str(&body).unwrap() else {
        panic!("HTTP seed rejected: {body}");
    };
    let mut foreign = Client::connect(&daemon.socket, Namespace::Project("other".into()))
        .await
        .unwrap();
    let other = seed_hit(&mut foreign, "foreign decoy", 1.0).await;
    drop(foreign);
    let filter = rb_types::RecallFilter {
        types: vec![MemoryType::BugFix],
        ..Default::default()
    };
    for (hits, degraded, reason) in recall_routes(&daemon, &mut uds, "weak", filter).await {
        assert!(hits.is_empty() && !degraded);
        assert_eq!(reason, Some(AbstainReason::FilterExcluded));
    }
    for (hits, degraded, reason) in
        recall_routes(&daemon, &mut uds, "weak", Default::default()).await
    {
        assert!(!degraded && reason.is_none());
        assert_eq!(hits.len(), 1);
        let hit = &hits[0];
        assert_eq!(hit.memory.id, id);
        assert!(hit.memory.contested && hit.dependency_review);
        assert!(!hit.stale && hit.stale_reason.is_none());
        assert!(hit.channels.vector && !hit.channels.fts && !hit.channels.graph);
    }
    drop(uds);
    daemon.shutdown().await;
    let db = SqliteStore::open(&daemon._dir.path().join("memory.db"), DIM).unwrap();
    assert_eq!(db.get_memory(&id).unwrap().unwrap().access_count, 3);
    for excluded in [low, floor, legacy, http, other] {
        assert_eq!(db.get_memory(&excluded).unwrap().unwrap().access_count, 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abstain_threshold_degraded_gate() {
    for threshold in [None, Some(1.0)] {
        let mut daemon = RunningDaemon::configured(
            Some(HttpListenerConfig::default()),
            SharedEmbedder::new(CalibratedVectors),
            rb_engine::FusionMode::Linear,
            threshold,
        )
        .await;
        let mut uds = Client::connect(&daemon.socket, Namespace::Global)
            .await
            .unwrap();
        let id = seed_hit(&mut uds, "a cobalt lantern", 1.0).await;
        let routes = recall_routes(&daemon, &mut uds, "lantern", Default::default()).await;
        drop(uds);
        daemon.shutdown().await;
        let db = SqliteStore::open(&daemon._dir.path().join("memory.db"), DIM).unwrap();
        assert_eq!(
            db.get_memory(&id).unwrap().unwrap().access_count,
            if threshold.is_none() { 3 } else { 0 }
        );
        for (hits, degraded, reason) in routes {
            assert!(degraded);
            if threshold.is_none() {
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].memory.id, id);
                assert!(hits[0].channels.fts && !hits[0].channels.vector);
                assert!(reason.is_none());
            } else {
                assert!(hits.is_empty());
                assert_eq!(reason, Some(AbstainReason::DegradedBackend));
            }
        }
    }
}

/// PRD acceptance: `POST /recall` returns the same ranked results as the same
/// recall over UDS, and the generic `/ops` mirror agrees with the shortcut.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recall_audit_shortcut_and_ops_omit_unavailable_evidence() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let mut client = Client::connect(&daemon.socket, Namespace::Global)
        .await
        .unwrap();
    let query = "database checkpoint policy";
    let id = client
        .remember(
            query.into(),
            None,
            MemoryType::Insight,
            8,
            vec![],
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap();
    let db = daemon._dir.path().join("memory.db");
    let store = SqliteStore::open(&db, DIM).unwrap();
    let expected =
        serde_json::to_value(store.recall_snapshot(&Namespace::Global).unwrap()).unwrap();
    assert_eq!(expected["memories"], 1);
    for verified in [true, false] {
        if !verified {
            rusqlite::Connection::open(&db)
                .unwrap()
                .execute("DELETE FROM recall_revision", [])
                .unwrap();
        }
        for refused in [false, true] {
            let mut req = recall_request(query);
            if let Request::Recall { tags, .. } = &mut req {
                if refused {
                    tags.push("excluded".into());
                }
            }
            for (path, body) in [
                ("/recall", shortcut_body(&req)),
                ("/ops", op_json(&req).to_string()),
            ] {
                let (status, body) = post_json(addr, path, &body).await;
                assert_eq!(status, 200, "{body}");
                let data: serde_json::Value = serde_json::from_str(&body).unwrap();
                assert_eq!(data.get("snapshot"), verified.then_some(&expected));
                if refused {
                    assert_eq!(data["abstained"], "filter_excluded");
                    assert_eq!(data["results"], serde_json::json!([]));
                } else {
                    assert_eq!(data["results"][0]["memory"]["id"], id.to_string());
                    assert_eq!(data["results"][0]["channels"]["fts"], true);
                }
            }
        }
    }
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_recall_matches_uds_recall() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();

    let mut uds = Client::connect(&daemon.socket, Namespace::Global)
        .await
        .unwrap();
    for content in [
        "the daemon binds a unix socket with 0600 permissions",
        "sqlite-vec partitions vectors by namespace",
        "retention policy is opt-in and fail-closed",
    ] {
        uds.request(remember_request(content)).await.unwrap();
    }

    let recall = recall_request("unix socket permissions");
    let uds_resp = uds.request(recall.clone()).await.unwrap();
    let uds_ids: Vec<String> = match &uds_resp {
        Response::Recalled { results, .. } => {
            results.iter().map(|r| r.memory.id.to_string()).collect()
        }
        other => panic!("expected Recalled over UDS, got {other:?}"),
    };
    assert!(!uds_ids.is_empty(), "corpus must produce recall hits");

    // Shortcut endpoint.
    let (status, body) = post_json(addr, "/recall", &shortcut_body(&recall)).await;
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["result"], "Recalled");
    let http_ids: Vec<String> = parsed["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["memory"]["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(http_ids, uds_ids, "HTTP recall must rank exactly like UDS");

    // Generic /ops mirror carries the same tagged shape as the wire.
    let (status, ops_body) = post_json(addr, "/ops", &op_json(&recall).to_string()).await;
    assert_eq!(status, 200, "{ops_body}");
    let ops_parsed: serde_json::Value = serde_json::from_str(&ops_body).unwrap();
    let ops_ids: Vec<String> = ops_parsed["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["memory"]["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ops_ids, uds_ids, "/ops recall must rank exactly like UDS");

    daemon.stop().await;
}

/// The PRD-named REST surface round-trips: remember → get → context →
/// feedback, all over HTTP, serialized as the existing `Response` types.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_rest_surface_round_trips() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();

    // POST /remember
    let (status, body) = post_json(
        addr,
        "/remember",
        &shortcut_body(&remember_request("http surface stores a memory")),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["result"], "Remembered");
    let id = parsed["id"].as_str().unwrap().to_string();

    // GET /memories/:id
    let (status, body) = get(addr, &format!("/memories/{id}")).await;
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        parsed["memory"]["content"].as_str().unwrap(),
        "http surface stores a memory"
    );

    // GET /context
    let (status, body) = get(addr, "/context").await;
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["result"], "ContextResult");

    // GET /ping
    let (status, body) = get(addr, "/ping").await;
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["result"], "Pong");

    // POST /feedback
    let feedback = Request::Feedback {
        id: id.parse().unwrap(),
        kind: rb_types::FeedbackKind::Helpful,
    };
    let (status, body) = post_json(addr, "/feedback", &shortcut_body(&feedback)).await;
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["result"], "FeedbackRecorded");

    daemon.stop().await;
}

/// The namespace header scopes requests server-side exactly like the UDS
/// handshake namespace (namespace is organization, not auth — but scoping
/// must not leak across namespaces).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn namespace_header_scopes_http_requests() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let host = addr.to_string();

    let body = shortcut_body(&remember_request("namespaced memory over http"));
    let req = build_request(
        "POST",
        "/remember",
        Some(&host),
        &[
            ("Content-Type", "application/json"),
            ("x-rusty-brain-namespace", "project:alpha"),
        ],
        Some(&body),
    );
    let (status, remember_body) = raw_round_trip(addr, &req).await;
    assert_eq!(status, 200, "{remember_body}");

    // Same recall in another namespace: no hits.
    let recall_body = shortcut_body(&recall_request("namespaced memory"));
    let req = build_request(
        "POST",
        "/recall",
        Some(&host),
        &[
            ("Content-Type", "application/json"),
            ("x-rusty-brain-namespace", "project:beta"),
        ],
        Some(&recall_body),
    );
    let (status, body) = raw_round_trip(addr, &req).await;
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["results"].as_array().unwrap().len(), 0);

    // In the WRITING namespace the row exists — but recall over HTTP no
    // longer surfaces it (Vikunja #69): every HTTP write carries the `http`
    // channel tag, and untrusted-origin rows are quarantined out of recall.
    // Namespace scoping is still proven here by LIST (which keeps
    // quarantined rows visible, with their stamped channel).
    let req = build_request(
        "POST",
        "/recall",
        Some(&host),
        &[
            ("Content-Type", "application/json"),
            ("x-rusty-brain-namespace", "project:alpha"),
        ],
        Some(&recall_body),
    );
    let (status, body) = raw_round_trip(addr, &req).await;
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        parsed["results"].as_array().unwrap().len(),
        0,
        "an http-origin write is quarantined out of recall"
    );

    // Scoping is proven by GET (recall would prove nothing here: the row is
    // quarantined out of recall by design). Capture the id from the write.
    // NOTE: `body` is the recall response here; the write's id was captured
    // at the remember round-trip above (`remember_body`).
    let written: serde_json::Value = serde_json::from_str(&remember_body).unwrap();
    let id = written["id"]
        .as_str()
        .expect("remember returns the id")
        .to_string();
    let get_in = |id: String, ns: String| {
        let host = host.clone();
        async move {
            let req = build_request(
                "GET",
                &format!("/memories/{id}"),
                Some(&host),
                &[("x-rusty-brain-namespace", ns.as_str())],
                None,
            );
            raw_round_trip(addr, &req).await
        }
    };
    let (status, body) = get_in(id.clone(), "project:alpha".to_string()).await;
    assert_eq!(status, 200, "{body}");
    let got: serde_json::Value = serde_json::from_str(&body).unwrap();
    let memory = &got["memory"];
    assert_eq!(
        memory["origin_channel"], "Http",
        "the daemon stamped the http channel: {memory}"
    );
    let (status, body) = get_in(id, "project:beta".to_string()).await;
    assert_eq!(status, 200, "{body}");
    let got: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(
        got["memory"].is_null(),
        "the write is invisible from the other namespace: {got}"
    );
    daemon.stop().await;
}

/// An invalid namespace header fails closed with a 400, before any dispatch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_namespace_header_is_400() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let host = addr.to_string();
    let req = build_request(
        "GET",
        "/ping",
        Some(&host),
        &[("x-rusty-brain-namespace", "not/a/namespace")],
        None,
    );
    let (status, body) = raw_round_trip(addr, &req).await;
    assert_eq!(status, 400, "{body}");
    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// Admin gating (peer-cred equivalence)
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_ops_cannot_be_enabled_by_http_body_identity() {
    use serde_json::json;
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    for mut request in [
        json!({"op":"Decision","action":"get","choice_key":"db"}),
        json!({"op":"Decision","action":"impact","source_id":rb_types::MemoryId::new()}),
        json!({"op":"Decision","action":"write","choice_key":"db","content":"SQLite",
            "rationale":"offline","request_id":"http-1",
            "file":{"kind":"file","value":"a.rs","file_hash":"a".repeat(64)}}),
    ] {
        let (status, body) = post_json(addr, "/ops", &request.to_string()).await;
        assert_eq!(status, 403, "{body}");
        assert!(body.contains("permission_denied"));
        request["identity"] = json!({"source":"cli"});
        let (status, body) = post_json(addr, "/ops", &request.to_string()).await;
        assert_eq!(status, 400, "{body}");
        assert!(!body.contains("SQLite"));
    }
    daemon.stop().await;
}

/// SECURITY: TCP loopback provides no kernel-verified peer credential, so an
/// HTTP connection is NEVER admin (fail closed, W2.6 semantics: unreadable
/// peer credentials are non-admin). Every admin op is denied over HTTP even
/// though the same user would be allowed over UDS.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admin_ops_over_http_are_denied() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();

    let admin_ops: Vec<serde_json::Value> = vec![
        serde_json::json!({"op": "Scrub"}),
        serde_json::json!({"op": "Reembed", "limit": 10}),
        serde_json::json!({"op": "RunJob", "job": "consolidation"}),
        serde_json::json!({
            "op": "NamespaceRename",
            "old": {"Project": "a"},
            "new": {"Project": "b"},
        }),
        // Hard-EXECUTE forget is admin-gated like Scrub.
        serde_json::json!({
            "op": "Forget",
            "policy": {
                "enabled": true,
                "max_age_days": 30,
                "archive_after_days": null,
                "importance_floor": 6,
                "protected_tags": [],
                "batch_limit": 100,
            },
            "mode": "hard",
            "dry_run": false,
        }),
    ];
    for op in admin_ops {
        let (status, body) = post_json(addr, "/ops", &op.to_string()).await;
        assert_eq!(status, 403, "admin op {op} must be denied: {body}");
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["result"], "Error");
        assert_eq!(parsed["kind"], "permission_denied", "{body}");
    }

    // Sanity: the SAME admin op over UDS (same uid as the daemon) succeeds —
    // HTTP is strictly more gated, not differently gated.
    let mut uds = Client::connect(&daemon.socket, Namespace::Global)
        .await
        .unwrap();
    let resp = uds.request(Request::Scrub).await.unwrap();
    assert!(
        !matches!(&resp, Response::Error { kind, .. } if kind == "permission_denied"),
        "same-uid UDS admin op must not be permission-denied: {resp:?}"
    );

    daemon.stop().await;
}

/// Subscribe is a streaming op that cannot follow request/response over
/// HTTP v1: reject it cleanly instead of hanging the connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn subscribe_over_http_is_rejected() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let (status, body) = post_json(addr, "/ops", "{\"op\":\"Subscribe\"}").await;
    assert_eq!(status, 400, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["kind"], "invalid_argument", "{body}");
    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// Fail-closed request hygiene
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malformed_json_body_is_400() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let (status, body) = post_json(addr, "/recall", "{not json").await;
    assert_eq!(status, 400, "{body}");
    daemon.stop().await;
}

/// SECURITY: bodies over the wire-frame bound (1 MiB, the UDS
/// `MAX_FRAME_BYTES` parity) are refused up front from the declared length —
/// no buffering, no partial processing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_body_is_413() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let host = addr.to_string();

    // Declared oversized length: the server must answer without waiting for
    // the (never-sent) body.
    let mut req = format!("POST /recall HTTP/1.1\r\nHost: {host}\r\n");
    req.push_str("x-rusty-brain-namespace: global\r\n");
    req.push_str("Content-Type: application/json\r\n");
    req.push_str("Connection: close\r\n");
    req.push_str(&format!("Content-Length: {}\r\n\r\n", 2 * 1024 * 1024));
    let (status, body) = raw_round_trip(addr, req.as_bytes()).await;
    assert_eq!(status, 413, "{body}");

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_method_is_405() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let (status, _) = get(addr, "/recall").await;
    assert_eq!(status, 405);
    let (status, _) = post_json(addr, "/context", "{}").await;
    assert_eq!(status, 405);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_path_is_404() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let (status, _) = get(addr, "/admin").await;
    assert_eq!(status, 404);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn get_memory_with_invalid_id_is_400() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let (status, _) = get(addr, "/memories/not-a-uuid").await;
    assert_eq!(status, 400);
    daemon.stop().await;
}

/// SECURITY: POST bodies must declare `application/json`. A browser can fire
/// a cross-site "simple request" (text/plain form POST) at loopback without
/// any preflight; requiring the JSON content type forces a CORS preflight,
/// which fails because the listener never sends CORS headers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn post_without_json_content_type_is_415() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let host = addr.to_string();
    let body = shortcut_body(&recall_request("q"));
    let req = build_request(
        "POST",
        "/recall",
        Some(&host),
        &[("Content-Type", "text/plain"), NS_HEADER],
        Some(&body),
    );
    let (status, resp_body) = raw_round_trip(addr, &req).await;
    assert_eq!(status, 415, "{resp_body}");

    // charset parameters on the JSON type are fine.
    let req = build_request(
        "POST",
        "/recall",
        Some(&host),
        &[
            ("Content-Type", "application/json; charset=utf-8"),
            NS_HEADER,
        ],
        Some(&body),
    );
    let (status, resp_body) = raw_round_trip(addr, &req).await;
    assert_eq!(status, 200, "{resp_body}");

    daemon.stop().await;
}

/// SECURITY (DNS-rebinding defense): the Host header must name a loopback
/// literal. A hostile page at `evil.example` whose DNS re-resolves to
/// 127.0.0.1 makes the browser send `Host: evil.example` — refuse it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn foreign_or_missing_host_is_rejected() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();

    for host in [
        "evil.example.com",
        "evil.example.com:80",
        "127.0.0.1.evil.example",
    ] {
        let req = build_request("GET", "/ping", Some(host), &[], None);
        let (status, body) = raw_round_trip(addr, &req).await;
        assert_eq!(status, 403, "Host {host} must be refused: {body}");
    }

    // Loopback spellings are accepted.
    for host in [
        addr.to_string(),
        "127.0.0.1".to_string(),
        format!("localhost:{}", addr.port()),
        "localhost".to_string(),
    ] {
        let req = build_request("GET", "/ping", Some(&host), &[NS_HEADER], None);
        let (status, body) = raw_round_trip(addr, &req).await;
        assert_eq!(status, 200, "Host {host} must be accepted: {body}");
    }

    // No Host at all on HTTP/1.1: refused (never processed).
    let req = build_request("GET", "/ping", None, &[], None);
    let (status, _) = raw_round_trip(addr, &req).await;
    assert!(
        status == 400 || status == 403,
        "missing Host must be refused, got {status}"
    );

    daemon.stop().await;
}

/// SECURITY (no-cors blind-trigger defense, CodeRabbit PR #62): browsers
/// OMIT the Origin header on cross-origin no-cors GETs (img/link tags,
/// `fetch(..., {mode: "no-cors"})`), and Host on such a request names the
/// target itself — so the Host and Origin gates alone cannot see them, and a
/// hostile page could blind-trigger GET routes (skewing `access_count` /
/// recall stats, which `Get`/`Recall` record). Every route therefore
/// REQUIRES the custom `x-rusty-brain-namespace` header: a non-simple header
/// forces ANY browser-initiated cross-origin request into a CORS preflight,
/// which always fails because the listener never emits CORS headers. An
/// absent header is a 400 naming the header, before routing or dispatch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_routes_require_the_custom_namespace_header() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let host = addr.to_string();

    // Header-absent GET on every GET route: refused 400, naming the header.
    for path in [
        "/ping".to_string(),
        "/context".to_string(),
        format!("/memories/{}", rb_types::MemoryId::new()),
    ] {
        let req = build_request("GET", &path, Some(&host), &[], None);
        let (status, body) = raw_round_trip(addr, &req).await;
        assert_eq!(status, 400, "{path} without the header must be 400: {body}");
        assert!(
            body.contains("x-rusty-brain-namespace"),
            "{path}: the 400 must name the required header: {body}"
        );
    }

    // Header-absent POST: refused the same way.
    let body_json = shortcut_body(&recall_request("q"));
    let req = build_request(
        "POST",
        "/recall",
        Some(&host),
        &[("Content-Type", "application/json")],
        Some(&body_json),
    );
    let (status, body) = raw_round_trip(addr, &req).await;
    assert_eq!(status, 400, "POST without the header must be 400: {body}");
    assert!(body.contains("x-rusty-brain-namespace"), "{body}");

    // Header-present: the same routes serve normally.
    let (status, body) = get(addr, "/ping").await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = get(addr, "/context").await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = post_json(addr, "/recall", &body_json).await;
    assert_eq!(status, 200, "{body}");

    daemon.stop().await;
}

/// SECURITY (request-smuggling hygiene, RFC 7230 §5.4): a request with more
/// than one Host header field is refused 400 — even when the values agree —
/// so no downstream component can ever disagree about which one applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_host_headers_are_rejected() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let host = addr.to_string();

    // Differing duplicates: the classic smuggling shape.
    let req = format!(
        "GET /ping HTTP/1.1\r\nHost: {host}\r\nHost: evil.example.com\r\nConnection: close\r\n\r\n"
    );
    let (status, body) = raw_round_trip(addr, req.as_bytes()).await;
    assert_eq!(status, 400, "differing duplicate Hosts must be 400: {body}");

    // Equal duplicates are ALSO refused (RFC 7230 §5.4 is unconditional).
    let req =
        format!("GET /ping HTTP/1.1\r\nHost: {host}\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    let (status, body) = raw_round_trip(addr, req.as_bytes()).await;
    assert_eq!(status, 400, "equal duplicate Hosts must be 400: {body}");

    daemon.stop().await;
}

/// SECURITY: an absolute-form request-target carries its own authority; when
/// a Host header is ALSO present the two must agree, otherwise the request
/// is refused 400 before any processing — a mismatched pair must never be
/// resolved by silently preferring one of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn absolute_uri_and_host_mismatch_is_rejected() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let host = addr.to_string();

    // Loopback authority in the request line, foreign Host header.
    let req = format!(
        "GET http://{host}/ping HTTP/1.1\r\nHost: evil.example.com\r\nConnection: close\r\n\r\n"
    );
    let (status, body) = raw_round_trip(addr, req.as_bytes()).await;
    assert_eq!(status, 400, "mismatched authority/Host must be 400: {body}");

    // Foreign authority in the request line, loopback Host header — the
    // mismatch is refused without ever trusting either value.
    let req = format!(
        "GET http://evil.example.com/ping HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    );
    let (status, body) = raw_round_trip(addr, req.as_bytes()).await;
    assert_eq!(status, 400, "mismatched authority/Host must be 400: {body}");

    // A MATCHING absolute-form pair is legitimate and passes.
    let req = format!(
        "GET http://{host}/ping HTTP/1.1\r\nHost: {host}\r\n\
         x-rusty-brain-namespace: global\r\nConnection: close\r\n\r\n"
    );
    let (status, body) = raw_round_trip(addr, req.as_bytes()).await;
    assert_eq!(status, 200, "matching authority/Host must pass: {body}");

    daemon.stop().await;
}

/// SECURITY (browser-origin defense): a request carrying a non-loopback
/// Origin header is a cross-origin browser request — refuse it. Requests
/// without Origin (curl, scripts, native clients) and same-origin loopback
/// requests pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn foreign_origin_is_rejected() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let host = addr.to_string();

    for origin in ["https://evil.example", "http://evil.example:8080", "null"] {
        let req = build_request("GET", "/ping", Some(&host), &[("Origin", origin)], None);
        let (status, body) = raw_round_trip(addr, &req).await;
        assert_eq!(status, 403, "Origin {origin} must be refused: {body}");
    }

    let loopback_origin = format!("http://{host}");
    let req = build_request(
        "GET",
        "/ping",
        Some(&host),
        &[("Origin", &loopback_origin), NS_HEADER],
        None,
    );
    let (status, body) = raw_round_trip(addr, &req).await;
    assert_eq!(status, 200, "loopback Origin must pass: {body}");

    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// Resource bounds and lifecycle
// ---------------------------------------------------------------------------

/// SECURITY (slowloris defense): a connection that never finishes sending its
/// request headers is closed at the header-read deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stalled_connection_is_closed_at_header_deadline() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig {
        bind: loopback_ephemeral(),
        header_read_timeout: Some(Duration::from_millis(200)),
        ..Default::default()
    }))
    .await;
    let addr = daemon.http_addr();

    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(b"GET /ping HTT").await.unwrap(); // stall mid-request-line
    let mut buf = Vec::new();
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut buf))
        .await
        .expect("stalled connection must be closed by the header deadline")
        .unwrap_or(0);
    // Either a 408 response or a bare close is acceptable; hanging is not.
    let _ = n;
    daemon.stop().await;
}

/// SECURITY (slowloris-on-body defense): a client that completes its headers
/// with an under-cap Content-Length and then TRICKLES the body is cut off at
/// the overall request deadline with a 503 — the header deadline alone does
/// not cover this phase. The UDS path is unaffected throughout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trickled_body_is_closed_at_request_deadline() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig {
        bind: loopback_ephemeral(),
        request_timeout: Some(Duration::from_millis(300)),
        ..Default::default()
    }))
    .await;
    let addr = daemon.http_addr();
    let host = addr.to_string();

    let mut stream = TcpStream::connect(addr).await.unwrap();
    // Complete headers, body cap respected on paper — then stall mid-body.
    let head = format!(
        "POST /recall HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n\
         x-rusty-brain-namespace: global\r\nConnection: close\r\nContent-Length: 1000\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(b"{\"query\":").await.unwrap(); // 9 of 1000 bytes, then silence

    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut buf))
        .await
        .expect("trickled body must be cut off at the request deadline")
        .unwrap_or(0);
    let text = String::from_utf8_lossy(&buf);
    assert!(
        text.starts_with("HTTP/1.1 503"),
        "expected a 503 at the request deadline, got {text:?}"
    );

    // The stalled HTTP request never touched the UDS path.
    let mut uds = Client::connect(&daemon.socket, Namespace::Global)
        .await
        .unwrap();
    uds.ping().await.unwrap();

    daemon.stop().await;
}

/// A 405 names the method the path actually supports — per path, not a
/// blanket list (Copilot review, PR #62).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn method_not_allowed_names_the_paths_allowed_method() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let host = addr.to_string();

    // GET-only paths report Allow: GET.
    for path in [
        "/context",
        &format!("/memories/{}", rb_types::MemoryId::new()),
    ] {
        let req = build_request(
            "POST",
            path,
            Some(&host),
            &[("Content-Type", "application/json"), NS_HEADER],
            Some("{}"),
        );
        let (status, head, body) = raw_round_trip_full(addr, &req).await;
        assert_eq!(status, 405, "{path}: {body}");
        assert!(
            head.lines().any(|l| l.trim() == "allow: get"),
            "{path} must advertise exactly Allow: GET, got head {head:?}"
        );
    }

    // POST-only paths report Allow: POST.
    for path in ["/recall", "/ops"] {
        let req = build_request("GET", path, Some(&host), &[NS_HEADER], None);
        let (status, head, body) = raw_round_trip_full(addr, &req).await;
        assert_eq!(status, 405, "{path}: {body}");
        assert!(
            head.lines().any(|l| l.trim() == "allow: post"),
            "{path} must advertise exactly Allow: POST, got head {head:?}"
        );
    }

    daemon.stop().await;
}

/// SECURITY (connection bound): concurrent HTTP connections are capped by a
/// dedicated semaphore so the HTTP path cannot starve the UDS path. Excess
/// connections are closed immediately, and the UDS path stays live.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn excess_http_connections_are_dropped_and_uds_stays_live() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig {
        bind: loopback_ephemeral(),
        max_connections: Some(2),
        ..Default::default()
    }))
    .await;
    let addr = daemon.http_addr();

    // Two held-open connections consume both permits.
    let held1 = TcpStream::connect(addr).await.unwrap();
    let held2 = TcpStream::connect(addr).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    // The third is closed without service.
    let mut third = TcpStream::connect(addr).await.unwrap();
    let mut buf = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), third.read_to_end(&mut buf)).await;
    assert!(
        matches!(read, Ok(Ok(0))),
        "over-cap connection must be closed empty, got {read:?} / {buf:?}"
    );

    // The UDS path is unaffected by HTTP saturation.
    let mut uds = Client::connect(&daemon.socket, Namespace::Global)
        .await
        .unwrap();
    uds.ping().await.unwrap();

    drop(held1);
    drop(held2);
    daemon.stop().await;
}

/// Graceful shutdown covers the HTTP listener: after shutdown resolves, the
/// port no longer accepts connections.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn graceful_shutdown_covers_http_listener() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();

    // Serves before shutdown.
    let (status, _) = get(addr, "/ping").await;
    assert_eq!(status, 200);

    daemon.stop().await;

    // Refused (or immediately closed) after shutdown.
    match TcpStream::connect(addr).await {
        Err(_) => {}
        Ok(mut stream) => {
            let mut buf = Vec::new();
            let n = tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut buf))
                .await
                .expect("post-shutdown connection must not be serviced")
                .unwrap_or(0);
            assert_eq!(n, 0, "post-shutdown connection must be closed empty");
        }
    }
}

/// PR #89 review: a review MERGE must refuse a quarantined member. The
/// merged row is composed fresh under the resolver's channel, so merging a
/// quarantined (HTTP-origin) row would move its untrusted-origin content
/// into a clean row without the user ever seeing a `[quarantined]` marker —
/// quarantine is demotion, never laundering.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_merge_refuses_a_quarantined_member() {
    let daemon = RunningDaemon::start(Some(HttpListenerConfig::default())).await;
    let addr = daemon.http_addr();
    let ns = Namespace::Project("merge-quarantine".to_string());
    let host = addr.to_string();

    // HTTP write (stamped Http → quarantined) + identical UDS write (cli).
    let body = shortcut_body(&remember_request("quarantine merge refusal identical fact"));
    let req = build_request(
        "POST",
        "/remember",
        Some(&host),
        &[
            ("Content-Type", "application/json"),
            ("x-rusty-brain-namespace", "project:merge-quarantine"),
        ],
        Some(&body),
    );
    let (status, remember_body) = raw_round_trip(addr, &req).await;
    assert_eq!(status, 200, "{remember_body}");
    let http_id: rb_types::MemoryId = serde_json::from_str(&remember_body)
        .ok()
        .and_then(|v: serde_json::Value| v["id"].as_str().map(|s| s.parse().unwrap()))
        .expect("id");

    let mut uds = Client::connect(&daemon.socket, ns).await.unwrap();
    let cli_id = uds
        .remember(
            "quarantine merge refusal identical fact".to_string(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            Some(1.0),
        )
        .await
        .unwrap();

    // The merge of the near-dup pair is REFUSED, naming the quarantine.
    let err = uds
        .resolve_review_item(
            rb_types::ReviewReason::NearDuplicate,
            vec![http_id.clone(), cli_id.clone()],
            rb_types::ReviewAction::Merge,
            None,
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("quarantined"),
        "must name the refusal reason: {err}"
    );
    // Both members untouched: no supersession, nothing archived.
    for id in [&http_id, &cli_id] {
        let m = uds.get((*id).clone()).await.unwrap().unwrap();
        assert!(m.archived_at.is_none() && m.superseded_by.is_none());
    }

    daemon.stop().await;
}

/// PR #89 review: a merged row's trust class is the WEAKEST member's — a
/// merge must never promote an agent-attested near-duplicate onto a
/// human-confirmed row's class (the ladder's no-self-promotion rule).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_merge_keeps_the_weakest_member_trust_class() {
    let daemon = RunningDaemon::start(None).await;
    let ns = Namespace::Project("merge-trust".to_string());
    // Identify as the cli surface: evidence is only accepted from a
    // channel that can substantiate it (HumanConfirmed ← cli).
    let mut client = Client::connect_with_identity(
        &daemon.socket,
        ns,
        Some(rb_proto::ClientIdentity {
            source: Some("cli".to_string()),
            ..Default::default()
        }),
    )
    .await
    .unwrap();

    // Identical contents: one plain (agent_attested — the cli channel's
    // honest context default), one with human confirmation evidence.
    let plain = client
        .remember(
            "merge trust floor identical fact".to_string(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            Some(1.0),
        )
        .await
        .unwrap();
    let confirmed = client
        .remember_anchored(
            "merge trust floor identical fact".to_string(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            Some(1.0),
            vec![],
            None,
            Some(rb_types::CaptureEvidence::HumanConfirmed { by: None }),
        )
        .await
        .unwrap();
    let confirmed_row = client.get(confirmed.clone()).await.unwrap().unwrap();
    assert_eq!(
        confirmed_row.trust_class,
        rb_types::TrustClass::HumanConfirmed,
        "fixture: the cli channel accepts human-confirmed evidence"
    );

    let resolution = client
        .resolve_review_item(
            rb_types::ReviewReason::NearDuplicate,
            vec![confirmed.clone(), plain],
            rb_types::ReviewAction::Merge,
            None,
        )
        .await
        .unwrap();
    let merged = resolution.merged_into.expect("merged");
    let row = client.get(merged).await.unwrap().unwrap();
    assert_eq!(
        row.trust_class,
        rb_types::TrustClass::AgentAttested,
        "the merged body is only as backed as its weakest member: {:?}",
        row.trust_class
    );

    daemon.stop().await;
}
