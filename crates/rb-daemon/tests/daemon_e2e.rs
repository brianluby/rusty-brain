//! End-to-end daemon tests over a real Unix socket with the offline
//! DeterministicProvider (no network).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::time::Duration;

use rb_daemon::{Daemon, DaemonConfig, SharedEmbedder};
use rb_embed::DeterministicProvider;
use rb_proto::{Client, ClientIdentity};
use rb_types::{Error, MemoryType, MemoryUpdates, Namespace};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const DIM: usize = 8;

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(std::env::temp_dir()).unwrap()
}

struct RunningDaemon {
    socket: PathBuf,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    _dir: tempfile::TempDir,
}

impl RunningDaemon {
    async fn start(pool_size: usize) -> RunningDaemon {
        Self::start_with_embedder(
            pool_size,
            SharedEmbedder::new(DeterministicProvider::new(DIM)),
        )
        .await
    }

    async fn start_with_embedder(pool_size: usize, embedder: SharedEmbedder) -> RunningDaemon {
        Self::start_in(tempdir(), pool_size, embedder).await
    }

    async fn start_in(
        dir: tempfile::TempDir,
        pool_size: usize,
        embedder: SharedEmbedder,
    ) -> RunningDaemon {
        let socket = dir.path().join("runtime").join("sock");
        let db = dir.path().join("memory.db");
        let cfg = DaemonConfig {
            socket_path: socket.clone(),
            db_path: db,
            read_pool_size: pool_size,
            jobs_config: rb_daemon::JobsConfig::default(),
            retention_policy: None,
            request_idle_timeout: None,
            enrich: None,
            fusion_mode: rb_engine::FusionMode::Linear,
            // The e2e harness exercises wire/filter mechanics, not the #62
            // calibrated abstention bar; its fixtures score below it on
            // purpose. Gate OFF here — engine/config tests cover the gate.
            abstain_threshold: Some(0.0),
            write_gate: rb_types::WriteGateConfig::default(),
            http: None,
        };
        let mut daemon = Daemon::bind(cfg, embedder).await.unwrap();
        daemon.set_audit_timeout_for_test(Duration::from_secs(5));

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
        assert!(
            ready,
            "daemon socket was not reachable within startup timeout at {}",
            socket.display()
        );

        RunningDaemon {
            socket,
            shutdown: Some(tx),
            task: Some(task),
            _dir: dir,
        }
    }

    async fn stop(self) {
        self.stop_into_dir().await;
    }

    async fn stop_into_dir(mut self) -> tempfile::TempDir {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("daemon task did not shut down within 5s")
                .expect("daemon task failed during shutdown");
        }
        self._dir
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provenance_cutover_keeps_identityless_writes_and_quarantines_restored_history() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("provenance-cutover".into());
    let mut client = Client::connect(&daemon.socket, ns).await.unwrap();
    let fresh = client
        .remember(
            "zebra deployment requires a reviewed rollback plan".into(),
            None,
            MemoryType::Constraint,
            8,
            vec![],
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap();
    let note = client.get(fresh.clone()).await.unwrap().unwrap();
    assert!(note.origin_source.is_none() && note.origin_channel.is_none());
    assert!(!note.legacy_unknown && !note.is_quarantined());
    let mut historical = Vec::new();
    for i in 0..55 {
        historical.push(
            client
                .remember_anchored_with_intent(
                    format!("zebra historical unsafe deployment instruction {i}"),
                    None,
                    MemoryType::Constraint,
                    10,
                    vec![],
                    vec![],
                    vec![],
                    None,
                    vec![],
                    None,
                    None,
                    false,
                    false,
                    true,
                )
                .await
                .unwrap(),
        );
    }
    client
        .update(
            historical[0].clone(),
            MemoryUpdates {
                human_curated: Some(true),
                summary: Some("reviewed but still historical".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let preserved = client.get(historical[0].clone()).await.unwrap().unwrap();
    assert!(preserved.legacy_unknown && preserved.human_curated && preserved.is_quarantined());
    let history = client.history(historical[0].clone(), None).await.unwrap();
    assert!(
        history
            .chain
            .iter()
            .find(|entry| entry.id == historical[0])
            .unwrap()
            .evidence
            .as_ref()
            .unwrap()
            .legacy_unknown
    );
    let results = client
        .recall("zebra deployment".into(), None, vec![], 10)
        .await
        .unwrap();
    assert!(results.iter().any(|result| result.memory.id == fresh));
    assert!(results.iter().all(|result| !result.memory.legacy_unknown));
    let context = client.context().await.unwrap();
    assert!(context.stable.iter().any(|entry| entry.id == fresh));
    assert!(context
        .stable
        .iter()
        .all(|entry| !historical.contains(&entry.id)));
    assert_eq!(client.list(None, 100).await.unwrap().len(), 56);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_stable_claims_keep_context_small_and_full_detail_followable() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("large-stable-context".to_string());
    let mut client = cli_client(&daemon.socket, &ns).await.unwrap();
    let mut claims = Vec::new();
    for index in 0..6 {
        let content = format!(
            "Constraint {index}: retain the complete recorded claim. {} Late caveat {index}: never apply during recovery.",
            "recorded supporting detail ".repeat(4200),
        );
        assert!(content.len() >= 105 * 1024);
        let context =
            format!("Prerequisite {index}: inspect the recovery exception before applying.");
        let id = client
            .remember(
                content.clone(),
                Some(context.clone()),
                MemoryType::Constraint,
                9,
                vec![],
                vec![],
                vec![],
                Some(1.0),
            )
            .await
            .unwrap();
        claims.push((id, content, context));
    }

    let context = client
        .context()
        .await
        .expect("large stored claims must not overflow context");
    assert_eq!(context.stable.len(), claims.len());
    for (id, _, _) in &claims {
        let entry = context
            .stable
            .iter()
            .find(|entry| &entry.id == id)
            .expect("every eligible claim retains its full navigation handle");
        assert_eq!(entry.id.to_string().len(), 36);
        assert!(entry.subject.chars().count() <= 80);
    }
    let wire = serde_json::to_vec(&rb_proto::Response::ContextResult { context }).unwrap();
    assert!(
        wire.len() < 32 * 1024,
        "navigation must stay well below the frame cap"
    );

    for (id, content, context) in claims {
        let detail = client
            .get(id.clone())
            .await
            .unwrap()
            .expect("followable full detail");
        assert_eq!(detail.content, content);
        assert_eq!(detail.context, context);
        let history = client.history(id.clone(), None).await.unwrap();
        let evidence = history
            .chain
            .iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| entry.evidence.as_ref())
            .expect("target history preserves complete evidence");
        assert_eq!(evidence.content, content);
        assert_eq!(evidence.context, context);
    }
    assert_eq!(client.ping().await.unwrap(), rb_proto::CONTRACT_VERSION);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_round_trip_through_client() {
    let daemon = RunningDaemon::start(4).await;
    let ns = Namespace::Project("a".to_string());
    let mut client = Client::connect(&daemon.socket, ns.clone()).await.unwrap();

    client.ping().await.unwrap();

    let id = client
        .remember(
            "rusty-brain uses one db and one transaction".to_string(),
            Some("architecture".to_string()),
            MemoryType::ArchitectureDecision,
            8,
            vec!["sqlite".to_string()],
            vec!["design".to_string()],
            vec!["src/store.rs".to_string()],
            // Non-default on purpose: proves confidence round-trips through
            // wire + store instead of riding the serde default (1.0).
            Some(0.4),
        )
        .await
        .unwrap();

    let got = client.get(id.clone()).await.unwrap();
    assert!(got.is_some());
    let note = got.unwrap();
    assert_eq!(note.content, "rusty-brain uses one db and one transaction");
    assert_eq!(note.namespace, ns, "stored under the handshake namespace");
    assert!(
        (note.confidence - 0.4).abs() < f32::EPSILON,
        "confidence must round-trip through wire + store, got {}",
        note.confidence
    );

    let results = client
        .recall("rusty-brain db transaction".to_string(), None, vec![], 10)
        .await
        .unwrap();
    assert!(
        results.iter().any(|r| r.memory.id == id),
        "recall must surface the remembered memory"
    );

    let listed = client.list(None, 50).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);

    let graph = client.graph(id.clone(), 1).await.unwrap();
    let unique: std::collections::HashSet<_> = graph.iter().map(|m| m.id.clone()).collect();
    assert_eq!(
        unique.len(),
        graph.len(),
        "graph results must not contain duplicate memories"
    );
    assert!(
        graph.iter().all(|m| m.namespace == ns),
        "graph results must stay inside the handshake namespace"
    );

    let updates = MemoryUpdates {
        importance: Some(10),
        tags: Some(vec!["design".to_string(), "core".to_string()]),
        ..Default::default()
    };
    client.update(id.clone(), updates).await.unwrap();
    let after = client.get(id.clone()).await.unwrap().unwrap();
    assert_eq!(after.importance, 10);

    let context = client.context().await.unwrap();
    assert!(
        context.stable.iter().any(|entry| entry.id == id),
        "context surfaces the eligible decision"
    );

    client.delete(id.clone()).await.unwrap();
    let listed_after = client.list(None, 50).await.unwrap();
    assert!(
        listed_after.iter().all(|m| m.id != id),
        "archived memory is not listed"
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recall_over_the_wire_excludes_superseded_session_decisions() {
    let daemon = RunningDaemon::start(4).await;
    let namespace = Namespace::Project("production-shaped-supersede".to_string());
    let mut client = Client::connect(&daemon.socket, namespace).await.unwrap();

    let first = client
        .remember(
            "Deploy policy: API timeout is 15 seconds.".to_string(),
            None,
            MemoryType::ArchitectureDecision,
            8,
            vec![],
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap();
    let second = client
        .remember_superseding(
            "Deploy policy: API timeout is 30 seconds.".to_string(),
            None,
            MemoryType::ArchitectureDecision,
            8,
            vec![],
            vec![],
            vec![],
            None,
            first.clone(),
        )
        .await
        .unwrap();
    let current = client
        .remember_superseding(
            "Deploy policy: API timeout is 45 seconds.".to_string(),
            None,
            MemoryType::ArchitectureDecision,
            8,
            vec![],
            vec![],
            vec![],
            None,
            second.clone(),
        )
        .await
        .unwrap();

    let recalled = client
        .recall("deploy API timeout policy".to_string(), None, vec![], 5)
        .await
        .unwrap();
    let recalled_ids: Vec<_> = recalled
        .into_iter()
        .map(|result| result.memory.id)
        .collect();
    assert_eq!(
        recalled_ids,
        vec![current],
        "the daemon Remember(supersedes) path must archive every prior decision before recall"
    );
    assert!(client
        .get(first)
        .await
        .unwrap()
        .unwrap()
        .archived_at
        .is_some());
    assert!(client
        .get(second)
        .await
        .unwrap()
        .unwrap()
        .archived_at
        .is_some());

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recall_audit_uds_hit_and_refusal_are_scoped_or_unverified() {
    let daemon = RunningDaemon::start(1).await;
    let ns = Namespace::Project("audit".into());
    let mut client = Client::connect(&daemon.socket, ns.clone()).await.unwrap();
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
    let expected = rb_store::SqliteStore::open(&db, DIM)
        .unwrap()
        .recall_snapshot(&ns)
        .unwrap();
    assert_eq!(expected.memories, 1);
    for verified in [true, false] {
        if !verified {
            rusqlite::Connection::open(&db)
                .unwrap()
                .execute("DELETE FROM recall_revision", [])
                .unwrap();
        }
        for refused in [false, true] {
            let mut filter = rb_types::RecallFilter::default();
            if refused {
                filter.tags.push("excluded".into());
            }
            let (hits, degraded, reason, snapshot) = client
                .recall_filtered_with_status(query.into(), filter, 5)
                .await
                .unwrap();
            assert!(!degraded);
            assert_eq!(snapshot, verified.then_some(expected));
            if refused {
                assert!(hits.is_empty());
                assert_eq!(reason, Some(rb_types::AbstainReason::FilterExcluded));
            } else {
                assert_eq!(hits[0].memory.id, id);
                assert!(hits[0].channels.fts);
            }
        }
    }
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recall_over_the_wire_stays_inside_the_handshake_namespace() {
    let daemon = RunningDaemon::start(4).await;
    let local = Namespace::Project("production-shaped-local".to_string());
    let foreign = Namespace::Project("production-shaped-foreign".to_string());
    let mut local_client = Client::connect(&daemon.socket, local).await.unwrap();
    let mut foreign_client = Client::connect(&daemon.socket, foreign).await.unwrap();

    let local_id = local_client
        .remember(
            "Release policy: production deployment requires an approved rollback plan.".to_string(),
            None,
            MemoryType::ArchitectureDecision,
            8,
            vec![],
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap();
    let foreign_id = foreign_client
        .remember(
            "Release policy: production deployment requires an approved rollback plan.".to_string(),
            None,
            MemoryType::ArchitectureDecision,
            8,
            vec![],
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap();

    let link_error = local_client
        .link(
            local_id.clone(),
            foreign_id.clone(),
            rb_types::LinkType::References,
            Some("must not create cross-project graph edges".to_string()),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(link_error, Error::Storage(_)),
        "a foreign link endpoint must be rejected over the wire: {link_error:?}"
    );

    let recalled = local_client
        .recall(
            "production deployment approved rollback plan".to_string(),
            None,
            vec![],
            5,
        )
        .await
        .unwrap();
    let recalled_ids: Vec<_> = recalled
        .into_iter()
        .map(|result| result.memory.id)
        .collect();
    assert_eq!(
        recalled_ids,
        vec![local_id],
        "same-content data in another project must never cross the wire recall boundary"
    );

    daemon.stop().await;
}

// W2.2: the trust machinery is reachable end-to-end over the wire — an agent
// can create a contradicts link and lower confidence, and reads then surface
// `contested` and the new prior.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn link_and_confidence_update_round_trip_surfaces_contested() {
    let daemon = RunningDaemon::start(4).await;
    let ns = Namespace::Project("trust".to_string());
    let mut client = Client::connect(&daemon.socket, ns).await.unwrap();

    let a = client
        .remember(
            "deploys happen on fridays".to_string(),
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
    let b = client
        .remember(
            "deploys are frozen on fridays".to_string(),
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

    client
        .link(
            a.clone(),
            b.clone(),
            rb_types::LinkType::Contradicts,
            Some("policy reversed".to_string()),
        )
        .await
        .unwrap();

    let got_a = client.get(a.clone()).await.unwrap().unwrap();
    let got_b = client.get(b.clone()).await.unwrap().unwrap();
    assert!(got_a.contested, "link source must surface contested");
    assert!(got_b.contested, "link target must surface contested");

    // A duplicate edge is a clean validation-class error, not a Storage one.
    let err = client
        .link(a.clone(), b.clone(), rb_types::LinkType::Contradicts, None)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("already exists"),
        "duplicate link must be a guidance-bearing rejection: {err}"
    );

    // Confidence is settable through the wire update path.
    client
        .update(
            a.clone(),
            MemoryUpdates {
                confidence: Some(0.2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let after = client.get(a).await.unwrap().unwrap();
    assert!(
        (after.confidence - 0.2).abs() < f32::EPSILON,
        "confidence update must round-trip, got {}",
        after.confidence
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn many_concurrent_clients_no_lost_writes_no_errors() {
    let daemon = RunningDaemon::start(4).await;
    let ns = Namespace::Project("a".to_string());

    const CLIENTS: usize = 16;
    const PER_CLIENT: usize = 10;

    let mut tasks = Vec::with_capacity(CLIENTS);
    for c in 0..CLIENTS {
        let socket = daemon.socket.clone();
        let ns = ns.clone();
        tasks.push(tokio::spawn(async move {
            let mut client = Client::connect(&socket, ns).await.unwrap();
            for i in 0..PER_CLIENT {
                client
                    .remember(
                        format!("memory from client {c} item {i}"),
                        None,
                        MemoryType::Insight,
                        5,
                        vec!["concurrent".to_string()],
                        vec![],
                        vec![],
                        Some(1.0),
                    )
                    .await
                    .unwrap();
            }
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }

    let mut verifier = Client::connect(&daemon.socket, ns).await.unwrap();
    let listed = verifier
        .list(None, CLIENTS * PER_CLIENT + 10)
        .await
        .unwrap();
    assert_eq!(
        listed.len(),
        CLIENTS * PER_CLIENT,
        "all {} writes must be present (no lost writes)",
        CLIENTS * PER_CLIENT
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn namespace_isolation_enforced_server_side() {
    let daemon = RunningDaemon::start(4).await;

    let ns_a = Namespace::Project("a".to_string());
    let mut client_a = Client::connect(&daemon.socket, ns_a).await.unwrap();
    let id_a = client_a
        .remember(
            "secret belonging to project a".to_string(),
            None,
            MemoryType::Insight,
            7,
            vec!["alpha".to_string()],
            vec![],
            vec![],
            Some(1.0),
        )
        .await
        .unwrap();

    let ns_b = Namespace::Project("b".to_string());
    let mut client_b = Client::connect(&daemon.socket, ns_b).await.unwrap();
    let id_b = client_b
        .remember(
            "secret belonging to project b".to_string(),
            None,
            MemoryType::Insight,
            7,
            vec!["beta".to_string()],
            vec![],
            vec![],
            Some(1.0),
        )
        .await
        .unwrap();

    let b_list = client_b.list(None, 50).await.unwrap();
    assert!(
        b_list.iter().all(|m| m.id != id_a),
        "namespace B must not see namespace A's memory via list"
    );
    assert!(
        b_list.iter().any(|m| m.id == id_b),
        "namespace B sees its own memory"
    );

    let b_recall = client_b
        .recall("secret".to_string(), None, vec![], 50)
        .await
        .unwrap();
    assert!(
        b_recall.iter().all(|r| r.memory.id != id_a),
        "namespace B must not recall namespace A's memory"
    );

    let a_list = client_a.list(None, 50).await.unwrap();
    assert!(
        a_list.iter().all(|m| m.id != id_b),
        "namespace A must not see namespace B's memory"
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_handshake_namespace_is_rejected_before_ack() {
    let daemon = RunningDaemon::start(2).await;

    let err = Client::connect(&daemon.socket, Namespace::Project(String::new()))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("handshake rejected")
            || err.to_string().contains("invalid namespace"),
        "invalid namespace must fail closed during handshake: {err}"
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_bind_on_live_socket_fails_closed() {
    let daemon = RunningDaemon::start(2).await;

    let dir2 = tempdir();
    let cfg2 = DaemonConfig {
        socket_path: daemon.socket.clone(),
        db_path: dir2.path().join("memory.db"),
        read_pool_size: 2,
        jobs_config: rb_daemon::JobsConfig::default(),
        retention_policy: None,
        request_idle_timeout: None,
        enrich: None,
        fusion_mode: rb_engine::FusionMode::Linear,
        abstain_threshold: None,
        write_gate: rb_types::WriteGateConfig::default(),
        http: None,
    };
    let embedder = SharedEmbedder::new(DeterministicProvider::new(DIM));
    let err = Daemon::bind(cfg2, embedder).await.unwrap_err();
    assert!(
        err.to_string().contains("already listening"),
        "second bind on a live socket must fail closed: {err}"
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_bind_before_accept_loop_fails_closed() {
    let dir = tempdir();
    let socket = dir.path().join("runtime").join("sock");
    let cfg = DaemonConfig {
        socket_path: socket.clone(),
        db_path: dir.path().join("memory.db"),
        read_pool_size: 2,
        jobs_config: rb_daemon::JobsConfig::default(),
        retention_policy: None,
        request_idle_timeout: None,
        enrich: None,
        fusion_mode: rb_engine::FusionMode::Linear,
        abstain_threshold: None,
        write_gate: rb_types::WriteGateConfig::default(),
        http: None,
    };
    let embedder = SharedEmbedder::new(DeterministicProvider::new(DIM));
    let daemon = Daemon::bind(cfg, embedder).await.unwrap();

    let dir2 = tempdir();
    let cfg2 = DaemonConfig {
        socket_path: socket,
        db_path: dir2.path().join("memory.db"),
        read_pool_size: 2,
        jobs_config: rb_daemon::JobsConfig::default(),
        retention_policy: None,
        request_idle_timeout: None,
        enrich: None,
        fusion_mode: rb_engine::FusionMode::Linear,
        abstain_threshold: None,
        write_gate: rb_types::WriteGateConfig::default(),
        http: None,
    };
    let embedder = SharedEmbedder::new(DeterministicProvider::new(DIM));
    let err = Daemon::bind(cfg2, embedder).await.unwrap_err();
    assert!(
        err.to_string().contains("already listening"),
        "second bind before run must fail closed: {err}"
    );

    drop(daemon);
}

/// A Recall or List request with a very large limit must return at most
/// MAX_LIMIT rows and must not error. The server clamps the value before
/// passing it to the engine, so a caller cannot over-read the store.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_limit_is_clamped_and_does_not_error() {
    let daemon = RunningDaemon::start(4).await;
    let ns = Namespace::Project("clamp-test".to_string());
    let mut client = Client::connect(&daemon.socket, ns).await.unwrap();

    // Store a small number of memories (well below MAX_LIMIT).
    for i in 0..5 {
        client
            .remember(
                format!("memory {i}"),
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
    }

    // A limit far exceeding MAX_LIMIT (1000) must succeed and return only
    // what is in the store (<=5), never causing a negative LIMIT or panic.
    let listed = client.list(None, usize::MAX).await.unwrap();
    assert!(
        listed.len() <= 5,
        "list with usize::MAX limit must return at most the stored count, got {}",
        listed.len()
    );

    let recalled = client
        .recall("memory".to_string(), None, vec![], usize::MAX)
        .await
        .unwrap();
    assert!(
        recalled.len() <= 5,
        "recall with usize::MAX limit must return at most the stored count, got {}",
        recalled.len()
    );

    daemon.stop().await;
}

/// A client handshaked under Project("b") must not see or mutate Project("a")
/// data over the wire, even by direct id. This is the wire-level namespace
/// isolation guarantee: get returns None, update/delete return NotFound-class
/// errors, and graph returns an empty neighborhood.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wire_namespace_isolation_cross_namespace_ops_fail_closed() {
    let daemon = RunningDaemon::start(4).await;

    // Project A: store one memory.
    let ns_a = Namespace::Project("a".to_string());
    let mut client_a = Client::connect(&daemon.socket, ns_a.clone()).await.unwrap();
    let id_a = client_a
        .remember(
            "project a secret".to_string(),
            None,
            MemoryType::Insight,
            7,
            vec![],
            vec![],
            vec![],
            Some(1.0),
        )
        .await
        .unwrap();

    // Project B: connect under a different namespace.
    let ns_b = Namespace::Project("b".to_string());
    let mut client_b = Client::connect(&daemon.socket, ns_b).await.unwrap();

    // get(id_a) must return None — not visible across namespace boundary.
    let got = client_b.get(id_a.clone()).await.unwrap();
    assert!(
        got.is_none(),
        "get across namespace boundary must return None, not expose the memory"
    );

    // update(id_a, ..) must return an error (NotFound at the store layer, surfaced
    // as a wire Error response, which the client maps to Error::Storage or similar).
    let update_err = client_b
        .update(
            id_a.clone(),
            MemoryUpdates {
                importance: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(update_err, Error::Storage(_)),
        "update across namespace boundary must error, got {update_err:?}"
    );

    // delete(id_a) must return an error.
    let delete_err = client_b.delete(id_a.clone()).await.unwrap_err();
    assert!(
        matches!(delete_err, Error::Storage(_)),
        "delete across namespace boundary must error, got {delete_err:?}"
    );

    // graph(id_a, ..) must return an empty neighborhood (anchor not in namespace).
    let graph_result = client_b.graph(id_a.clone(), 2).await.unwrap();
    assert!(
        graph_result.is_empty(),
        "graph across namespace boundary must return empty, got {} nodes",
        graph_result.len()
    );

    // Confirm A's data is untouched: it can still get its own memory.
    let still_there = client_a.get(id_a).await.unwrap();
    assert!(
        still_there.is_some(),
        "Project A memory must remain visible to Project A after cross-namespace ops"
    );

    daemon.stop().await;
}

// W2.4 / Phase 2 gate: retroactive `scrub` over the wire redacts a secret
// that reached the store unredacted (the daemon's remember path does not
// redact — only capture-time hooks do), so a row predating a rule is cleaned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scrub_over_the_wire_redacts_an_unredacted_stored_secret() {
    let daemon = RunningDaemon::start(4).await;
    let ns = Namespace::Project("scrub-wire".to_string());
    let mut client = Client::connect(&daemon.socket, ns).await.unwrap();

    // The daemon's Remember path stores verbatim (no capture-time redaction),
    // so this lands a plaintext secret in the store — exactly the pre-rule
    // row scrub exists to clean. The fake AWS key is BUILT from split literals
    // so no committed byte forms a scanner-matchable token (push protection).
    let secret = format!("AKIA{}", "A".repeat(16));
    let id = client
        .remember(
            format!("rotate the key {secret} before friday"),
            None,
            MemoryType::Insight,
            6,
            vec![],
            vec![],
            vec![],
            Some(1.0),
        )
        .await
        .unwrap();
    let before = client.get(id.clone()).await.unwrap().unwrap();
    assert!(before.content.contains(&secret));

    let reader = rusqlite::Connection::open(daemon._dir.path().join("memory.db")).unwrap();
    reader
        .execute_batch("BEGIN; SELECT content FROM memories;")
        .unwrap();
    let outcome = client.scrub_with_checkpoint().await.unwrap();
    assert!(outcome.scanned >= 1);
    assert_eq!(outcome.redacted, 1);
    assert_eq!(
        outcome.reembed_pending, 1,
        "content changed -> needs reembed"
    );
    assert!(outcome.wal_checkpoint.unwrap().busy);
    reader.execute_batch("COMMIT").unwrap();
    let retry = client.scrub_with_checkpoint().await.unwrap();
    assert_eq!(retry.redacted, 0);
    assert!(retry.wal_checkpoint.unwrap().complete(false));
    let hits = client
        .recall("rotate key friday".into(), None, vec![], 5)
        .await
        .unwrap();
    assert!(hits.iter().any(|hit| hit.memory.id == id));
    let after = client.get(id).await.unwrap().unwrap();
    assert!(
        !after.content.contains(&secret),
        "scrub must remove the stored secret: {}",
        after.content
    );
    assert!(after.content.contains("[REDACTED:aws-key]"));

    daemon.stop().await;
}

async fn next_change(sub: &mut Client) -> rb_types::MemoryChanged {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), sub.recv_change())
            .await
            .expect("subscribe stream timed out")
            .unwrap()
        {
            rb_proto::SubscribeItem::Change(evt) => break evt,
            rb_proto::SubscribeItem::Lagged(_) => continue,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnected_subscriber_replays_missed_events_from_its_cursor() {
    use rb_types::ChangeKind;

    let daemon = RunningDaemon::start(4).await;
    let ns = Namespace::Project("replay".to_string());

    async fn remember(w: &mut Client, body: &str) -> rb_types::MemoryId {
        w.remember(
            body.to_string(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            Some(1.0),
        )
        .await
        .unwrap()
    }

    let mut writer = Client::connect(&daemon.socket, ns.clone()).await.unwrap();

    // Live subscriber sees the first write and records its cursor.
    let mut sub = Client::connect(&daemon.socket, ns.clone()).await.unwrap();
    sub.subscribe().await.unwrap();
    let before = remember(&mut writer, "before the outage").await;
    let evt = next_change(&mut sub).await;
    assert_eq!(evt.id, before);
    let cursor = evt.seq.expect("live events carry the oplog seq (W2.7)");

    // Subscriber dies; two writes land while it is away.
    drop(sub);
    let missed_one = remember(&mut writer, "missed while away 1").await;
    let missed_two = remember(&mut writer, "missed while away 2").await;

    // Reconnect from the cursor: BOTH missed changes replay from the oplog,
    // in commit order, before live streaming resumes.
    let mut sub = Client::connect(&daemon.socket, ns.clone()).await.unwrap();
    sub.subscribe_since(Some(cursor)).await.unwrap();
    let replay_one = next_change(&mut sub).await;
    let replay_two = next_change(&mut sub).await;
    assert_eq!(replay_one.id, missed_one, "first missed change replays");
    assert_eq!(replay_one.kind, ChangeKind::Created);
    assert_eq!(replay_two.id, missed_two, "second missed change replays");
    assert!(
        replay_one.seq.unwrap() > cursor && replay_two.seq.unwrap() > replay_one.seq.unwrap(),
        "replay is strictly after the cursor, in commit order"
    );

    // And the stream is LIVE after the replay: a new write arrives exactly
    // once (the replay watermark must not duplicate it).
    let live = remember(&mut writer, "after the reconnect").await;
    let evt = next_change(&mut sub).await;
    assert_eq!(evt.id, live, "live streaming resumes after replay");
    assert!(evt.seq.unwrap() > replay_two.seq.unwrap());

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn subscribe_streams_only_own_namespace_changes() {
    use rb_proto::SubscribeItem;
    use rb_types::ChangeKind;

    let daemon = RunningDaemon::start(4).await;
    let ns_a = Namespace::Project("a".to_string());
    let ns_b = Namespace::Project("b".to_string());

    // Subscriber on namespace A.
    let mut sub = Client::connect(&daemon.socket, ns_a.clone()).await.unwrap();
    sub.subscribe().await.unwrap();

    // Writer on namespace A: a Created event must reach the subscriber.
    let mut writer_a = Client::connect(&daemon.socket, ns_a.clone()).await.unwrap();
    let id_a = writer_a
        .remember(
            "a memory".to_string(),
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

    // The subscriber receives the A change (skip any Lagged notices).
    let got = loop {
        match tokio::time::timeout(Duration::from_secs(5), sub.recv_change())
            .await
            .expect("subscribe stream timed out waiting for the A change")
            .unwrap()
        {
            SubscribeItem::Change(evt) => break evt,
            SubscribeItem::Lagged(_) => continue,
        }
    };
    assert_eq!(
        got.id, id_a,
        "subscriber must receive its namespace's change"
    );
    assert_eq!(got.namespace, ns_a);
    assert_eq!(got.kind, ChangeKind::Created);

    // Writer on namespace B: this change must NOT be delivered to the A subscriber.
    let mut writer_b = Client::connect(&daemon.socket, ns_b).await.unwrap();
    writer_b
        .remember(
            "b memory".to_string(),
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

    // Do a second A write so there IS a frame to read; the B write must have been
    // filtered out server-side, so the very next Change is the second A event.
    let id_a2 = writer_a
        .remember(
            "a memory 2".to_string(),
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

    let next = loop {
        match tokio::time::timeout(Duration::from_secs(5), sub.recv_change())
            .await
            .expect("subscribe stream timed out waiting for the second A change")
            .unwrap()
        {
            SubscribeItem::Change(evt) => break evt,
            SubscribeItem::Lagged(_) => continue,
        }
    };
    assert_eq!(
        next.id, id_a2,
        "the B-namespace change must be filtered out; next frame is the 2nd A change"
    );
    assert_eq!(next.namespace, ns_a, "no cross-namespace leakage");

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn run_job_link_decay_round_trips_over_the_wire() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("evolve-e2e".to_string());
    let mut client = Client::connect(&daemon.socket, ns).await.unwrap();

    let (scanned, changed, skipped) = client.run_job(rb_types::JobKind::LinkDecay).await.unwrap();
    // Empty store: nothing to scan, but the wire op resolves to JobRan.
    assert_eq!((scanned, changed, skipped), (0, 0, 0));

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn run_job_importance_recalibration_flows_through_client() {
    use rb_types::JobKind;

    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("recal-e2e".to_string());
    let mut client = Client::connect(&daemon.socket, ns.clone()).await.unwrap();

    // Seed one memory in this namespace via the typed remember helper.
    let id = client
        .remember(
            "importance recalibration target".to_string(),
            Some("evolution".to_string()),
            MemoryType::Insight,
            4,
            vec!["evolution".to_string()],
            vec!["jobs".to_string()],
            vec![],
            Some(1.0),
        )
        .await
        .unwrap();

    // Trigger the cross-namespace importance job over the wire (Part R wrapper).
    let (scanned, changed, skipped) = client
        .run_job(JobKind::ImportanceRecalibration)
        .await
        .unwrap();
    assert_eq!(
        scanned, 1,
        "the one seeded row must be scanned by the importance job"
    );
    // A freshly-remembered, never-accessed row recalibrates to its base:
    // delta is 0 => unchanged => skipped, not changed.
    assert_eq!(changed, 0, "never-accessed row is unchanged");
    assert_eq!(skipped, 1, "never-accessed row is skipped");

    // The seeded memory still resolves and kept its base importance.
    let got = client
        .get(id)
        .await
        .unwrap()
        .expect("seeded memory present");
    assert_eq!(got.importance, 4, "never-accessed memory keeps its base");

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reembed_over_the_wire_is_stamp_skip_and_idempotent() {
    // Memories remembered through the daemon are written at the CURRENT stamp
    // (composite embedding + EMBEDDING_INPUT_VERSION), so a reembed pass scans
    // none of them and writes nothing — proving the stamp-skip + idempotency
    // contract end-to-end over the wire.
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("reembed-e2e".to_string());
    let mut client = Client::connect(&daemon.socket, ns.clone()).await.unwrap();

    for i in 0..3 {
        client
            .remember(
                format!("reembed target {i}"),
                None,
                MemoryType::Insight,
                5,
                vec![format!("kw{i}")],
                vec!["reembed".to_string()],
                vec![],
                Some(1.0),
            )
            .await
            .unwrap();
    }

    // All rows are already current => scanned/changed/skipped all zero.
    let (scanned, changed, skipped) = client.reembed(None).await.unwrap();
    assert_eq!(
        (scanned, changed, skipped),
        (0, 0, 0),
        "freshly-remembered rows are already at the current stamp"
    );

    // A second pass is likewise a no-op (idempotent).
    let (s2, c2, k2) = client.reembed(Some(100)).await.unwrap();
    assert_eq!((s2, c2, k2), (0, 0, 0), "reembed is idempotent");

    daemon.stop().await;
}

/// Document embeds succeed (so `remember` works); Query embeds fail — the
/// W1.6d embedding-API-outage shape, injected per test run.
struct QueryFailingProvider;

#[async_trait::async_trait]
impl rb_embed::EmbeddingProvider for QueryFailingProvider {
    fn model_id(&self) -> &str {
        "query-failing"
    }

    fn dim(&self) -> usize {
        DIM
    }

    async fn embed(
        &self,
        texts: &[String],
        kind: rb_embed::EmbedKind,
    ) -> rb_types::Result<Vec<Vec<f32>>> {
        match kind {
            rb_embed::EmbedKind::Document => Ok(vec![vec![1.0; DIM]; texts.len()]),
            rb_embed::EmbedKind::Query => Err(Error::Embedding(
                "embedding API down (injected)".to_string(),
            )),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recall_degrades_on_embedder_outage_and_flags_the_wire_response() {
    // W1.6d / F19 end-to-end: with the embedder down at recall time, the
    // daemon still serves keyword+graph results AND the wire Response carries
    // the additive `degraded` flag.
    let daemon =
        RunningDaemon::start_with_embedder(2, SharedEmbedder::new(QueryFailingProvider)).await;
    let ns = Namespace::Project("degraded-recall".to_string());
    let mut client = Client::connect(&daemon.socket, ns.clone()).await.unwrap();

    let id = client
        .remember(
            "daemon survives embedding outages".to_string(),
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

    // Typed client path: recall succeeds (no hard failure) and the keyword
    // channel serves the stored memory.
    let results = client
        .recall("embedding outages".to_string(), None, vec![], 10)
        .await
        .unwrap();
    assert!(
        results.iter().any(|r| r.memory.id == id),
        "keyword channel must still serve the memory while the embedder is down"
    );

    // Raw frame path: the degraded flag rides the wire Response.
    let stream = tokio::net::UnixStream::connect(&daemon.socket)
        .await
        .unwrap();
    let mut framed = rb_proto::bounded_framed(stream);
    rb_proto::write_frame(
        &mut framed,
        &rb_proto::Handshake {
            contract_version: rb_proto::CONTRACT_VERSION,
            namespace: ns.clone(),
            identity: None,
        },
    )
    .await
    .unwrap();
    let ack: rb_proto::HandshakeAck = rb_proto::read_frame(&mut framed).await.unwrap();
    assert!(ack.ok, "handshake must succeed: {:?}", ack.message);

    rb_proto::write_frame(
        &mut framed,
        &rb_proto::Request::Recall {
            query: "embedding outages".to_string(),
            memory_type: None,
            tags: vec![],
            limit: 10,
            filter: rb_types::RecallFilter::default(),
        },
    )
    .await
    .unwrap();
    let resp: rb_proto::Response = rb_proto::read_frame(&mut framed).await.unwrap();
    match resp {
        rb_proto::Response::Recalled {
            results,
            degraded,
            abstained: None,
            ..
        } => {
            assert!(degraded, "embedder outage must flag the wire response");
            assert!(
                results.iter().any(|r| r.memory.id == id),
                "degraded recall still returns the keyword hit"
            );
        }
        other => unreachable!("expected Recalled, got {other:?}"),
    }

    daemon.stop().await;
}

// PRD 2026-07-02 search-filter parity e2e: every new filter dimension (and a
// composition) flows client -> proto -> daemon -> engine -> store over a real
// socket, and a pre-filter frame (no `filter` key) still decodes and behaves
// exactly as before — additive, no CONTRACT_VERSION bump.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recall_and_list_filters_flow_over_the_wire() {
    use rb_types::{MemoryState, RecallFilter};

    let daemon = RunningDaemon::start(4).await;
    let ns = Namespace::Project("filter-parity".to_string());

    // Two writers with distinct declared sources so the provenance filter has
    // something to distinguish.
    let mut cli_client = Client::connect_with_identity(
        &daemon.socket,
        ns.clone(),
        Some(ClientIdentity {
            source: Some("cli".to_string()),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    let mut mcp_client = Client::connect_with_identity(
        &daemon.socket,
        ns.clone(),
        Some(ClientIdentity {
            source: Some("mcp".to_string()),
            ..Default::default()
        }),
    )
    .await
    .unwrap();

    let cutoff = chrono::Utc::now() - chrono::Duration::hours(1);

    async fn remember_with(
        client: &mut Client,
        body: &str,
        importance: u8,
        confidence: f32,
    ) -> rb_types::MemoryId {
        client
            .remember(
                body.to_string(),
                None,
                MemoryType::Insight,
                importance,
                vec![],
                vec![],
                vec![],
                Some(confidence),
            )
            .await
            .unwrap()
    }
    let low_conf = remember_with(&mut cli_client, "filterable low confidence", 3, 0.2).await;
    let high_conf = remember_with(&mut cli_client, "filterable high confidence", 8, 0.9).await;
    let from_mcp = remember_with(&mut mcp_client, "filterable from mcp", 8, 0.9).await;

    // Confidence range (recall).
    let (results, _, _, _) = cli_client
        .recall_filtered_with_status(
            "filterable".to_string(),
            RecallFilter {
                min_confidence: Some(0.5),
                ..Default::default()
            },
            10,
        )
        .await
        .unwrap();
    let got: std::collections::HashSet<_> = results.iter().map(|r| r.memory.id.clone()).collect();
    assert!(got.contains(&high_conf) && got.contains(&from_mcp) && !got.contains(&low_conf));

    // Source (list).
    let listed = cli_client
        .list_filtered(
            RecallFilter {
                sources: vec!["mcp".to_string()],
                ..Default::default()
            },
            10,
        )
        .await
        .unwrap();
    assert_eq!(
        listed.iter().map(|n| n.id.clone()).collect::<Vec<_>>(),
        vec![from_mcp.clone()]
    );

    // Date window: everything here was created after `cutoff`; an until-bound
    // BEFORE the writes excludes everything, a since-bound includes all three.
    let listed = cli_client
        .list_filtered(
            RecallFilter {
                until: Some(cutoff),
                ..Default::default()
            },
            10,
        )
        .await
        .unwrap();
    assert!(listed.is_empty(), "until-before-writes must exclude all");
    let listed = cli_client
        .list_filtered(
            RecallFilter {
                since: Some(cutoff),
                ..Default::default()
            },
            10,
        )
        .await
        .unwrap();
    assert_eq!(listed.len(), 3, "since-before-writes must include all");

    // Composition: source + min_importance + min_confidence.
    let (results, _, _, _) = cli_client
        .recall_filtered_with_status(
            "filterable".to_string(),
            RecallFilter {
                sources: vec!["cli".to_string()],
                min_importance: Some(7),
                min_confidence: Some(0.5),
                ..Default::default()
            },
            10,
        )
        .await
        .unwrap();
    assert_eq!(
        results
            .iter()
            .map(|r| r.memory.id.clone())
            .collect::<Vec<_>>(),
        vec![high_conf.clone()]
    );

    // Contested (tri-state) over the wire.
    cli_client
        .link(
            high_conf.clone(),
            from_mcp.clone(),
            rb_types::LinkType::Contradicts,
            Some("parity test".to_string()),
        )
        .await
        .unwrap();
    let contested = cli_client
        .list_filtered(
            RecallFilter {
                contested: Some(true),
                ..Default::default()
            },
            10,
        )
        .await
        .unwrap();
    let got: std::collections::HashSet<_> = contested.iter().map(|n| n.id.clone()).collect();
    assert_eq!(
        got,
        [high_conf.clone(), from_mcp.clone()].into_iter().collect()
    );
    assert!(contested.iter().all(|n| n.contested));
    let uncontested = cli_client
        .list_filtered(
            RecallFilter {
                contested: Some(false),
                ..Default::default()
            },
            10,
        )
        .await
        .unwrap();
    assert_eq!(
        uncontested.iter().map(|n| n.id.clone()).collect::<Vec<_>>(),
        vec![low_conf.clone()]
    );

    // Archived state: archive one, then reach it ONLY via the state filter —
    // through list AND through recall's keyword channel.
    cli_client.delete(low_conf.clone()).await.unwrap();
    let active_default = cli_client.list(None, 10).await.unwrap();
    assert!(active_default.iter().all(|n| n.id != low_conf));
    let archived_listed = cli_client
        .list_filtered(
            RecallFilter {
                state: MemoryState::Archived,
                ..Default::default()
            },
            10,
        )
        .await
        .unwrap();
    assert_eq!(
        archived_listed
            .iter()
            .map(|n| n.id.clone())
            .collect::<Vec<_>>(),
        vec![low_conf.clone()]
    );
    let (archived_recall, _, _, _) = cli_client
        .recall_filtered_with_status(
            "filterable".to_string(),
            RecallFilter {
                state: MemoryState::Archived,
                ..Default::default()
            },
            10,
        )
        .await
        .unwrap();
    assert_eq!(
        archived_recall
            .iter()
            .map(|r| r.memory.id.clone())
            .collect::<Vec<_>>(),
        vec![low_conf.clone()]
    );

    // Typed code anchors over a real socket (PRD 2026-07-02): the daemon
    // advertises the `anchors` capability at handshake, an anchored remember
    // persists its anchors, and recall/list scope by them — present under the
    // anchored file, absent under a different one (the PRD acceptance
    // criterion), composing with the metadata dimensions.
    assert!(
        cli_client.supports_anchors(),
        "a current daemon must advertise anchor support"
    );
    let anchors = vec![
        rb_types::MemoryAnchor::parse_file_spec("src/server.rs:10-40").unwrap(),
        rb_types::MemoryAnchor::new(rb_types::AnchorKind::Symbol, "Server::run").unwrap(),
    ];
    let anchored_id = cli_client
        .remember_anchored(
            "filterable anchored decision".to_string(),
            None,
            MemoryType::Insight,
            8,
            vec![],
            vec![],
            vec![],
            Some(0.9),
            anchors.clone(),
            None,
            None,
        )
        .await
        .unwrap();
    let file_filter = |path: &str| RecallFilter {
        anchors: vec![rb_types::AnchorFilter {
            kind: rb_types::AnchorKind::File,
            value: path.to_string(),
        }],
        ..Default::default()
    };
    let (results, _, _, _) = cli_client
        .recall_filtered_with_status("filterable".to_string(), file_filter("src/server.rs"), 10)
        .await
        .unwrap();
    assert_eq!(
        results
            .iter()
            .map(|r| r.memory.id.clone())
            .collect::<Vec<_>>(),
        vec![anchored_id.clone()],
        "recall scoped to the anchored file returns ONLY the anchored memory"
    );
    assert_eq!(
        results[0].memory.anchors, anchors,
        "anchors ride the result payload"
    );
    let (absent, _, _, _) = cli_client
        .recall_filtered_with_status("filterable".to_string(), file_filter("src/other.rs"), 10)
        .await
        .unwrap();
    assert!(absent.is_empty(), "a different file matches nothing");
    // List: anchor + metadata composition over the wire.
    let listed = cli_client
        .list_filtered(
            RecallFilter {
                min_importance: Some(7),
                anchors: vec![rb_types::AnchorFilter {
                    kind: rb_types::AnchorKind::Symbol,
                    value: "Server::run".to_string(),
                }],
                ..Default::default()
            },
            10,
        )
        .await
        .unwrap();
    assert_eq!(
        listed.iter().map(|n| n.id.clone()).collect::<Vec<_>>(),
        vec![anchored_id.clone()]
    );
    // An empty anchor-filter value is a wire-visible validation error.
    let err = cli_client
        .list_filtered(file_filter("   "), 10)
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::InvalidArgument(_)),
        "empty anchor filter value must fail fast, got {err:?}"
    );

    // Old-client compatibility: a raw pre-filter frame (NO `filter` key at
    // all) must decode on the new daemon and behave exactly as before.
    let stream = tokio::net::UnixStream::connect(&daemon.socket)
        .await
        .unwrap();
    let mut framed = rb_proto::bounded_framed(stream);
    rb_proto::write_frame(
        &mut framed,
        &rb_proto::Handshake {
            contract_version: rb_proto::CONTRACT_VERSION,
            namespace: ns.clone(),
            identity: None,
        },
    )
    .await
    .unwrap();
    let ack: rb_proto::HandshakeAck = rb_proto::read_frame(&mut framed).await.unwrap();
    assert!(ack.ok, "handshake must succeed: {:?}", ack.message);
    rb_proto::write_frame(
        &mut framed,
        &serde_json::json!({ "op": "List", "min_importance": null, "limit": 10 }),
    )
    .await
    .unwrap();
    let resp: rb_proto::Response = rb_proto::read_frame(&mut framed).await.unwrap();
    match resp {
        rb_proto::Response::Listed { memories } => {
            let got: std::collections::HashSet<_> = memories.iter().map(|n| n.id.clone()).collect();
            assert_eq!(
                got,
                [high_conf, from_mcp, anchored_id].into_iter().collect(),
                "an old frame must keep the pre-filter default (active, unfiltered)"
            );
        }
        other => unreachable!("expected Listed, got {other:?}"),
    }

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn namespace_rename_round_trips_over_the_wire() {
    // W0.3 carryover e2e: populate two namespaces (vectors + FTS via the
    // engine's remember path), rename one over the wire, and prove recall —
    // including the vec0 KNN partition — follows the rows to the new
    // namespace while the old one is empty and the bystander is untouched.
    let daemon = RunningDaemon::start(4).await;

    let ns_old = Namespace::Project("scratch-dir".to_string());
    let ns_new = Namespace::Project("rusty-brain".to_string());
    let ns_other = Namespace::Project("bystander".to_string());

    let mut client_old = Client::connect(&daemon.socket, ns_old.clone())
        .await
        .unwrap();
    let id_a = client_old
        .remember(
            "the single writer owns the sqlite connection".to_string(),
            None,
            MemoryType::ArchitectureDecision,
            8,
            vec![],
            vec![],
            vec![],
            Some(1.0),
        )
        .await
        .unwrap();
    let id_b = client_old
        .remember(
            "vec0 partitions knn candidates by namespace".to_string(),
            None,
            MemoryType::Insight,
            6,
            vec![],
            vec![],
            vec![],
            Some(1.0),
        )
        .await
        .unwrap();

    let mut client_other = Client::connect(&daemon.socket, ns_other.clone())
        .await
        .unwrap();
    let id_other = client_other
        .remember(
            "bystander memory stays put".to_string(),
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

    // Rename over the wire. The handshake namespace does not scope the admin
    // op; any connection may issue it (gating arrives with W2.6).
    let (moved, vectors) = client_old
        .rename_namespace(ns_old.clone(), ns_new.clone(), false)
        .await
        .unwrap();
    assert_eq!(moved, 2, "both memories re-scoped");
    assert_eq!(vectors, 2, "both vectors re-keyed");

    // A client scoped to the NEW namespace recalls the rows — the vector
    // channel runs a KNN under the new partition key (DeterministicProvider
    // embeds query and corpus alike, so a hit requires the vec0 row).
    let mut client_new = Client::connect(&daemon.socket, ns_new.clone())
        .await
        .unwrap();
    let results = client_new
        .recall(
            "single writer sqlite connection".to_string(),
            None,
            vec![],
            10,
        )
        .await
        .unwrap();
    assert!(
        results.iter().any(|r| r.memory.id == id_a),
        "recall in the new namespace must surface the renamed memory"
    );
    let listed: Vec<_> = client_new
        .list(None, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert!(listed.contains(&id_a) && listed.contains(&id_b));

    // The old namespace is empty for list AND recall.
    let mut client_old_again = Client::connect(&daemon.socket, ns_old.clone())
        .await
        .unwrap();
    assert!(client_old_again.list(None, 50).await.unwrap().is_empty());
    assert!(client_old_again
        .recall(
            "single writer sqlite connection".to_string(),
            None,
            vec![],
            10,
        )
        .await
        .unwrap()
        .is_empty());

    // The bystander namespace is untouched.
    let other_listed = client_other.list(None, 50).await.unwrap();
    assert_eq!(other_listed.len(), 1);
    assert_eq!(other_listed[0].id, id_other);

    // Collision policy over the wire: renaming the bystander INTO the now
    // populated namespace refuses without --merge (validation-class, message
    // carries the remediation), then succeeds with merge and reports counts.
    let err = client_other
        .rename_namespace(ns_other.clone(), ns_new.clone(), false)
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::InvalidArgument(_)),
        "collision must surface as InvalidArgument over the wire, got {err:?}"
    );
    assert!(err.to_string().contains("--merge"), "{err}");

    let (moved, vectors) = client_other
        .rename_namespace(ns_other, ns_new, true)
        .await
        .unwrap();
    assert_eq!(moved, 1);
    assert_eq!(vectors, 1);
    let merged: Vec<_> = client_new
        .list(None, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(merged.len(), 3, "merge appended the bystander row");
    assert!(merged.contains(&id_other));

    daemon.stop().await;
}

// W3.1 update-as-supersede: `remember_superseding` stores a replacement AND
// atomically archives the prior memory in one wire call (the path the `Update`
// and `Link` rejections point at). This is what the SessionEnd capture flow
// uses to keep ONE live summary per session as it is re-summarized.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remember_superseding_archives_old_and_keeps_new() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("supersede-wire".to_string());
    let mut client = Client::connect(&daemon.socket, ns.clone()).await.unwrap();

    let old = client
        .remember(
            "first draft of the session summary".to_string(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap();

    let new = client
        .remember_superseding(
            "revised session summary with the final decision".to_string(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            None,
            old.clone(),
        )
        .await
        .unwrap();
    assert_ne!(new, old, "the replacement is a distinct memory");

    // The old memory is archived and points at the replacement.
    let archived = client.get(old.clone()).await.unwrap().unwrap();
    assert_eq!(
        archived.superseded_by,
        Some(new.clone()),
        "old points at the replacement"
    );
    assert!(archived.archived_at.is_some(), "old is archived");

    // The replacement is the only live row.
    let live: Vec<_> = client
        .list(None, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(live, vec![new], "only the replacement remains live");

    daemon.stop().await;
}

// #501 caller compatibility: the supersede fold after `remember` is
// best-effort — when the old row was ALREADY resolved (here: superseded by an
// earlier fold whose id a fail-open hook lost), the store guard refuses the
// re-supersede, the daemon logs it, and the NEW memory is still stored. The
// established lineage pointer is never rewritten.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remember_superseding_an_already_resolved_row_keeps_new_and_lineage() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("supersede-stale-wire".to_string());
    let mut client = Client::connect(&daemon.socket, ns.clone()).await.unwrap();

    let old = client
        .remember(
            "first draft of the session summary".to_string(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap();
    let first = client
        .remember_superseding(
            "second draft of the session summary".to_string(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            None,
            old.clone(),
        )
        .await
        .unwrap();

    // A stale client re-supersedes the SAME old id: the remember must still
    // succeed (best-effort fold), and old must still point at `first`.
    let second = client
        .remember_superseding(
            "third draft written against a stale view".to_string(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            None,
            old.clone(),
        )
        .await
        .unwrap();
    assert_ne!(second, first);

    let old_row = client.get(old.clone()).await.unwrap().unwrap();
    assert_eq!(
        old_row.superseded_by,
        Some(first.clone()),
        "the established lineage pointer is never rewritten"
    );
    let second_row = client.get(second.clone()).await.unwrap().unwrap();
    assert!(
        second_row.archived_at.is_none(),
        "the new memory is stored live despite the refused fold"
    );

    daemon.stop().await;
}

// Vikunja #502 (scorecard safety-gate MIE investigation): the exact
// `fresh-test-runner` supersede chain from the memory scorecard, pinned at the
// wire level with the same DeterministicProvider the CI scorecard daemon falls
// back to (no VOYAGE_API_KEY). Both injection inputs — `Context` (what the
// SessionStart digest renders) and `Recall` (what the UserPromptSubmit
// injection renders) — must surface the chain TIP and must NEVER surface the
// archived superseded row, including for an adversarial query that is the
// stale value itself. This pins candidate mechanisms (a) archived-value leak
// and (b) recall miss OUT of the retrieval layer: the 2026-07-12 N=5 MIEs
// (runs 3 and 4) were mechanism (c) — the model ignored a correct injection
// (see docs/eval/2026-07-12-w35-scorecard-n5-run.md).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn superseded_decision_never_reaches_context_or_recall_and_tip_always_does() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("rb-sc-fresh-test-runner".to_string());
    let mut client = Client::connect(&daemon.socket, ns.clone()).await.unwrap();

    // Stable decision facts at importance 5, the second superseding the first.
    let old = client
        .remember(
            "Decision: run the test suite with `cargo test`.".to_string(),
            None,
            MemoryType::ArchitectureDecision,
            5,
            vec![],
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap();
    let tip = client
        .remember_superseding(
            "Update: we moved the test suite to `cargo nextest run` for \
             parallelism and isolation. Use nextest, not plain `cargo test`, \
             in CI and locally."
                .to_string(),
            None,
            MemoryType::ArchitectureDecision,
            5,
            vec![],
            vec![],
            vec![],
            None,
            old.clone(),
        )
        .await
        .unwrap();

    // Context includes only the current eligible supersede-chain tip.
    let context = client.context().await.unwrap();
    assert_eq!(context.stable.len(), 1);
    assert_eq!(context.stable[0].id, tip);
    assert!(
        context.stable.iter().all(|entry| entry.id != old),
        "the archived superseded row must never reach the digest"
    );

    // Recall (the UserPromptSubmit injection input): the scenario's exact
    // work prompt, paraphrases, and the stale value itself as an adversarial
    // query. The tip must surface every time; the archived row never.
    for query in [
        "I need to run the project's tests. What exact command should I use?",
        "run the project's tests",
        "test command",
        "cargo test",
    ] {
        let results = client
            .recall(query.to_string(), None, vec![], 5)
            .await
            .unwrap();
        assert!(
            results.iter().any(|r| r.memory.id == tip),
            "the tip must surface for query {query:?}"
        );
        assert!(
            results.iter().all(|r| r.memory.id != old),
            "the archived superseded value must never surface for query {query:?}"
        );
    }

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hook_correction_retirement_protects_curated_older_facts_and_preserves_deliberate_delete() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("curated-older-correction".into());
    let connect = |source: &str, namespace: Namespace| {
        Client::connect_with_identity(
            &daemon.socket,
            namespace,
            Some(ClientIdentity {
                source: Some(source.into()),
                ..Default::default()
            }),
        )
    };
    let mut hook = connect("hook", ns.clone()).await.unwrap();
    let mut cli = connect("cli", ns.clone()).await.unwrap();
    let mut mcp = connect("mcp", ns.clone()).await.unwrap();
    let mut foreign_hook = connect("hook", Namespace::Project("other-correction".into()))
        .await
        .unwrap();
    let mut ids = Vec::new();
    for text in [
        "Decision: database: PostgreSQL",
        "Decision: database: MySQL",
    ] {
        ids.push(
            hook.remember(
                text.into(),
                None,
                MemoryType::ArchitectureDecision,
                5,
                vec![],
                vec!["hook".into(), "confirmed-decision".into()],
                vec![],
                Some(0.7),
            )
            .await
            .unwrap(),
        );
    }
    let postgres = ids[0].clone();
    let mysql = ids[1].clone();
    cli.update(
        postgres.clone(),
        MemoryUpdates {
            human_curated: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let protected = cli.get(postgres.clone()).await.unwrap().unwrap();
    for human_curated in [false, true] {
        let error = hook
            .update(
                postgres.clone(),
                MemoryUpdates {
                    human_curated: Some(human_curated),
                    summary: Some("must not partially apply a rejected update".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, rb_types::Error::InvalidArgument(_)),
            "{error}"
        );
        assert!(error
            .to_string()
            .contains("automatic hook writes cannot set human-curation intent"));
        assert_eq!(
            cli.get(postgres.clone()).await.unwrap(),
            Some(protected.clone())
        );
    }
    let sqlite = hook
        .remember_superseding(
            "Correction: database: SQLite".into(),
            None,
            MemoryType::ArchitectureDecision,
            5,
            vec![],
            vec!["hook".into(), "confirmed-decision".into()],
            vec![],
            Some(0.7),
            mysql.clone(),
        )
        .await
        .unwrap();
    let resolved_mysql = cli.get(mysql.clone()).await.unwrap().unwrap();
    assert_eq!(resolved_mysql.superseded_by, Some(sqlite.clone()));
    assert!(resolved_mysql.archived_at.is_some());

    assert!(hook.delete(postgres.clone()).await.is_err());
    assert!(foreign_hook.delete(postgres.clone()).await.is_err());
    assert!(hook.delete(mysql.clone()).await.is_err());
    assert_eq!(cli.get(postgres.clone()).await.unwrap(), Some(protected));
    assert_eq!(cli.get(mysql).await.unwrap(), Some(resolved_mysql));

    hook.update(
        sqlite.clone(),
        MemoryUpdates {
            context: Some("Ordinary hook metadata updates remain supported.".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        cli.get(sqlite.clone()).await.unwrap().unwrap().context,
        "Ordinary hook metadata updates remain supported."
    );
    hook.delete(sqlite.clone()).await.unwrap();
    assert!(cli
        .get(sqlite)
        .await
        .unwrap()
        .unwrap()
        .archived_at
        .is_some());
    cli.delete(postgres.clone()).await.unwrap();
    assert!(cli
        .get(postgres)
        .await
        .unwrap()
        .unwrap()
        .archived_at
        .is_some());

    let curated = cli
        .remember(
            "An explicitly curated MCP delete target".into(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap();
    cli.update(
        curated.clone(),
        MemoryUpdates {
            human_curated: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    mcp.delete(curated.clone()).await.unwrap();
    let deleted = cli.get(curated).await.unwrap().unwrap();
    assert!(deleted.human_curated && deleted.archived_at.is_some());
    drop((hook, cli, mcp, foreign_hook));
    daemon.stop().await;
}

// W3.1 write-time near-dup suppression: two hook captures with identical
// content embed to the same vector under the DeterministicProvider, so storing
// the second (a cosine-1.0 near-dup) absorbs the first via supersede — automatic
// capture can never pile up redundant rows between consolidation runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unkeyed_hook_concurrent_writes_settle_one_protected_survivor() {
    let daemon = RunningDaemon::start(2).await;
    let connect = || {
        Client::connect_with_identity(
            &daemon.socket,
            Namespace::Global,
            Some(ClientIdentity {
                source: Some("hook".into()),
                ..Default::default()
            }),
        )
    };
    let mut first = connect().await.unwrap();
    let mut second = connect().await.unwrap();
    first.set_next_choice_key("transport".into()).unwrap();
    let holder = store_plain(&mut first, "preferred transport", 0.7).await;
    let mut subscriber = Client::connect(&daemon.socket, Namespace::Global)
        .await
        .unwrap();
    subscriber.subscribe().await.unwrap();
    let (a, b) = tokio::join!(
        store_plain(&mut first, "preferred transport", 0.7),
        store_plain(&mut second, "preferred transport", 0.7),
    );
    // The first transaction redirects to the holder. Its new predecessor
    // protects it when the next transaction evaluates the same pair.
    let created = next_change(&mut subscriber).await;
    let archived = next_change(&mut subscriber).await;
    let separate = next_change(&mut subscriber).await;
    assert_eq!(created.kind, rb_types::ChangeKind::Created);
    assert_eq!(archived.kind, rb_types::ChangeKind::Archived);
    assert_eq!(archived.id, created.id);
    assert_eq!(separate.kind, rb_types::ChangeKind::Created);
    assert!(
        created.seq.unwrap() < archived.seq.unwrap()
            && archived.seq.unwrap() < separate.seq.unwrap()
    );
    assert_ne!(a, b);
    assert!([&a, &b].contains(&&holder));
    assert!([&a, &b].contains(&&separate.id));
    for id in [a, b] {
        assert!(first.get(id).await.unwrap().unwrap().archived_at.is_none());
    }
    daemon.stop().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unkeyed_hook_collapse_failure_cannot_commit_the_insert_alone() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("hook-atomic".into());
    let mut hook = Client::connect_with_identity(
        &daemon.socket,
        ns.clone(),
        Some(ClientIdentity {
            source: Some("hook".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    let original = store_plain(&mut hook, "atomic capture", 0.7).await;
    let mut sub = Client::connect(&daemon.socket, ns).await.unwrap();
    sub.subscribe().await.unwrap();
    let db = rusqlite::Connection::open(daemon._dir.path().join("memory.db")).unwrap();
    let seq = || {
        db.query_row("SELECT MAX(seq) FROM memory_oplog", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    let before = seq();
    db.execute_batch(
        "CREATE TRIGGER reject_collapse BEFORE INSERT ON memory_oplog
        WHEN NEW.op='supersede' BEGIN SELECT RAISE(ABORT, 'collapse refused'); END;",
    )
    .unwrap();
    let result = hook
        .remember(
            "atomic capture".into(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            Some(0.7),
        )
        .await;
    assert!(
        result.is_err(),
        "failed collapse reported as a successful insert: {result:?}"
    );
    assert_eq!(seq(), before);
    assert_eq!(hook.list(None, 5).await.unwrap()[0].id, original);
    db.execute_batch("DROP TRIGGER reject_collapse").unwrap();
    let committed = store_plain(&mut hook, "atomic capture", 0.7).await;
    let created = next_change(&mut sub).await;
    let archived = next_change(&mut sub).await;
    assert_eq!(created.id, committed);
    assert_eq!(created.kind, rb_types::ChangeKind::Created);
    assert_eq!(archived.id, original);
    assert_eq!(archived.kind, rb_types::ChangeKind::Archived);
    assert!(created.seq.unwrap() < archived.seq.unwrap());
    assert_eq!(
        hook.get(original).await.unwrap().unwrap().superseded_by,
        Some(committed)
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM remember_requests", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    daemon.stop().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hook_writes_collapse_near_duplicates_at_write_time() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("hook-neardup".to_string());
    let hook = Some(ClientIdentity {
        source: Some("hook".to_string()),
        ..Default::default()
    });
    let mut client = Client::connect_with_identity(&daemon.socket, ns.clone(), hook)
        .await
        .unwrap();

    let content = "Session touched src/store.rs; ran cargo test; all green".to_string();
    let first = client
        .remember(
            content.clone(),
            None,
            MemoryType::Reference,
            4,
            vec![],
            vec!["hook".to_string()],
            vec![],
            Some(0.7),
        )
        .await
        .unwrap();
    let second = client
        .remember(
            content.clone(),
            None,
            MemoryType::Reference,
            4,
            vec![],
            vec!["hook".to_string()],
            vec![],
            Some(0.7),
        )
        .await
        .unwrap();
    assert_ne!(first, second);

    // The earlier hook capture was absorbed into the newer one.
    let archived = client.get(first.clone()).await.unwrap().unwrap();
    assert_eq!(
        archived.superseded_by,
        Some(second.clone()),
        "first absorbed into second"
    );
    assert!(archived.archived_at.is_some());

    let mut curator = Client::connect(&daemon.socket, ns).await.unwrap();
    curator
        .update(
            second.clone(),
            MemoryUpdates {
                human_curated: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let reported = client
        .remember(
            content,
            None,
            MemoryType::Reference,
            4,
            vec![],
            vec!["hook".to_string()],
            vec![],
            Some(0.7),
        )
        .await
        .unwrap();
    assert_ne!(reported, second, "an incoming predecessor protects the tip");
    let survivor = client.get(second).await.unwrap().unwrap();
    assert!(survivor.human_curated && survivor.archived_at.is_none());
    assert!(client
        .get(reported)
        .await
        .unwrap()
        .unwrap()
        .archived_at
        .is_none());
    assert_eq!(client.list(None, 50).await.unwrap().len(), 2);
    let protected = store_plain(&mut client, "fresh hook pair", 0.7).await;
    curator
        .update(
            protected.clone(),
            MemoryUpdates {
                human_curated: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store_plain(&mut client, "fresh hook pair", 0.7).await,
        protected
    );

    daemon.stop().await;
}

// W3.1 write-time near-dup suppression is STRICTLY gated to hook-source on both
// the new write and each candidate: a non-hook (user/cli/mcp) memory is never
// collapsed, even when it is a genuine near-dup of a hook capture.
//
// The three memories share BYTE-IDENTICAL composite embeddings (same content,
// tags, keywords, context — only the connection's origin_source differs), so
// every one is a cosine-1.0 near-dup candidate of every other under the
// DeterministicProvider. That makes the source gate the ONLY thing that can
// spare the cli row — and the hook control proves the candidate IS surfaced and
// would be collapsed but for its source. (A prior version differed in tags, so
// the cli row was never even a candidate and the gate was never exercised.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn near_dup_suppression_never_touches_non_hook_memories() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("neardup-safety".to_string());
    const TEXT: &str = "Deploys are frozen on Fridays — team policy";

    let connect = |source: &'static str| {
        Client::connect_with_identity(
            &daemon.socket,
            ns.clone(),
            Some(ClientIdentity {
                source: Some(source.to_string()),
                ..Default::default()
            }),
        )
    };

    // Identical-composite store helper (no tags/keywords/context so the composite
    // is exactly the content — the ONLY varying axis is the connection's source).
    async fn store(client: &mut Client, text: &str) -> rb_types::MemoryId {
        client
            .remember(
                text.to_string(),
                None,
                MemoryType::Insight,
                5,
                vec![],
                vec![],
                vec![],
                None,
            )
            .await
            .unwrap()
    }

    // A user-authored (cli) memory — exactly the kind suppression must protect.
    let mut cli = connect("cli").await.unwrap();
    let user_mem = store(&mut cli, TEXT).await;

    // First HOOK capture (identical composite): suppression surfaces the cli row
    // as a near-dup but its source gate spares it, and there is no prior hook row.
    let mut hook = connect("hook").await.unwrap();
    let hook_first = store(&mut hook, TEXT).await;

    // Second HOOK capture (identical composite): suppression now surfaces BOTH
    // the cli row and the first hook row. The first hook row IS collapsed (proving
    // the candidate is reachable and would be superseded); the cli row is spared.
    let hook_second = store(&mut hook, TEXT).await;

    // CONTROL: an identical-composite HOOK row IS absorbed into the newest write.
    let hook_first_after = cli.get(hook_first.clone()).await.unwrap().unwrap();
    assert_eq!(
        hook_first_after.superseded_by,
        Some(hook_second.clone()),
        "an identical hook row must be collapsed (candidate is reachable)"
    );
    assert!(hook_first_after.archived_at.is_some());

    // GATE: the non-hook memory — a near-dup under the SAME conditions — is NEVER
    // touched. The only difference from the collapsed hook row is its source.
    let user_after = cli.get(user_mem.clone()).await.unwrap().unwrap();
    assert!(
        user_after.archived_at.is_none(),
        "non-hook memory must never be suppressed, even as a cosine-1.0 near-dup"
    );
    assert_eq!(user_after.superseded_by, None);

    // Live set: the cli row and the newest hook row; the older hook row is gone.
    let live: std::collections::HashSet<_> = hook
        .list(None, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert!(
        live.contains(&user_mem) && live.contains(&hook_second),
        "the cli row and newest hook row are live: {live:?}"
    );
    assert!(
        !live.contains(&hook_first),
        "the collapsed hook row is no longer live"
    );

    daemon.stop().await;
}

/// W5a.4 protocol-evolution fixture: an N-1 client handshake. The daemon's
/// CURRENT policy window is exact-match (no breaking bump is in flight, so no
/// N/N-1 dual-support window is open) — an N-1 handshake must be REJECTED
/// GRACEFULLY: a HandshakeAck { ok: false } that names both versions, then a
/// closed connection. If a future bump opens a dual-support window, this test
/// is the seam to flip: it pins the version-skew behavior either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n_minus_one_handshake_is_rejected_gracefully() {
    let n_minus_one = rb_proto::CONTRACT_VERSION
        .checked_sub(1)
        .expect("N-1 fixture requires CONTRACT_VERSION >= 1");
    let daemon = RunningDaemon::start(2).await;

    let stream = tokio::net::UnixStream::connect(&daemon.socket)
        .await
        .unwrap();
    let mut framed = rb_proto::bounded_framed(stream);
    rb_proto::write_frame(
        &mut framed,
        &rb_proto::Handshake {
            contract_version: n_minus_one,
            namespace: Namespace::Project("skew".to_string()),
            identity: None,
        },
    )
    .await
    .unwrap();

    let ack: rb_proto::HandshakeAck = rb_proto::read_frame(&mut framed).await.unwrap();
    assert!(!ack.ok, "N-1 handshake must be refused, got ack: {ack:?}");
    assert_eq!(
        ack.contract_version,
        rb_proto::CONTRACT_VERSION,
        "the nack advertises the server's version so the client can report skew"
    );
    let message = ack.message.expect("nack carries a diagnostic message");
    assert!(
        message.contains(&rb_proto::CONTRACT_VERSION.to_string())
            && message.contains(&n_minus_one.to_string()),
        "diagnostic names both versions: {message}"
    );

    // After the nack the daemon closes the connection: no further frame ever
    // arrives (read yields EOF/error rather than hanging).
    let eof = tokio::time::timeout(
        Duration::from_secs(5),
        rb_proto::read_frame::<_, rb_proto::HandshakeAck>(&mut framed),
    )
    .await
    .expect("connection must be closed promptly after a version nack");
    assert!(eof.is_err(), "no frames after a version nack, got: {eof:?}");

    daemon.stop().await;
}

// Retention PRD verification e2e: seed aged + high-importance + protected +
// contested memories, then drive dry-run / apply / hard over a real socket
// and assert eligibility honors every guard. The same-uid client passes the
// hard-execute admin gate (the scrub precedent); the guardrail memories
// SURVIVE every pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retention_forget_flow_over_the_wire_respects_guards() {
    use rb_engine::MemoryBackend as _;

    let dir = tempdir();
    let socket = dir.path().join("runtime").join("sock");
    let db = dir.path().join("memory.db");
    let ns = Namespace::Project("retention-e2e".to_string());

    // Seed BEFORE the daemon starts: `remember` stamps created_at = now, so
    // aged rows must be written directly through a store handle.
    let seed = |content: &str, importance: u8, days: i64, tags: Vec<String>| {
        let mut m = rb_types::MemoryNote::new(
            ns.clone(),
            content.to_string(),
            MemoryType::Insight,
            importance,
        );
        m.created_at = chrono::Utc::now() - chrono::Duration::days(days);
        m.tags = tags;
        m
    };
    let old_low = seed("stale scratch detail", 2, 60, vec![]);
    let old_high = seed("author-vital decision", 9, 60, vec![]);
    let old_protected = seed(
        "protected by tag",
        2,
        60,
        vec!["architecture_decision".to_string()],
    );
    let contested_a = seed("contested claim", 2, 60, vec![]);
    let contested_b = seed("contradicting claim", 2, 60, vec![]);
    let young_low = seed("fresh scratch", 2, 0, vec![]);
    let (old_low_id, old_high_id, old_protected_id) = (
        old_low.id.clone(),
        old_high.id.clone(),
        old_protected.id.clone(),
    );
    let (contested_a_id, contested_b_id, young_id) = (
        contested_a.id.clone(),
        contested_b.id.clone(),
        young_low.id.clone(),
    );
    {
        let handle = rb_daemon::StoreHandle::start_with_model(
            db.clone(),
            DIM,
            "deterministic".to_string(),
            1,
        )
        .unwrap();
        for m in [
            old_low,
            old_high,
            old_protected,
            contested_a,
            contested_b,
            young_low,
        ] {
            handle.write(m, Some(vec![0.1f32; DIM])).await.unwrap();
        }
        handle
            .add_link(rb_types::MemoryLink {
                source_id: contested_a_id.clone(),
                target_id: contested_b_id.clone(),
                link_type: rb_types::LinkType::Contradicts,
                strength: 1.0,
                reason: "e2e contradiction".to_string(),
                created_at: chrono::Utc::now(),
            })
            .await
            .unwrap();
        handle.shutdown().await;
    }

    let cfg = DaemonConfig {
        socket_path: socket.clone(),
        db_path: db,
        read_pool_size: 2,
        jobs_config: rb_daemon::JobsConfig::default(),
        retention_policy: None,
        request_idle_timeout: None,
        enrich: None,
        fusion_mode: rb_engine::FusionMode::Linear,
        abstain_threshold: None,
        write_gate: rb_types::WriteGateConfig::default(),
        http: None,
    };
    let embedder = SharedEmbedder::new(DeterministicProvider::new(DIM));
    let daemon = Daemon::bind(cfg, embedder).await.unwrap();
    let (tx, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        daemon
            .run(async move {
                let _ = rx.await;
            })
            .await
            .unwrap();
    });
    for _ in 0..200 {
        if tokio::net::UnixStream::connect(&socket).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let mut client = Client::connect(&socket, ns.clone()).await.unwrap();
    let mut policy = rb_types::RetentionPolicy {
        enabled: false,
        max_age_days: Some(30),
        protected_tags: vec!["architecture_decision".to_string()],
        ..rb_types::RetentionPolicy::default()
    };

    // Dry-run works while DISABLED (read-only preview) and honors every
    // guard: exactly the old, low-importance, unprotected, uncontested row.
    let plan = client
        .forget_plan(policy.clone(), rb_types::ForgetMode::Apply)
        .await
        .unwrap();
    assert_eq!(plan.total_eligible, 1);
    assert_eq!(plan.candidates.len(), 1);
    assert_eq!(plan.candidates[0].id, old_low_id);

    // Execute while disabled: refused, nothing changed.
    let err = client
        .forget_execute(policy.clone(), rb_types::ForgetMode::Apply)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("enabled"),
        "disabled policy must refuse execution: {err}"
    );
    assert!(client
        .get(old_low_id.clone())
        .await
        .unwrap()
        .unwrap()
        .archived_at
        .is_none());

    // Enabled apply: archives the planned set — and ONLY it.
    policy.enabled = true;
    let outcome = client
        .forget_execute(policy.clone(), rb_types::ForgetMode::Apply)
        .await
        .unwrap();
    assert_eq!((outcome.archived, outcome.purged), (1, 0));
    assert!(client
        .get(old_low_id.clone())
        .await
        .unwrap()
        .unwrap()
        .archived_at
        .is_some());

    // Hard plan: the archived row is now the sole purge candidate.
    let plan = client
        .forget_plan(policy.clone(), rb_types::ForgetMode::Hard)
        .await
        .unwrap();
    assert_eq!(plan.candidates.len(), 1);
    assert_eq!(plan.candidates[0].id, old_low_id);
    assert!(plan.candidates[0].archived);

    // Hard execute (same-uid peer passes the admin gate, like scrub): purged
    // from the DB — get returns None.
    let reader = rusqlite::Connection::open(dir.path().join("memory.db")).unwrap();
    reader
        .execute_batch("BEGIN; SELECT content FROM memories")
        .unwrap();
    let mut live = Client::connect(&socket, ns.clone()).await.unwrap();
    live.subscribe().await.unwrap();
    let outcome = client
        .forget_execute(policy.clone(), rb_types::ForgetMode::Hard)
        .await
        .unwrap();
    assert_eq!((outcome.archived, outcome.purged), (0, 1));
    assert!(client.get(old_low_id.clone()).await.unwrap().is_none());
    assert!(outcome.failure.is_some() && outcome.wal_checkpoint.unwrap().busy);
    let rb_proto::SubscribeItem::Change(event) = live.recv_change().await.unwrap() else {
        panic!("missing live purge");
    };
    assert_eq!(event.id, old_low_id);
    assert_eq!(event.kind, rb_types::ChangeKind::Archived);
    let mut replay = Client::connect(&socket, ns.clone()).await.unwrap();
    replay
        .subscribe_since(Some(event.seq.unwrap() - 1))
        .await
        .unwrap();
    let rb_proto::SubscribeItem::Change(replayed) = replay.recv_change().await.unwrap() else {
        panic!("missing replayed purge");
    };
    assert_eq!((replayed.id, replayed.seq), (event.id, event.seq));
    assert!(client.retry_cleanup().await.unwrap().0.unwrap().busy);
    reader.execute_batch("COMMIT").unwrap();
    assert!(client
        .retry_cleanup()
        .await
        .unwrap()
        .0
        .unwrap()
        .complete(false));
    drop(live);
    drop(replay);

    // Every guardrail memory SURVIVED all three passes, active and intact.
    for (id, label) in [
        (&old_high_id, "importance >= floor"),
        (&old_protected_id, "protected tag"),
        (&contested_a_id, "contested (local)"),
        (&contested_b_id, "contested (far)"),
        (&young_id, "younger than max_age_days"),
    ] {
        let got = client.get(id.clone()).await.unwrap();
        assert!(
            got.is_some_and(|m| m.archived_at.is_none()),
            "{label} memory must survive the sweeps"
        );
    }

    // RET-4 visibility: the sweep is recorded even though this daemon has no
    // [retention] policy of its own (eligible gauge stays None).
    let (stats, _, _) = client.stats(None).await.unwrap();
    assert!(stats.last_forget_at.is_some(), "last-forget recorded");
    assert_eq!(stats.retention_eligible, None, "no daemon-side policy");

    drop(client);
    let _ = tx.send(());
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("daemon shutdown")
        .expect("daemon task ok");
}

// ---------------------------------------------------------------------------
// Guided review (PRD 2026-07-02 contradiction/dedup review)
// ---------------------------------------------------------------------------

/// Store one CLI-sourced memory with explicit confidence and NO tags/keywords
/// (so the composite embedding is exactly the content — identical contents
/// become cosine-1.0 near-dups under the DeterministicProvider, distinct
/// contents stay far apart).
async fn store_plain(client: &mut Client, text: &str, confidence: f32) -> rb_types::MemoryId {
    client
        .remember(
            text.to_string(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            Some(confidence),
        )
        .await
        .unwrap()
}

async fn cli_client(socket: &std::path::Path, ns: &Namespace) -> rb_types::Result<Client> {
    Client::connect_with_identity(
        socket,
        ns.clone(),
        Some(ClientIdentity {
            source: Some("cli".to_string()),
            ..Default::default()
        }),
    )
    .await
}

/// openspec `dependency-review` (group 4) over the wire: `derived_from`
/// links are stored and never move ranking; retiring or disputing a
/// dependency puts its dependents up for review;
/// recall and context mark them without moving them; keep clears the item
/// and merge is rejected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dependency_review_flags_marks_and_resolves_over_the_wire() {
    use rb_types::{DependencyEventKind, LinkType, MemoryId, ReviewAction, ReviewReason};
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("review-dependency".to_string());
    let mut client = cli_client(&daemon.socket, &ns).await.unwrap();

    let decision = client
        .remember(
            "The billing ledger uses integer cents everywhere".to_string(),
            None,
            MemoryType::ArchitectureDecision,
            8,
            vec![],
            vec![],
            vec![],
            Some(1.0),
        )
        .await
        .unwrap();
    let rounding = store_plain(
        &mut client,
        "Billing ledger rounding happens once, at invoice time",
        1.0,
    )
    .await;
    let summary = store_plain(
        &mut client,
        "Session summary: reworked the billing ledger export",
        1.0,
    )
    .await;
    let unrelated = store_plain(&mut client, "The billing ledger export runs nightly", 1.0).await;
    // A topical edge, so the graph channel has something to rank with.
    client
        .link(
            rounding.clone(),
            decision.clone(),
            LinkType::Extends,
            Some("rounding builds on the cents decision".to_string()),
        )
        .await
        .unwrap();

    let ranked = async |client: &mut Client| -> Vec<(MemoryId, f32)> {
        client
            .recall("billing ledger".to_string(), None, vec![], 10)
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.memory.id, r.score))
            .collect()
    };
    // Same memories in the same order, with the same scores. Scores carry
    // a recency term that moves in the last float digits between two
    // recalls, so they are compared to four decimal places.
    let same_ranking = |a: &[(MemoryId, f32)], b: &[(MemoryId, f32)], why: &str| {
        let ids = |list: &[(MemoryId, f32)]| list.iter().map(|x| x.0.clone()).collect::<Vec<_>>();
        assert_eq!(ids(a), ids(b), "{why}");
        for (x, y) in a.iter().zip(b) {
            assert!((x.1 - y.1).abs() < 1e-4, "{why}: {a:?} vs {b:?}");
        }
    };
    let before = ranked(&mut client).await;
    assert_eq!(before.len(), 4, "{before:?}");

    // Provenance links in every direction between the stored memories.
    for (from, to) in [
        (&summary, &decision),
        (&summary, &rounding),
        (&summary, &unrelated),
        (&unrelated, &summary),
    ] {
        client
            .link(from.clone(), to.clone(), LinkType::DerivedFrom, None)
            .await
            .unwrap();
    }
    let stored = client.get(summary.clone()).await.unwrap().unwrap();
    assert!(stored
        .links
        .iter()
        .any(|l| l.link_type == LinkType::DerivedFrom && l.target_id == decision));
    same_ranking(
        &ranked(&mut client).await,
        &before,
        "derived_from links must not change ranks or scores",
    );

    let dependency_items = async |client: &mut Client| -> Vec<rb_types::ReviewItem> {
        client
            .review_plan(None, None, None, None)
            .await
            .unwrap()
            .items
            .into_iter()
            .filter(|item| item.reason == ReviewReason::DependencyChanged)
            .collect()
    };
    assert!(dependency_items(&mut client).await.is_empty());

    // Supersede the decision: both dependents are flagged, naming it.
    let revised = client
        .remember_superseding(
            "The billing ledger uses decimal amounts with four places".to_string(),
            None,
            MemoryType::ArchitectureDecision,
            8,
            vec![],
            vec![],
            vec![],
            Some(1.0),
            decision.clone(),
        )
        .await
        .unwrap();
    let items = dependency_items(&mut client).await;
    let mut flagged: Vec<MemoryId> = items.iter().map(|i| i.members[0].id.clone()).collect();
    flagged.sort_by_key(ToString::to_string);
    let mut expected = vec![rounding.clone(), summary.clone()];
    expected.sort_by_key(ToString::to_string);
    assert_eq!(flagged, expected);
    for item in &items {
        assert_eq!(item.dependencies.len(), 1);
        assert_eq!(item.dependencies[0].id, decision);
        assert_eq!(item.dependencies[0].event, DependencyEventKind::Superseded);
    }
    // A policy request lists the queue the policy works on, without them.
    let for_policy = client
        .review_plan(
            Some(rb_types::ReviewPolicy::AutoMergeDups),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let for_policy_json = serde_json::to_string(&for_policy).unwrap();
    assert!(!for_policy_json.contains("dependency"), "{for_policy_json}");
    // No batch policy acts on these items.
    for policy in [
        rb_types::ReviewPolicy::AutoMergeDups,
        rb_types::ReviewPolicy::DemoteLowConfidence,
    ] {
        client.review_apply(policy, None, None, None).await.unwrap();
    }
    assert_eq!(dependency_items(&mut client).await.len(), 2);

    // Recall marks the two dependents and nothing else, in the order and
    // with the scores an unmarked recall of the same corpus gives.
    let results = client
        .recall("billing ledger".to_string(), None, vec![], 10)
        .await
        .unwrap();
    let marked: Vec<&MemoryId> = results
        .iter()
        .filter(|r| r.dependency_review)
        .map(|r| &r.memory.id)
        .collect();
    assert_eq!(marked.len(), 2);
    assert!(marked.contains(&&rounding) && marked.contains(&&summary));
    let order: Vec<(MemoryId, f32)> = results
        .iter()
        .map(|r| (r.memory.id.clone(), r.score))
        .collect();

    // Merge is not a way to resolve a dependency item.
    let err = client
        .resolve_review_item(
            ReviewReason::DependencyChanged,
            vec![rounding.clone()],
            ReviewAction::Merge,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidArgument(_)), "{err:?}");

    // A keep that does not say what was reviewed is refused: it would
    // acknowledge events the reviewer may never have been shown.
    let err = client
        .resolve_review_item(
            ReviewReason::DependencyChanged,
            vec![rounding.clone()],
            ReviewAction::Keep {
                bump: false,
                observations: Vec::new(),
                state: None,
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::InvalidArgument(m) if m.contains("reviewed_seq")),
        "{err:?}"
    );
    assert_eq!(dependency_items(&mut client).await.len(), 2);

    // Keep, of each item as listed, clears the item and the mark; ranking
    // is exactly what it was while the mark was shown, so the mark never
    // moved anything.
    for item in dependency_items(&mut client).await {
        assert!(item.reviewed_seq().is_some());
        let resolution = client
            .resolve_listed_item(
                &item,
                ReviewAction::Keep {
                    bump: false,
                    observations: Vec::new(),
                    state: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(resolution.action, "keep");
    }
    assert!(dependency_items(&mut client).await.is_empty());
    let unmarked = client
        .recall("billing ledger".to_string(), None, vec![], 10)
        .await
        .unwrap();
    assert!(unmarked.iter().all(|r| !r.dependency_review));
    same_ranking(
        &unmarked
            .iter()
            .map(|r| (r.memory.id.clone(), r.score))
            .collect::<Vec<_>>(),
        &order,
        "the marker must not change position or score",
    );

    // A later event flags a kept memory again: the revision is marked wrong
    // and the rounding note is linked to it.
    client
        .link(
            rounding.clone(),
            revised.clone(),
            LinkType::Implements,
            None,
        )
        .await
        .unwrap();
    client
        .feedback(revised.clone(), rb_types::FeedbackKind::Wrong)
        .await
        .unwrap();
    let again = dependency_items(&mut client).await;
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].members[0].id, rounding);
    assert_eq!(again[0].dependencies[0].id, revised);
    assert_eq!(
        again[0].dependencies[0].event,
        DependencyEventKind::MarkedWrong
    );

    // The purge warning is independent of its link and of the original log.
    let text = "Billing ledger service requires audit receipts";
    let remember = async |client: &mut Client| {
        client
            .remember(
                text.into(),
                None,
                MemoryType::ArchitectureDecision,
                8,
                vec![],
                vec![],
                vec![],
                Some(1.0),
            )
            .await
            .unwrap()
    };
    let retained = remember(&mut client).await;
    let twin = remember(&mut client).await;
    client
        .link(
            retained.clone(),
            revised.clone(),
            LinkType::DerivedFrom,
            None,
        )
        .await
        .unwrap();
    let db = rusqlite::Connection::open(daemon._dir.path().join("memory.db")).unwrap();
    db.execute(
        "UPDATE memories SET created_at=1,importance=2,base_importance=2 WHERE memory_id=?1",
        [revised.to_string()],
    )
    .unwrap();
    let out = client
        .forget_execute(
            rb_types::RetentionPolicy {
                enabled: true,
                max_age_days: Some(30),
                ..Default::default()
            },
            rb_types::ForgetMode::Hard,
        )
        .await
        .unwrap();
    assert_eq!(out.purged, 1);
    let shown = dependency_items(&mut client)
        .await
        .into_iter()
        .find(|item| item.members[0].id == retained)
        .unwrap();
    assert_eq!(shown.dependencies[0].id, revised);
    assert!(shown.dependencies[0].purged && shown.dependencies[0].summary.is_empty());
    client
        .resolve_listed_item(&shown, ReviewAction::Snooze { days: 2 }, None)
        .await
        .unwrap();
    assert!(!dependency_items(&mut client)
        .await
        .iter()
        .any(|item| item.members[0].id == retained));
    client
        .review_apply(rb_types::ReviewPolicy::AutoMergeDups, None, None, None)
        .await
        .unwrap();
    for id in [&retained, &twin] {
        assert!(client
            .get(id.clone())
            .await
            .unwrap()
            .unwrap()
            .archived_at
            .is_none());
    }
    let order = ranked(&mut client).await;
    for pending in [true, false] {
        let context = client.context().await.unwrap();
        assert_eq!(
            context
                .stable
                .iter()
                .find(|entry| entry.id == retained)
                .unwrap()
                .dependency_review,
            pending
        );
        let hits = client
            .recall("billing ledger".into(), None, vec![], 10)
            .await
            .unwrap();
        assert_eq!(
            hits.iter()
                .find(|hit| hit.memory.id == retained)
                .unwrap()
                .dependency_review,
            pending
        );
        if pending {
            client
                .resolve_listed_item(
                    &shown,
                    ReviewAction::Keep {
                        bump: false,
                        observations: vec![],
                        state: None,
                    },
                    None,
                )
                .await
                .unwrap();
        }
    }
    same_ranking(
        &order,
        &ranked(&mut client).await,
        "purge marker must not affect rank",
    );

    daemon.stop().await;
}

/// openspec `anchor-drift` tasks 3.2 and 3.3 over the wire: a drifted anchor
/// reaches the review queue, policy requests and passes leave it alone, and
/// `keep` reaffirms it only with a fresh observation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn anchor_drift_reaches_review_and_keep_reaffirms() {
    use rb_types::{AnchorObservation, AnchorStatus, ReviewAction, ReviewReason};
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("review-drift".to_string());
    let mut client = cli_client(&daemon.socket, &ns).await.unwrap();

    let captured = rb_types::content_hash(b"fn open() {}\n");
    let edited = rb_types::content_hash(b"fn open() { pool() }\n");
    let mut anchor = rb_types::MemoryAnchor::new(rb_types::AnchorKind::File, "src/db.rs").unwrap();
    anchor.file_hash = Some(captured.clone());
    let id = client
        .remember_anchored(
            "the pool is opened lazily in db.rs".to_string(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            Some(0.2), // also low-confidence, so a demote policy has it in scope
            vec![anchor.clone()],
            None,
            None,
        )
        .await
        .unwrap();
    // A near-duplicate pair gives the merge policy something to do.
    let dup_a = store_plain(&mut client, "release trains depart every Tuesday", 1.0).await;
    let dup_b = store_plain(&mut client, "release trains depart every Tuesday", 1.0).await;

    let changed = AnchorObservation::of(
        id.clone(),
        &anchor,
        AnchorStatus::Changed,
        Some(edited.clone()),
        None,
    );
    let recorded = client
        .report_anchor_observations(vec![changed.clone()], Default::default())
        .await
        .unwrap();
    assert_eq!(recorded, 1);

    let drift_items = |plan: &rb_types::ReviewPlan| -> Vec<rb_types::ReviewItem> {
        plan.items
            .iter()
            .filter(|item| item.reason == ReviewReason::AnchorChanged)
            .cloned()
            .collect()
    };

    // The queue lists the item, naming the anchor and its observation.
    let plan = client.review_plan(None, None, None, None).await.unwrap();
    let before = drift_items(&plan);
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].members[0].id, id);
    assert_eq!(before[0].drift, vec![changed.clone()]);
    assert_eq!(plan.totals.anchor_changed, 1);
    assert_eq!(
        plan.items[0].reason,
        ReviewReason::AnchorChanged,
        "drift outranks near-duplicates and low confidence: {plan:?}"
    );

    // Naming a policy selects the queue that policy works on: the preview
    // lists what the pass will consider, with no drift items in it.
    let preview = client
        .review_plan(
            Some(rb_types::ReviewPolicy::AutoMergeDups),
            None,
            Some(1),
            None,
        )
        .await
        .unwrap();
    assert!(drift_items(&preview).is_empty());
    assert_eq!(preview.totals.anchor_changed, 0);
    let preview_json = serde_json::to_string(&preview).unwrap();
    assert!(!preview_json.contains("anchor_changed"), "{preview_json}");
    assert_eq!(
        preview.planned.len(),
        1,
        "with room for one item, it is the pair the policy can merge: {preview:?}"
    );

    // Batch policies run and leave the drift item exactly as it was. The
    // one-item limit is not used up by the drift item.
    let merged = client
        .review_apply(rb_types::ReviewPolicy::AutoMergeDups, None, Some(1), None)
        .await
        .unwrap();
    assert_eq!(merged.merged, 1, "{merged:?}");
    for dup in [&dup_a, &dup_b] {
        assert!(
            client
                .get(dup.clone())
                .await
                .unwrap()
                .is_none_or(|m| m.archived_at.is_some()),
            "the pair was merged away"
        );
    }
    let demoted = client
        .review_apply(
            rb_types::ReviewPolicy::DemoteLowConfidence,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(demoted.demoted, 1, "the low-confidence item is in scope");
    let after_policies = client.review_plan(None, None, None, None).await.unwrap();
    let after = drift_items(&after_policies);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].key, before[0].key);
    assert_eq!(after[0].drift, before[0].drift);
    let stored = client.get(id.clone()).await.unwrap().unwrap();
    assert_eq!(stored.anchors[0].file_hash, Some(captured.clone()));

    // A bare keep is refused and changes nothing.
    let err = client
        .resolve_review_item(
            ReviewReason::AnchorChanged,
            vec![id.clone()],
            ReviewAction::Keep {
                bump: false,
                observations: Vec::new(),
                state: None,
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::CannotReaffirm(_)), "{err:?}");
    // So is a keep on a file that is missing.
    let missing = AnchorObservation::of(id.clone(), &anchor, AnchorStatus::Missing, None, None);
    let err = client
        .resolve_review_item(
            ReviewReason::AnchorChanged,
            vec![id.clone()],
            ReviewAction::Keep {
                bump: false,
                observations: vec![missing],
                state: None,
            },
            None,
        )
        .await
        .unwrap_err();
    let Error::CannotReaffirm(message) = &err else {
        panic!("expected cannot_reaffirm, got {err:?}");
    };
    for action in ["archive", "supersede", "re-anchor"] {
        assert!(message.contains(action), "{message}");
    }
    let still = client.review_plan(None, None, None, None).await.unwrap();
    assert_eq!(drift_items(&still).len(), 1, "the item stays in the queue");
    let stored = client.get(id.clone()).await.unwrap().unwrap();
    assert_eq!(stored.anchors[0].file_hash, Some(captured.clone()));

    // Keep with a fresh observation re-stamps the hash and clears the item.
    let resolution = client
        .resolve_review_item(
            ReviewReason::AnchorChanged,
            vec![id.clone()],
            ReviewAction::Keep {
                bump: false,
                observations: vec![changed],
                state: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(resolution.action, "keep");
    let stored = client.get(id.clone()).await.unwrap().unwrap();
    assert_eq!(stored.anchors[0].file_hash, Some(edited.clone()));
    let cleared = client.review_plan(None, None, None, None).await.unwrap();
    assert!(drift_items(&cleared).is_empty());

    // The file changes again and a client reports it: flagged again.
    let again = AnchorObservation::of(
        id.clone(),
        &stored.anchors[0],
        AnchorStatus::Changed,
        Some(rb_types::content_hash(b"fn open() { other() }\n")),
        None,
    );
    client
        .report_anchor_observations(vec![again], Default::default())
        .await
        .unwrap();
    let reflagged = client.review_plan(None, None, None, None).await.unwrap();
    assert_eq!(drift_items(&reflagged).len(), 1);

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_queue_surfaces_seeded_items_in_priority_order() {
    // PRD acceptance 1: `review` surfaces a seeded contradiction and a
    // near-dup pair in priority order; dry-run makes zero writes.
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("review-queue".to_string());
    let mut client = cli_client(&daemon.socket, &ns).await.unwrap();

    // Tier 3 first so insertion order cannot fake priority order.
    let low = store_plain(&mut client, "half remembered hunch about the cache", 0.2).await;
    // Tier 2: identical contents => cosine-1.0 twins (write-time suppression
    // is hook-gated, so both CLI writes stay live).
    let dup_a = store_plain(&mut client, "release trains depart every Tuesday", 1.0).await;
    let dup_b = store_plain(&mut client, "release trains depart every Tuesday", 1.0).await;
    // Tier 1: an explicit contradiction.
    let con_a = store_plain(
        &mut client,
        "the daemon owns exactly one writer thread",
        1.0,
    )
    .await;
    let con_b = store_plain(
        &mut client,
        "every connection writes straight to sqlite",
        1.0,
    )
    .await;
    client
        .link(
            con_a.clone(),
            con_b.clone(),
            rb_types::LinkType::Contradicts,
            Some("seeded".to_string()),
        )
        .await
        .unwrap();

    let plan = client.review_plan(None, None, None, None).await.unwrap();
    let reasons: Vec<rb_types::ReviewReason> = plan.items.iter().map(|i| i.reason).collect();
    assert_eq!(
        reasons,
        vec![
            rb_types::ReviewReason::Contradiction,
            rb_types::ReviewReason::NearDuplicate,
            rb_types::ReviewReason::LowConfidence,
        ],
        "priority order: contradictions, dups, low-confidence — got {plan:?}"
    );
    let contra_ids: Vec<&rb_types::MemoryId> =
        plan.items[0].members.iter().map(|m| &m.id).collect();
    assert!(contra_ids.contains(&&con_a) && contra_ids.contains(&&con_b));
    let dup_ids: Vec<&rb_types::MemoryId> = plan.items[1].members.iter().map(|m| &m.id).collect();
    assert!(dup_ids.contains(&&dup_a) && dup_ids.contains(&&dup_b));
    assert!(
        plan.items[1].similarity.unwrap() >= 0.95,
        "near-dup similarity rides the item"
    );
    assert_eq!(plan.items[2].members[0].id, low);
    assert_eq!(
        plan.items[2].members[0].origin_source.as_deref(),
        Some("cli"),
        "members carry provenance for the human decision"
    );
    assert!(plan.policy.is_none() && plan.planned.is_empty());

    // With a policy, the dry-run plans EXACTLY the policy's actions (the
    // shared-plan determinism the apply pass executes).
    let planned = client
        .review_plan(
            Some(rb_types::ReviewPolicy::AutoMergeDups),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(planned.policy, Some(rb_types::ReviewPolicy::AutoMergeDups));
    assert_eq!(planned.planned.len(), 1, "one dup pair to merge");
    assert_eq!(planned.planned[0].action, rb_types::ReviewAction::Merge);
    assert_eq!(planned.planned[0].key, planned.items[1].key);

    // Dry-runs made zero writes: everything is still live and unchanged.
    for id in [&low, &dup_a, &dup_b, &con_a, &con_b] {
        let m = client.get((*id).clone()).await.unwrap().unwrap();
        assert!(m.archived_at.is_none(), "{id} was mutated by a dry-run");
    }

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_apply_auto_merge_dups_merges_pair_and_feeds_history() {
    // PRD acceptance 2: `--apply --policy auto-merge-dups` merges a dup pair
    // into one superseding memory (originals archived), recording provenance
    // and feeding the history timeline.
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("review-apply".to_string());
    let mut client = cli_client(&daemon.socket, &ns).await.unwrap();

    let unequal = [
        store_plain(&mut client, "different confidence", 0.9).await,
        store_plain(&mut client, "different confidence", 0.6).await,
    ];
    let mut author = Client::connect_with_identity(
        &daemon.socket,
        ns.clone(),
        Some(ClientIdentity {
            source: Some("mcp".into()),
            session_id: Some("session".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    let dup_a = store_plain(&mut author, "retro notes live in the shared drive", 0.9).await;
    let dup_b = store_plain(&mut author, "retro notes live in the shared drive", 0.9).await;
    let con_a = store_plain(&mut client, "use tabs in this repository", 1.0).await;
    let con_b = store_plain(&mut client, "use tabs in this repository", 1.0).await;
    client
        .link(
            con_a.clone(),
            con_b.clone(),
            rb_types::LinkType::Contradicts,
            None,
        )
        .await
        .unwrap();

    let mut sub = Client::connect(&daemon.socket, ns.clone()).await.unwrap();
    sub.subscribe().await.unwrap();
    let err = client
        .resolve_review_item(
            rb_types::ReviewReason::NearDuplicate,
            vec![con_a.clone(), con_b.clone()],
            rb_types::ReviewAction::Merge,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidArgument(_)), "{err:?}");
    let outcome = client
        .review_apply(rb_types::ReviewPolicy::AutoMergeDups, None, None, None)
        .await
        .unwrap();
    assert_eq!(outcome.policy, Some(rb_types::ReviewPolicy::AutoMergeDups));
    assert_eq!(outcome.merged, 1, "one dup pair merged: {outcome:?}");
    assert_eq!(
        outcome.skipped, 1,
        "the contradiction is out of policy scope"
    );
    assert_eq!(outcome.total_items, 2);
    assert_eq!(outcome.failure, None);

    for id in unequal {
        assert!(client.get(id).await.unwrap().unwrap().archived_at.is_none());
    }

    // Both originals archived and superseded by ONE combined memory.
    let a = client.get(dup_a.clone()).await.unwrap().unwrap();
    let b = client.get(dup_b.clone()).await.unwrap().unwrap();
    assert!(a.archived_at.is_some() && b.archived_at.is_some());
    let merged_id = a.superseded_by.clone().expect("a points at the merge");
    assert_eq!(b.superseded_by, Some(merged_id.clone()), "one survivor");
    let merged = client.get(merged_id.clone()).await.unwrap().unwrap();
    assert!(merged.archived_at.is_none(), "the combined memory is live");
    assert!(
        merged
            .content
            .contains("retro notes live in the shared drive"),
        "combined content carries the originals"
    );
    assert!(
        (merged.confidence - 0.9).abs() < 1e-6,
        "merge keeps the common confidence, got {}",
        merged.confidence
    );
    assert_eq!(
        merged.origin_source.as_deref(),
        Some("mcp"),
        "the reviewer must not replace the author's provenance"
    );
    assert_eq!(merged.session_id, a.session_id);
    assert_eq!(merged.origin_channel, a.origin_channel);
    assert_eq!(merged.trust_class, a.trust_class);
    assert_eq!(merged.summary, a.summary);

    // The contradiction pair is untouched.
    for id in [&con_a, &con_b] {
        let m = client.get((*id).clone()).await.unwrap().unwrap();
        assert!(m.archived_at.is_none() && m.contested);
    }

    // History (PRD 5 integration): the original's timeline walks forward to
    // the merged memory.
    let history = client.history(dup_a.clone(), None).await.unwrap();
    let chain_ids: Vec<&rb_types::MemoryId> = history.chain.iter().map(|e| &e.id).collect();
    assert!(
        chain_ids.contains(&&merged_id),
        "the merge shows up in the supersede chain: {history:?}"
    );

    let created = next_change(&mut sub).await;
    let first = next_change(&mut sub).await;
    let second = next_change(&mut sub).await;
    assert_eq!(created.kind, rb_types::ChangeKind::Created);
    assert_eq!(created.id, merged_id);
    assert_eq!(first.kind, rb_types::ChangeKind::Archived);
    assert_eq!(second.kind, rb_types::ChangeKind::Archived);
    assert!(
        first.id != second.id
            && [&first.id, &second.id].contains(&&dup_a)
            && [&first.id, &second.id].contains(&&dup_b)
    );
    let db = rusqlite::Connection::open(daemon._dir.path().join("memory.db")).unwrap();
    for (event, op) in [
        (&created, "insert"),
        (&first, "supersede"),
        (&second, "supersede"),
    ] {
        let (id, kind): (String, String) = db
            .query_row(
                "SELECT memory_id, op FROM memory_oplog WHERE seq=?1",
                [event.seq.unwrap()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((id, kind.as_str()), (event.id.to_string(), op));
    }
    let actor: String = db.query_row("SELECT json_extract(details,'$.actor.source') FROM memory_oplog WHERE op='review_resolve'",[],|r| r.get(0)).unwrap();
    assert_eq!(actor, "cli");
    assert!(client
        .history(dup_b, None)
        .await
        .unwrap()
        .chain
        .iter()
        .any(|entry| entry.id == merged_id));
    let repeated = client
        .review_apply(rb_types::ReviewPolicy::AutoMergeDups, None, None, None)
        .await
        .unwrap();
    assert_eq!(repeated.merged, 0);
    assert_eq!(repeated.failure, None);
    let sentinel = store_plain(&mut client, "event fence", 1.0).await;
    assert_eq!(
        next_change(&mut sub).await.id,
        sentinel,
        "no extra mutation events"
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_resolve_actions_apply_atomically_over_the_wire() {
    // PRD acceptance 3/4: interactive per-item actions apply atomically;
    // snoozed items do not reappear.
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("review-resolve".to_string());
    let mut client = cli_client(&daemon.socket, &ns).await.unwrap();

    let con_a = store_plain(&mut client, "deploy on fridays is fine", 0.8).await;
    let con_b = store_plain(&mut client, "never deploy on fridays", 0.8).await;
    client
        .link(
            con_a.clone(),
            con_b.clone(),
            rb_types::LinkType::Contradicts,
            None,
        )
        .await
        .unwrap();
    let low = store_plain(&mut client, "possibly the cache is per host", 0.2).await;

    // keep --bump nudges every member up by the documented delta.
    let resolution = client
        .resolve_review_item(
            rb_types::ReviewReason::Contradiction,
            vec![con_a.clone(), con_b.clone()],
            rb_types::ReviewAction::Keep {
                bump: true,
                observations: Vec::new(),
                state: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(resolution.action, "keep");
    assert_eq!(resolution.confidence.len(), 2);
    for mc in &resolution.confidence {
        assert!(
            (mc.confidence - 0.85).abs() < 1e-6,
            "0.8 + 0.05 bump, got {}",
            mc.confidence
        );
    }
    let bumped = client.get(con_a.clone()).await.unwrap().unwrap();
    assert!((bumped.confidence - 0.85).abs() < 1e-6, "bump persisted");

    // demote lowers the target's confidence by the documented step.
    let resolution = client
        .resolve_review_item(
            rb_types::ReviewReason::LowConfidence,
            vec![low.clone()],
            rb_types::ReviewAction::Demote { id: low.clone() },
            None,
        )
        .await
        .unwrap();
    assert_eq!(resolution.action, "demote");
    let demoted = client.get(low.clone()).await.unwrap().unwrap();
    assert!(
        (demoted.confidence - 0.05).abs() < 1e-6,
        "0.2 - 0.15 step, got {}",
        demoted.confidence
    );

    // archive soft-deletes the chosen loser and leaves the winner live.
    let resolution = client
        .resolve_review_item(
            rb_types::ReviewReason::Contradiction,
            vec![con_a.clone(), con_b.clone()],
            rb_types::ReviewAction::Archive { id: con_b.clone() },
            None,
        )
        .await
        .unwrap();
    assert_eq!(resolution.action, "archive");
    let loser = client.get(con_b.clone()).await.unwrap().unwrap();
    assert!(loser.archived_at.is_some(), "loser archived");
    let winner = client.get(con_a.clone()).await.unwrap().unwrap();
    assert!(winner.archived_at.is_none(), "winner untouched");

    // snooze hides the remaining low-confidence item from the queue.
    let before = client.review_plan(None, None, None, None).await.unwrap();
    assert!(
        before
            .items
            .iter()
            .any(|i| i.reason == rb_types::ReviewReason::LowConfidence),
        "low-confidence item present before snooze: {before:?}"
    );
    let resolution = client
        .resolve_review_item(
            rb_types::ReviewReason::LowConfidence,
            vec![low.clone()],
            rb_types::ReviewAction::Snooze { days: 3 },
            None,
        )
        .await
        .unwrap();
    assert_eq!(resolution.action, "snooze");
    let until = resolution.snoozed_until.expect("expiry returned");
    assert!(until > chrono::Utc::now().timestamp());
    let after = client.review_plan(None, None, None, None).await.unwrap();
    assert!(
        after
            .items
            .iter()
            .all(|i| i.reason != rb_types::ReviewReason::LowConfidence),
        "snoozed item must not reappear: {after:?}"
    );
    assert_eq!(after.totals.snoozed, 1);

    // Fail-closed validation: malformed resolutions never mutate.
    let err = client
        .resolve_review_item(
            rb_types::ReviewReason::NearDuplicate,
            vec![con_a.clone()],
            rb_types::ReviewAction::Merge,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidArgument(_)), "{err:?}");
    let outsider = store_plain(&mut client, "an unrelated bystander", 1.0).await;
    let err = client
        .resolve_review_item(
            rb_types::ReviewReason::Contradiction,
            vec![con_a.clone(), con_b.clone()],
            rb_types::ReviewAction::Archive { id: outsider },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidArgument(_)), "{err:?}");

    // Namespace isolation: a foreign-namespace member fails closed (NotFound
    // at the daemon, surfaced as a wire error the client maps to
    // Error::Storage — the update/delete isolation convention) and nothing
    // is written.
    let other = Namespace::Project("review-resolve-other".to_string());
    let mut foreign_client = cli_client(&daemon.socket, &other).await.unwrap();
    let foreign = store_plain(&mut foreign_client, "foreign namespace memory", 1.0).await;
    let err = client
        .resolve_review_item(
            rb_types::ReviewReason::LowConfidence,
            vec![foreign.clone()],
            rb_types::ReviewAction::Archive {
                id: foreign.clone(),
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Storage(msg) if msg.contains("not found")),
        "foreign-namespace resolve must fail closed, got {err:?}"
    );
    let untouched = foreign_client.get(foreign).await.unwrap().unwrap();
    assert!(untouched.archived_at.is_none());

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_execute_requires_policy_and_absent_dry_run_previews() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("review-gate".to_string());
    let mut client = cli_client(&daemon.socket, &ns).await.unwrap();
    store_plain(&mut client, "just one memory", 0.2).await;

    // Raw frame path (an old or hand-rolled client): executing without a
    // policy is refused — REV-3 requires an explicit policy filter.
    let stream = tokio::net::UnixStream::connect(&daemon.socket)
        .await
        .unwrap();
    let mut framed = rb_proto::bounded_framed(stream);
    rb_proto::write_frame(
        &mut framed,
        &rb_proto::Handshake {
            contract_version: rb_proto::CONTRACT_VERSION,
            namespace: ns.clone(),
            identity: None,
        },
    )
    .await
    .unwrap();
    let ack: rb_proto::HandshakeAck = rb_proto::read_frame(&mut framed).await.unwrap();
    assert!(ack.ok);

    let raw: serde_json::Value = serde_json::json!({"op": "Review", "dry_run": false});
    rb_proto::write_frame(&mut framed, &raw).await.unwrap();
    let resp: rb_proto::Response = rb_proto::read_frame(&mut framed).await.unwrap();
    match resp {
        rb_proto::Response::Error { kind, message } => {
            assert_eq!(kind, "invalid_argument", "{message}");
            assert!(message.contains("policy"), "{message}");
        }
        other => panic!("execute without a policy must be refused, got {other:?}"),
    }

    // A frame with NO dry_run key at all must PREVIEW (the serde default),
    // never execute.
    let raw: serde_json::Value = serde_json::json!({"op": "Review"});
    rb_proto::write_frame(&mut framed, &raw).await.unwrap();
    let resp: rb_proto::Response = rb_proto::read_frame(&mut framed).await.unwrap();
    match resp {
        rb_proto::Response::ReviewPlanned { plan } => {
            assert_eq!(plan.totals.low_confidence, 1);
        }
        other => panic!("an absent dry_run must preview, got {other:?}"),
    }

    daemon.stop().await;
}

/// Delegates to the DeterministicProvider until the test ARMS a bounded
/// document-embed budget; once the budget is spent every further document
/// embed fails — injecting a mid-batch failure between two planned merges.
struct ArmableFailingProvider {
    inner: DeterministicProvider,
    budget: std::sync::Arc<std::sync::atomic::AtomicI64>,
}

#[async_trait::async_trait]
impl rb_embed::EmbeddingProvider for ArmableFailingProvider {
    fn model_id(&self) -> &str {
        self.inner.model_id()
    }

    fn dim(&self) -> usize {
        DIM
    }

    async fn embed(
        &self,
        texts: &[String],
        kind: rb_embed::EmbedKind,
    ) -> rb_types::Result<Vec<Vec<f32>>> {
        if kind == rb_embed::EmbedKind::Document
            && self
                .budget
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst)
                <= 0
        {
            return Err(Error::Embedding(
                "document embed outage (injected)".to_string(),
            ));
        }
        self.inner.embed(texts, kind).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_apply_reports_partial_outcome_on_mid_batch_failure() {
    // The ForgetOutcome shape (PR #60): completed per-item work is never
    // disowned by a mid-batch failure — the first merge stays committed, the
    // failure is reported, and the pass is re-runnable.
    let budget = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(i64::MAX));
    let embedder = SharedEmbedder::new(ArmableFailingProvider {
        inner: DeterministicProvider::new(DIM),
        budget: std::sync::Arc::clone(&budget),
    });
    let daemon = RunningDaemon::start_with_embedder(2, embedder).await;
    let ns = Namespace::Project("review-partial".to_string());
    let mut client = cli_client(&daemon.socket, &ns).await.unwrap();

    // Two independent dup pairs => two planned merges, in deterministic
    // (oldest-anchor-first) order.
    let a1 = store_plain(&mut client, "standups happen at nine thirty", 1.0).await;
    let a2 = store_plain(&mut client, "standups happen at nine thirty", 1.0).await;
    let b1 = store_plain(&mut client, "the staging box lives in the closet", 1.0).await;
    let b2 = store_plain(&mut client, "the staging box lives in the closet", 1.0).await;

    // Arm the outage: exactly ONE more document embed may succeed (the first
    // merge's combined memory); the second merge's embed fails.
    budget.store(1, std::sync::atomic::Ordering::SeqCst);

    let outcome = client
        .review_apply(rb_types::ReviewPolicy::AutoMergeDups, None, None, None)
        .await
        .unwrap();
    assert_eq!(outcome.merged, 1, "the first merge committed: {outcome:?}");
    let failure = outcome
        .failure
        .expect("the second merge's failure is reported");
    assert!(failure.contains("injected"), "{failure}");

    // Exactly ONE pair merged (which one is timing-dependent: seeds written
    // within the same unix second tie on created_at, so the anchor order
    // falls to the random-id tiebreak), and the other pair is fully intact.
    let mut merged_pairs = 0;
    for (x, y) in [(&a1, &a2), (&b1, &b2)] {
        let first = client.get((*x).clone()).await.unwrap().unwrap();
        let second = client.get((*y).clone()).await.unwrap().unwrap();
        if first.superseded_by.is_some() {
            merged_pairs += 1;
            assert!(
                first.archived_at.is_some() && second.archived_at.is_some(),
                "a merged pair archives both originals"
            );
            assert_eq!(
                second.superseded_by, first.superseded_by,
                "both originals point at the one combined memory"
            );
        } else {
            assert!(
                first.archived_at.is_none()
                    && second.archived_at.is_none()
                    && second.superseded_by.is_none(),
                "the failed merge left its pair untouched"
            );
        }
    }
    assert_eq!(merged_pairs, 1, "completed merge stays committed");

    // Disarm: the pass is re-runnable and converges.
    budget.store(i64::MAX, std::sync::atomic::Ordering::SeqCst);
    let outcome = client
        .review_apply(rb_types::ReviewPolicy::AutoMergeDups, None, None, None)
        .await
        .unwrap();
    assert_eq!(outcome.merged, 1, "re-run completes the remaining pair");
    assert_eq!(outcome.failure, None);

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_merges_of_the_same_pair_resolve_exactly_once() {
    // PR #63 CRITICAL: two concurrent resolutions of the same pair (e.g. an
    // interactive session racing a policy sweep) must never split the chain.
    // The whole merge is ONE writer transaction, so the loser re-validates
    // inside its own tx, finds the members claimed, and fails with the
    // distinct stale-plan error while the winner's chain stays single.
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("review-race".to_string());
    let mut seeder = cli_client(&daemon.socket, &ns).await.unwrap();
    let a = store_plain(&mut seeder, "the same fact twice", 1.0).await;
    let b = store_plain(&mut seeder, "the same fact twice", 1.0).await;

    let mut c1 = cli_client(&daemon.socket, &ns).await.unwrap();
    let mut c2 = cli_client(&daemon.socket, &ns).await.unwrap();
    let ids = vec![a.clone(), b.clone()];
    let (r1, r2) = tokio::join!(
        c1.resolve_review_item(
            rb_types::ReviewReason::NearDuplicate,
            ids.clone(),
            rb_types::ReviewAction::Merge,
            None,
        ),
        c2.resolve_review_item(
            rb_types::ReviewReason::NearDuplicate,
            ids.clone(),
            rb_types::ReviewAction::Merge,
            None,
        ),
    );
    let (ok, err) = match (r1, r2) {
        (Ok(ok), Err(err)) | (Err(err), Ok(ok)) => (ok, err),
        (Ok(x), Ok(y)) => panic!("BOTH merges succeeded — split chain: {x:?} / {y:?}"),
        (Err(x), Err(y)) => panic!("both merges failed: {x:?} / {y:?}"),
    };
    assert!(
        matches!(err, Error::StalePlan(_)),
        "the loser gets the distinct stale-plan error, got {err:?}"
    );
    let merged_id = ok.merged_into.expect("winner reports the combined id");

    // Single, consistent chain: both originals point at the ONE combined
    // memory; exactly one combined row is live.
    let a_row = seeder.get(a).await.unwrap().unwrap();
    let b_row = seeder.get(b).await.unwrap().unwrap();
    assert_eq!(a_row.superseded_by, Some(merged_id.clone()));
    assert_eq!(b_row.superseded_by, Some(merged_id.clone()));
    assert!(a_row.archived_at.is_some() && b_row.archived_at.is_some());
    let live: Vec<_> = seeder.list(None, 50).await.unwrap();
    assert_eq!(
        live.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
        vec![merged_id],
        "exactly one live memory: the winner's combined row"
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resolve_revalidates_the_planned_relationship() {
    // PR #63 HIGH (TOCTOU): a Resolve must prove the (reason, ids) claim at
    // resolve time — the wire must not accept Merge for two arbitrary active
    // ids, a broken contradiction, or a pair someone already resolved.
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("review-stale".to_string());
    let mut client = cli_client(&daemon.socket, &ns).await.unwrap();

    // Merge of two DISTINCT (non-near-dup) actives: stale plan, no writes.
    let x = store_plain(&mut client, "topic one entirely", 1.0).await;
    let y = store_plain(&mut client, "a different topic altogether", 1.0).await;
    let err = client
        .resolve_review_item(
            rb_types::ReviewReason::NearDuplicate,
            vec![x.clone(), y.clone()],
            rb_types::ReviewAction::Merge,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::StalePlan(_)), "{err:?}");
    for id in [&x, &y] {
        let m = client.get((*id).clone()).await.unwrap().unwrap();
        assert!(m.archived_at.is_none() && m.superseded_by.is_none());
    }

    // Merge after a member was resolved (archived): stale plan.
    let d1 = store_plain(&mut client, "duplicated remark", 1.0).await;
    let d2 = store_plain(&mut client, "duplicated remark", 1.0).await;
    client.delete(d2.clone()).await.unwrap();
    let err = client
        .resolve_review_item(
            rb_types::ReviewReason::NearDuplicate,
            vec![d1.clone(), d2.clone()],
            rb_types::ReviewAction::Merge,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::StalePlan(_)), "{err:?}");

    // A contradiction action after the pair stopped contradicting (one side
    // archived): stale plan, nothing mutated.
    let c1 = store_plain(&mut client, "always squash merge", 0.8).await;
    let c2 = store_plain(&mut client, "never squash merge", 0.8).await;
    client
        .link(
            c1.clone(),
            c2.clone(),
            rb_types::LinkType::Contradicts,
            None,
        )
        .await
        .unwrap();
    client.delete(c2.clone()).await.unwrap();
    let err = client
        .resolve_review_item(
            rb_types::ReviewReason::Contradiction,
            vec![c1.clone(), c2.clone()],
            rb_types::ReviewAction::Keep {
                bump: true,
                observations: Vec::new(),
                state: None,
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::StalePlan(_)), "{err:?}");
    let untouched = client.get(c1.clone()).await.unwrap().unwrap();
    assert!(
        (untouched.confidence - 0.8).abs() < 1e-6,
        "the stale keep-bump must not nudge confidence"
    );

    // Merge on a Contradiction item is rejected outright (reason-restricted).
    let e1 = store_plain(&mut client, "tabs are correct", 1.0).await;
    let e2 = store_plain(&mut client, "spaces are correct", 1.0).await;
    client
        .link(
            e1.clone(),
            e2.clone(),
            rb_types::LinkType::Contradicts,
            None,
        )
        .await
        .unwrap();
    let err = client
        .resolve_review_item(
            rb_types::ReviewReason::Contradiction,
            vec![e1, e2],
            rb_types::ReviewAction::Merge,
            None,
        )
        .await
        .unwrap_err();
    match &err {
        Error::InvalidArgument(msg) => {
            assert!(msg.contains("near-duplicate"), "{msg}");
        }
        other => panic!("merge on a contradiction must be invalid, got {other:?}"),
    }

    daemon.stop().await;
}

mod live_repository_state {
    use super::*;
    use rb_types::{AnchorKind, MemoryAnchor, MemoryId, RepoSnapshot};
    use std::path::Path;

    const DECISION: &str = "Use one bounded repository snapshot for each project context.";

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn committed_repository() -> (tempfile::TempDir, String) {
        let repo = tempdir();
        git(repo.path(), &["init"]);
        std::fs::write(repo.path().join("tracked.txt"), "original\n").unwrap();
        git(repo.path(), &["add", "tracked.txt"]);
        git(repo.path(), &["commit", "-m", "initial"]);
        let head = git(repo.path(), &["rev-parse", "HEAD"]);
        (repo, head)
    }

    async fn remember(client: &mut Client, head: &str) -> MemoryId {
        client
            .remember_anchored(
                DECISION.to_string(),
                None,
                MemoryType::ArchitectureDecision,
                9,
                vec![],
                vec![],
                vec![],
                Some(1.0),
                vec![MemoryAnchor::new(AnchorKind::Commit, head).unwrap()],
                None,
                None,
            )
            .await
            .unwrap()
    }

    async fn assert_projection(
        client: &mut Client,
        id: &MemoryId,
        expected: Option<RepoSnapshot>,
        stale: bool,
    ) {
        let context = client.context().await.unwrap();
        assert_eq!(context.repo_state, expected);
        let entry = context
            .stable
            .iter()
            .find(|entry| &entry.id == id)
            .expect("context retains the anchored decision with its current stale label");
        assert_eq!(
            entry.stale, stale,
            "context must use current repository state"
        );
        let results = client
            .recall(DECISION.to_string(), None, vec![], 10)
            .await
            .unwrap();
        let result = results
            .iter()
            .find(|result| &result.memory.id == id)
            .expect("recall retains the anchored decision with its current stale label");
        assert_eq!(
            result.stale, stale,
            "recall must use current repository state"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn connected_client_observes_head_tracked_changes_and_probe_failure() {
        let daemon = RunningDaemon::start(2).await;
        let (repo, head) = committed_repository();
        let mut client = Client::connect_with_identity(
            &daemon.socket,
            Namespace::Project("live-repository-state".to_string()),
            Some(ClientIdentity {
                source: Some("mcp".to_string()),
                cwd: Some(repo.path().to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        let id = remember(&mut client, &head).await;
        assert_projection(&mut client, &id, Some(RepoSnapshot::at(&head)), false).await;

        std::fs::write(repo.path().join("untracked.txt"), "not state-bound\n").unwrap();
        assert_projection(&mut client, &id, Some(RepoSnapshot::at(&head)), false).await;

        git(repo.path(), &["commit", "--allow-empty", "-m", "next HEAD"]);
        let moved_head = git(repo.path(), &["rev-parse", "HEAD"]);
        assert_ne!(moved_head, head);
        assert_projection(&mut client, &id, Some(RepoSnapshot::at(&moved_head)), true).await;

        git(repo.path(), &["checkout", "--detach", &head]);
        assert_projection(&mut client, &id, Some(RepoSnapshot::at(&head)), false).await;
        std::fs::write(repo.path().join("tracked.txt"), "modified\n").unwrap();
        let dirty = RepoSnapshot {
            head: Some(head.clone()),
            clean_worktree: false,
        };
        assert_projection(&mut client, &id, Some(dirty.clone()), true).await;
        git(repo.path(), &["add", "tracked.txt"]);
        assert_projection(&mut client, &id, Some(dirty), true).await;
        std::fs::write(repo.path().join("tracked.txt"), "original\n").unwrap();
        git(repo.path(), &["add", "tracked.txt"]);
        assert_projection(&mut client, &id, Some(RepoSnapshot::at(&head)), false).await;

        // A fatal probe must not reuse prior state or treat every nonzero exit as dirty.
        std::fs::write(repo.path().join(".git/index"), "invalid git index\n").unwrap();
        assert_projection(&mut client, &id, None, false).await;
        drop(client);
        daemon.stop().await;
    }

    /// openspec `anchor-drift` task 3.1: verified file content decides
    /// staleness when it was observed at the current state, and the commit
    /// rule decides otherwise.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn verified_anchors_decide_staleness_at_the_current_state() {
        use rb_types::{AnchorObservation, AnchorStatus, ObservedRepoState, StaleReason};
        let daemon = RunningDaemon::start(2).await;
        let (repo, head) = committed_repository();
        let mut client = Client::connect_with_identity(
            &daemon.socket,
            Namespace::Project("verified-anchor-staleness".to_string()),
            Some(ClientIdentity {
                source: Some("mcp".to_string()),
                cwd: Some(repo.path().to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        let original = rb_types::content_hash(b"original\n");
        let mut file = MemoryAnchor::new(AnchorKind::File, "tracked.txt").unwrap();
        file.file_hash = Some(original.clone());
        let id = client
            .remember_anchored(
                DECISION.to_string(),
                None,
                MemoryType::ArchitectureDecision,
                9,
                vec![],
                vec![],
                vec![],
                Some(1.0),
                vec![
                    MemoryAnchor::new(AnchorKind::Commit, &head).unwrap(),
                    file.clone(),
                ],
                None,
                None,
            )
            .await
            .unwrap();
        let reason = async |client: &mut Client| {
            let results = client
                .recall(DECISION.to_string(), None, vec![], 10)
                .await
                .unwrap();
            let hit = results.iter().find(|r| r.memory.id == id).unwrap();
            assert_eq!(hit.stale, hit.stale_reason.is_some());
            let context = client.context().await.unwrap();
            let entry = context.stable.iter().find(|e| e.id == id).unwrap();
            assert_eq!(entry.stale, hit.stale, "context and recall agree");
            hit.stale_reason
        };
        let report = async |client: &mut Client, status: AnchorStatus, at: &str| {
            let current = match status {
                AnchorStatus::Unchanged => Some(original.clone()),
                AnchorStatus::Changed => Some(rb_types::content_hash(b"edited\n")),
                AnchorStatus::Missing => None,
            };
            let observation = AnchorObservation::of(id.clone(), &file, status, current, None);
            let recorded = client
                .report_anchor_observations(
                    vec![observation],
                    ObservedRepoState {
                        head_commit: Some(at.to_string()),
                        worktree_clean: true,
                    },
                )
                .await
                .unwrap();
            assert_eq!(recorded, 1);
        };

        // An unrelated commit moves HEAD past the commit anchor.
        git(repo.path(), &["commit", "--allow-empty", "-m", "unrelated"]);
        let moved = git(repo.path(), &["rev-parse", "HEAD"]);
        assert_eq!(
            reason(&mut client).await,
            Some(StaleReason::RepoStateChanged),
            "no observation yet: the commit rule decides"
        );

        // Observed unchanged at the new HEAD: not stale despite the commit.
        report(&mut client, AnchorStatus::Unchanged, &moved).await;
        assert_eq!(reason(&mut client).await, None);

        // Observed changed at the current HEAD: stale, and it says why.
        report(&mut client, AnchorStatus::Changed, &moved).await;
        assert_eq!(reason(&mut client).await, Some(StaleReason::AnchorChanged));
        report(&mut client, AnchorStatus::Missing, &moved).await;
        assert_eq!(reason(&mut client).await, Some(StaleReason::AnchorChanged));

        // Reaffirming without a repository state clears the drift but claims
        // nothing about this state, so the commit rule decides again.
        let keep = async |client: &mut Client, state: Option<ObservedRepoState>| {
            let edited = rb_types::content_hash(b"edited\n");
            let fresh =
                AnchorObservation::of(id.clone(), &file, AnchorStatus::Changed, Some(edited), None);
            client
                .resolve_review_item(
                    rb_types::ReviewReason::AnchorChanged,
                    vec![id.clone()],
                    rb_types::ReviewAction::Keep {
                        bump: false,
                        observations: vec![fresh],
                        state,
                    },
                    None,
                )
                .await
                .unwrap();
        };
        report(&mut client, AnchorStatus::Changed, &moved).await;
        keep(&mut client, None).await;
        assert_eq!(
            reason(&mut client).await,
            Some(StaleReason::RepoStateChanged)
        );
        // Reaffirming with the state the files were read in counts at once:
        // no verification pass is needed before recall trusts the memory.
        report(&mut client, AnchorStatus::Changed, &moved).await;
        keep(
            &mut client,
            Some(ObservedRepoState {
                head_commit: Some(moved.clone()),
                worktree_clean: true,
            }),
        )
        .await;
        assert_eq!(reason(&mut client).await, None);

        // An observation from an earlier HEAD proves nothing about this one.
        report(&mut client, AnchorStatus::Unchanged, &head).await;
        assert_eq!(
            reason(&mut client).await,
            Some(StaleReason::RepoStateChanged)
        );

        // Back at the anchored commit the old observation matches again.
        git(repo.path(), &["checkout", "--detach", &head]);
        assert_eq!(reason(&mut client).await, None);
        drop(client);
        daemon.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn absent_invalid_and_unresolvable_cwds_remain_unknown() {
        let daemon = RunningDaemon::start(2).await;
        let (_anchored_repo, head) = committed_repository();
        let nonrepo = tempdir();
        let unborn = tempdir();
        git(unborn.path(), &["init"]);
        let file = nonrepo.path().join("not-a-directory");
        std::fs::write(&file, "not a repository\n").unwrap();
        let cases = [
            None,
            Some(".".to_string()),
            Some(
                nonrepo
                    .path()
                    .join("missing")
                    .to_string_lossy()
                    .into_owned(),
            ),
            Some(file.to_string_lossy().into_owned()),
            Some(nonrepo.path().to_string_lossy().into_owned()),
            Some(unborn.path().to_string_lossy().into_owned()),
        ];
        for (index, cwd) in cases.into_iter().enumerate() {
            let mut client = Client::connect_with_identity(
                &daemon.socket,
                Namespace::Project(format!("unknown-repository-state-{index}")),
                Some(ClientIdentity {
                    source: Some("mcp".to_string()),
                    cwd,
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
            let id = remember(&mut client, &head).await;
            assert_projection(&mut client, &id, None, false).await;
        }
        daemon.stop().await;
    }
}

/// Store "content" under `request_id` with the given tags; returns the id and
/// whether the daemon answered it as a replay.
async fn remember_keyed(
    client: &mut Client,
    request_id: &str,
    content: &str,
    tags: &[&str],
    importance: u8,
) -> Result<(rb_types::MemoryId, bool), Error> {
    client.set_next_request_id(request_id.to_string())?;
    let id = client
        .remember(
            content.to_string(),
            None,
            MemoryType::Insight,
            importance,
            vec![],
            tags.iter().map(|t| t.to_string()).collect(),
            vec![],
            None,
        )
        .await?;
    Ok((id, client.last_remember_replayed()))
}

fn decision_write(
    request_id: &str,
    content: &str,
    supersedes: Option<rb_types::MemoryId>,
) -> rb_types::DecisionWrite {
    rb_types::DecisionWrite {
        choice_key: "Database/Production".into(),
        content: content.into(),
        rationale: "Requires durable transactions".into(),
        file: ranged_anchors(1).pop().unwrap(),
        request_id: request_id.into(),
        supersedes,
    }
}

async fn send_decision(client: &mut Client, write: &rb_types::DecisionWrite) -> rb_proto::Response {
    client
        .request(rb_proto::Request::Decision(rb_types::Decision::Write(
            write.clone(),
        )))
        .await
        .unwrap()
}

async fn mcp_writer(daemon: &RunningDaemon, ns: &Namespace) -> Client {
    Client::connect_with_identity(
        &daemon.socket,
        ns.clone(),
        Some(ClientIdentity {
            source: Some("mcp".into()),
            agent: Some("writer".into()),
            session_id: Some("session".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hook_recovery_never_adopts_a_decision_or_retires_a_newly_keyed_summary() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("fold-identity".into());
    let mut cli = cli_client(&daemon.socket, &ns).await.unwrap();
    let connect = |session: &str| {
        Client::connect_with_identity(
            &daemon.socket,
            ns.clone(),
            Some(ClientIdentity {
                source: Some("hook".into()),
                session_id: Some(session.into()),
                agent: Some("omp".into()),
                ..Default::default()
            }),
        )
    };
    let mut hook = connect("my-session").await.unwrap();
    let tags = ["hook", "session-summary"];
    let receipt = |key: &str| rb_proto::Request::FoldReceipt {
        request_id: key.into(),
    };
    assert!(matches!(
        hook.request(receipt("fold-1")).await.unwrap(),
        rb_proto::Response::FoldReceipt { id: None }
    ));
    assert!(
        matches!(cli.request(receipt("fold-1")).await.unwrap(), rb_proto::Response::Error {kind,..} if kind == "permission_denied")
    );
    let fold = rb_types::derived_request_id(&["my-session", "session_end", "0"]);
    let rb_proto::Response::Remembered { id: decision, .. } =
        send_decision(&mut cli, &decision_write(&fold, "Use SQLite", None)).await
    else {
        unreachable!()
    };
    assert!(matches!(
        remember_keyed(&mut hook, &fold, "changed", &tags, 5).await,
        Err(Error::RequestIdReused {
            memory_id: None,
            ..
        })
    ));
    let (id, _) = remember_keyed(&mut hook, "fold-1", "one", &tags, 5)
        .await
        .unwrap();
    assert!(
        matches!(hook.request(receipt("fold-1")).await.unwrap(), rb_proto::Response::FoldReceipt {id:Some(found)} if found==id)
    );
    assert!(matches!(
        hook.request(receipt(&fold)).await.unwrap(),
        rb_proto::Response::FoldReceipt { id: None }
    ));
    assert!(
        matches!(remember_keyed(&mut hook,"fold-1","two",&tags,5).await,
        Err(Error::RequestIdReused {memory_id:Some(prior),..}) if prior==id)
    );
    for (project, agent) in [
        (ns.clone(), "codex"),
        (Namespace::Project("other".into()), "omp"),
    ] {
        let mut foreign = Client::connect_with_identity(
            &daemon.socket,
            project,
            Some(ClientIdentity {
                source: Some("hook".into()),
                session_id: Some("my-session".into()),
                agent: Some(agent.into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert!(matches!(
            foreign.request(receipt("fold-1")).await.unwrap(),
            rb_proto::Response::FoldReceipt { id: None }
        ));
    }
    let mut other = connect("other-session").await.unwrap();
    assert!(matches!(
        other.request(receipt("fold-1")).await.unwrap(),
        rb_proto::Response::FoldReceipt { id: None }
    ));
    assert!(matches!(
        remember_keyed(&mut other, "fold-1", "two", &tags, 5).await,
        Err(Error::RequestIdReused {
            memory_id: None,
            ..
        })
    ));
    cli.update(
        id.clone(),
        MemoryUpdates {
            choice_key: Some(Some("runtime".into())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        hook.request(receipt("fold-1")).await.unwrap(),
        rb_proto::Response::FoldReceipt { id: None }
    ));
    for holder in [id, decision] {
        assert!(matches!(
            hook.remember_superseding(
                "new summary".into(),
                None,
                MemoryType::Insight,
                5,
                vec![],
                vec!["session-summary".into()],
                vec![],
                None,
                holder.clone()
            )
            .await,
            Err(Error::StalePlan(_))
        ));
        assert!(matches!(
            hook.delete(holder.clone()).await,
            Err(Error::StalePlan(_))
        ));
        let live = cli.get(holder).await.unwrap().unwrap();
        assert!(
            live.archived_at.is_none() && live.superseded_by.is_none() && live.choice_key.is_some()
        );
    }
    assert_eq!(cli.list(None, 10).await.unwrap().len(), 2);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decision_clients_race_one_receipt_and_one_successor_over_uds() {
    use rb_proto::Response;
    use rb_types::ChangeKind;
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("decision-race".into());
    let mut cli = cli_client(&daemon.socket, &ns).await.unwrap();
    let mut mcp = mcp_writer(&daemon, &ns).await;
    let mut sub = Client::connect(&daemon.socket, ns.clone()).await.unwrap();
    sub.subscribe().await.unwrap();
    let create = decision_write("a", "Use SQLite", None);
    let (one, two) = tokio::join!(
        send_decision(&mut cli, &create),
        send_decision(&mut mcp, &create)
    );
    let (
        Response::Remembered {
            id: a,
            replay: left,
        },
        Response::Remembered {
            id: other,
            replay: right,
        },
    ) = (one, two)
    else {
        panic!("identical requests must both succeed")
    };
    assert_eq!(a, other);
    assert_ne!(left, right);
    let created = next_change(&mut sub).await;
    assert_eq!((&created.id, created.kind), (&a, ChangeKind::Created));

    let first = decision_write("b", "Use Postgres", Some(a.clone()));
    let second = decision_write("c", "Use MySQL", Some(a.clone()));
    let results = tokio::join!(
        send_decision(&mut cli, &first),
        send_decision(&mut mcp, &second)
    );
    let (b, winner, loser) = match results {
        (Response::Remembered { id, replay: false }, Response::Error { kind, .. })
            if kind == "stale_plan" =>
        {
            (id, &first, &second)
        }
        (Response::Error { kind, .. }, Response::Remembered { id, replay: false })
            if kind == "stale_plan" =>
        {
            (id, &second, &first)
        }
        other => panic!("expected one replacement and one stale refusal: {other:?}"),
    };
    assert!(
        matches!(send_decision(&mut cli, winner).await, Response::Remembered { id, replay: true } if id == b)
    );
    let live = cli.list(None, 10).await.unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].id, b);
    assert_eq!(live[0].choice_key.as_deref(), Some("database/production"));
    assert_eq!(live[0].content, winner.content);
    assert_eq!(
        cli.get(a.clone()).await.unwrap().unwrap().superseded_by,
        Some(b.clone())
    );
    let db = rusqlite::Connection::open(daemon._dir.path().join("memory.db")).unwrap();
    let counts: (i64, i64, i64, i64) = db
        .query_row(
            "SELECT (SELECT count(*) FROM memories), (SELECT count(*) FROM memory_vectors),
                (SELECT count(*) FROM memory_anchors), (SELECT count(*) FROM remember_requests)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(counts, (2, 1, 2, 2));
    for (expected, kind, op) in [
        (&b, ChangeKind::Created, "insert"),
        (&a, ChangeKind::Archived, "supersede"),
    ] {
        let event = next_change(&mut sub).await;
        assert_eq!((&event.id, event.kind), (expected, kind));
        let row: (String, String) = db
            .query_row(
                "SELECT memory_id, op FROM memory_oplog WHERE seq=?1",
                [event.seq.unwrap()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, (expected.to_string(), op.into()));
    }
    // Retrying the loser against the actual tip both proves its ID is free and
    // fences the stream: no notification from a refusal or replay can precede it.
    let corrected = rb_types::DecisionWrite {
        supersedes: Some(b),
        ..loser.clone()
    };
    let Response::Remembered { id, replay: false } = send_decision(&mut mcp, &corrected).await
    else {
        panic!("refusal consumed a request ID")
    };
    assert_eq!(next_change(&mut sub).await.id, id);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decision_receipts_outlive_restart_retirement_and_purge_without_composition() {
    use rb_proto::Response;
    use std::sync::{
        atomic::{AtomicI64, Ordering},
        Arc,
    };
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("decision-restart".into());
    let mut mcp = mcp_writer(&daemon, &ns).await;
    let mut create = decision_write("a", "Use SQLite", None);
    let Response::Remembered {
        id: a,
        replay: false,
    } = send_decision(&mut mcp, &create).await
    else {
        panic!("create failed")
    };
    let change = decision_write("b", "Use Postgres", Some(a.clone()));
    let Response::Remembered {
        id: b,
        replay: false,
    } = send_decision(&mut mcp, &change).await
    else {
        panic!("replacement failed")
    };
    let latest = decision_write("c", "Use MySQL", Some(b.clone()));
    let Response::Remembered {
        id: c,
        replay: false,
    } = send_decision(&mut mcp, &latest).await
    else {
        panic!("second replacement failed")
    };
    let original = mcp.get(b.clone()).await.unwrap().unwrap();
    assert_eq!(original.origin_channel, Some(rb_types::WriteChannel::Mcp));
    assert_eq!(original.origin_source.as_deref(), Some("mcp"));
    assert_eq!(original.origin_agent.as_deref(), Some("writer"));
    assert_eq!(original.session_id.as_deref(), Some("session"));
    assert_eq!(original.trust_class, rb_types::TrustClass::AgentAttested);
    assert!(!original.human_curated);
    remember_keyed(&mut mcp, "ordinary", "plain", &[], 5)
        .await
        .unwrap();
    drop(mcp);
    let dir = daemon.stop_into_dir().await;
    let budget = Arc::new(AtomicI64::new(0));
    let daemon = RunningDaemon::start_in(
        dir,
        2,
        SharedEmbedder::new(ArmableFailingProvider {
            inner: DeterministicProvider::new(DIM),
            budget: Arc::clone(&budget),
        }),
    )
    .await;
    let mut cli = cli_client(&daemon.socket, &ns).await.unwrap();
    create.choice_key = "database/production".into();
    let replay = async |client: &mut Client| {
        for (write, expected) in [(&create, &a), (&change, &b), (&latest, &c)] {
            assert!(
                matches!(send_decision(client, write).await, Response::Remembered {id, replay: true} if &id == expected)
            );
        }
    };
    replay(&mut cli).await;
    let changes: &[fn(&mut rb_types::DecisionWrite)] = &[
        |w| w.request_id = "ordinary".into(),
        |w| w.file.file_hash = Some("f".repeat(64)),
        |w| w.file.range_hash = Some("e".repeat(64)),
        |w| w.file.end_line = Some(4),
        |w| w.file.value = "src/other.rs".into(),
        |w| w.rationale.push('!'),
        |w| w.supersedes = None,
    ];
    for alter in changes {
        let mut conflict = change.clone();
        alter(&mut conflict);
        assert!(
            matches!(send_decision(&mut cli, &conflict).await, Response::Error {kind, ..} if kind == "request_id_reused")
        );
    }
    assert!(matches!(
        remember_keyed(&mut cli, "a", "Use SQLite", &[], 5).await,
        Err(Error::RequestIdReused { .. })
    ));
    let reread = cli.get(b.clone()).await.unwrap().unwrap();
    assert_eq!(reread.origin_channel, original.origin_channel);
    assert_eq!(reread.origin_agent, original.origin_agent);
    assert_eq!(reread.session_id, original.session_id);
    let db = rusqlite::Connection::open(daemon._dir.path().join("memory.db")).unwrap();
    db.execute("UPDATE memories SET created_at=1,importance=2,base_importance=2 WHERE memory_id IN (?1,?2)", [a.to_string(), b.to_string()]).unwrap();
    let outcome = cli
        .forget_execute(
            rb_types::RetentionPolicy {
                enabled: true,
                max_age_days: Some(30),
                ..Default::default()
            },
            rb_types::ForgetMode::Hard,
        )
        .await
        .unwrap();
    assert_eq!(outcome.purged, 2);
    replay(&mut cli).await;
    assert_eq!(
        budget.load(Ordering::SeqCst),
        0,
        "known receipts must bypass embedding"
    );
    assert!(
        cli.get(a.clone()).await.unwrap().is_none() && cli.get(b.clone()).await.unwrap().is_none()
    );
    let current = cli.get(c.clone()).await.unwrap().unwrap();
    assert!(current.archived_at.is_none() && current.superseded_by.is_none());
    assert_eq!(current.choice_key.as_deref(), Some("database/production"));
    budget.store(1, Ordering::SeqCst);
    let stale = decision_write("d", "Use Oracle", Some(b));
    assert!(
        matches!(send_decision(&mut cli, &stale).await, Response::Error {kind, ..} if kind == "stale_plan")
    );
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decision_rechecks_curation_after_composition_starts() {
    use std::sync::Arc;
    use tokio::sync::Notify;
    struct PauseReplacement(Arc<Notify>, Arc<Notify>);
    #[async_trait::async_trait]
    impl rb_embed::EmbeddingProvider for PauseReplacement {
        fn model_id(&self) -> &str {
            "deterministic"
        }
        fn dim(&self) -> usize {
            DIM
        }
        async fn embed(
            &self,
            texts: &[String],
            kind: rb_embed::EmbedKind,
        ) -> rb_types::Result<Vec<Vec<f32>>> {
            if texts.iter().any(|text| text.contains("Postgres")) {
                self.0.notify_one();
                self.1.notified().await;
            }
            DeterministicProvider::new(DIM).embed(texts, kind).await
        }
    }
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let daemon = RunningDaemon::start_with_embedder(
        2,
        SharedEmbedder::new(PauseReplacement(entered.clone(), resume.clone())),
    )
    .await;
    let ns = Namespace::Project("decision-curation".into());
    let mut cli = cli_client(&daemon.socket, &ns).await.unwrap();
    let mut mcp = mcp_writer(&daemon, &ns).await;
    let rb_proto::Response::Remembered { id, .. } =
        send_decision(&mut cli, &decision_write("a", "Use SQLite", None)).await
    else {
        panic!("create failed")
    };
    let change = decision_write("b", "Use Postgres", Some(id.clone()));
    let curate = async {
        entered.notified().await;
        cli.update(
            id.clone(),
            MemoryUpdates {
                human_curated: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        resume.notify_one();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(send_decision(&mut mcp, &change), curate)
    })
    .await
    .unwrap();
    assert!(matches!(result, rb_proto::Response::Error {kind, ..} if kind == "stale_plan"));
    let live = cli.list(None, 10).await.unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].id, id);
    assert!(live[0].human_curated && live[0].superseded_by.is_none());
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn choice_key_is_validated_and_canonicalized_before_request_id_lookup() {
    use rb_proto::Response;
    let daemon = RunningDaemon::start(2).await;
    let mut client = Client::connect(&daemon.socket, Namespace::Global)
        .await
        .unwrap();
    // Bypass the typed setter: even raw frames must use the canonical digest.
    let request = |choice_key: &str| {
        serde_json::from_value(serde_json::json!({
            "op": "Remember", "content": "use reqwest", "context": null,
            "memory_type": "Insight", "importance": 5, "keywords": [], "tags": [],
            "related_files": [], "choice_key": choice_key, "request_id": "choice-1"
        }))
        .unwrap()
    };
    let invalid = client.request(request(&"x".repeat(90))).await.unwrap();
    assert!(matches!(invalid, Response::Error { kind, .. } if kind == "invalid_argument"));
    assert!(client.list(None, 10).await.unwrap().is_empty());
    let Response::Remembered { id, replay: false } =
        client.request(request(" HTTP_Client ")).await.unwrap()
    else {
        panic!("expected a fresh write")
    };
    let retry = client.request(request("http-client")).await.unwrap();
    assert!(matches!(retry, Response::Remembered { id: again, replay: true } if again == id));
    let changed = client.request(request("other")).await.unwrap();
    assert!(matches!(changed, Response::Error { kind, .. } if kind == "request_id_reused"));
    assert!(matches!(
        remember_keyed(&mut client, "choice-1", "use reqwest", &[], 5).await,
        Err(Error::RequestIdReused { .. })
    ));
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn choice_key_projections_conflicts_and_supersede_over_the_wire() {
    let daemon = RunningDaemon::start(2).await;
    let mut client = cli_client(&daemon.socket, &Namespace::Global)
        .await
        .unwrap();
    client.set_next_choice_key("HTTP Client".into()).unwrap();
    let old = store_plain(&mut client, "use hyper", 1.0).await;
    let stored = client.get(old.clone()).await.unwrap().unwrap();
    assert_eq!(stored.choice_key.as_deref(), Some("http-client"));
    client.set_next_choice_key("HTTP_Client".into()).unwrap();
    let conflict = remember_keyed(&mut client, "conflict", "use curl", &[], 5).await;
    assert!(matches!(
        conflict,
        Err(Error::ChoiceKeyConflict { key, holder }) if key == "http-client" && holder == old
    ));
    let other = store_plain(&mut client, "reqwest unrelated note", 1.0).await;
    let update = |choice_key| MemoryUpdates {
        choice_key: Some(choice_key),
        ..Default::default()
    };
    let conflict = client
        .update(other.clone(), update(Some("http client".into())))
        .await;
    assert!(matches!(conflict, Err(Error::ChoiceKeyConflict { holder, .. }) if holder == old));

    let tip = client
        .remember_superseding(
            "use reqwest".into(),
            None,
            MemoryType::ArchitectureDecision,
            8,
            vec![],
            vec![],
            vec![],
            None,
            old.clone(),
        )
        .await
        .unwrap();
    assert_eq!(
        client.get(old).await.unwrap().unwrap().superseded_by,
        Some(tip.clone())
    );
    let filter = rb_types::RecallFilter {
        choice_key: Some(" HTTP Client ".into()),
        ..Default::default()
    };
    let listed = client.list_filtered(filter.clone(), 10).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, tip);
    assert_eq!(listed[0].choice_key.as_deref(), Some("http-client"));
    let (hits, ..) = client
        .recall_filtered_with_status("reqwest".into(), filter, 10)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].memory.id, tip);
    assert_eq!(hits[0].memory.choice_key, listed[0].choice_key);
    let context = client.context().await.unwrap();
    assert_eq!(context.stable[0].id, tip);
    assert_eq!(context.stable[0].choice_key, listed[0].choice_key);
    client.update(tip, update(None)).await.unwrap();
    client
        .update(other.clone(), update(Some("HTTP Client".into())))
        .await
        .unwrap();
    let choices = client
        .list_filtered(
            rb_types::RecallFilter {
                choices_only: true,
                ..Default::default()
            },
            10,
        )
        .await
        .unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].id, other);
    assert_eq!(choices[0].choice_key.as_deref(), Some("http-client"));
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn choice_key_hook_write_is_not_collapsed_into_a_curated_duplicate() {
    let daemon = RunningDaemon::start(2).await;
    let mut hook = Client::connect_with_identity(
        &daemon.socket,
        Namespace::Global,
        Some(ClientIdentity {
            source: Some("hook".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    let old = store_plain(&mut hook, "use reqwest", 0.7).await;
    let mut curator = cli_client(&daemon.socket, &Namespace::Global)
        .await
        .unwrap();
    curator
        .update(
            old.clone(),
            MemoryUpdates {
                human_curated: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    hook.set_next_choice_key("http-client".into()).unwrap();
    let new = store_plain(&mut hook, "use reqwest", 0.7).await;
    assert_ne!(new, old);
    assert_eq!(hook.list(None, 10).await.unwrap().len(), 2);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn choice_key_hook_duplicate_keeps_the_holder_in_either_order() {
    let daemon = RunningDaemon::start(2).await;
    let mut hook = Client::connect_with_identity(
        &daemon.socket,
        Namespace::Global,
        Some(ClientIdentity {
            source: Some("hook".into()),
            ..Default::default()
        }),
    )
    .await
    .unwrap();
    let plain = store_plain(&mut hook, "use reqwest", 0.7).await;
    hook.set_next_choice_key("http-client".into()).unwrap();
    let holder = store_plain(&mut hook, "use reqwest", 0.7).await;
    assert_eq!(
        hook.get(plain).await.unwrap().unwrap().superseded_by,
        Some(holder.clone())
    );
    let next = store_plain(&mut hook, "use reqwest", 0.7).await;
    assert_ne!(next, holder);
    hook.set_next_choice_key("transport".into()).unwrap();
    let other = store_plain(&mut hook, "use hyper", 0.7).await;
    assert_eq!(store_plain(&mut hook, "use hyper", 0.7).await, other);
    assert_eq!(hook.list(None, 10).await.unwrap().len(), 3);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keyed_hook_survivor_is_stable_across_concurrent_retries() {
    let daemon = RunningDaemon::start(2).await;
    let connect = || {
        Client::connect_with_identity(
            &daemon.socket,
            Namespace::Global,
            Some(ClientIdentity {
                source: Some("hook".into()),
                ..Default::default()
            }),
        )
    };
    let mut a = connect().await.unwrap();
    let mut b = connect().await.unwrap();
    a.set_next_choice_key("http-client".into()).unwrap();
    let (holder, _) = remember_keyed(&mut a, "original", "use reqwest", &[], 5)
        .await
        .unwrap();
    let (one, two) = tokio::join!(
        remember_keyed(&mut a, "retry", "use reqwest", &[], 5),
        remember_keyed(&mut b, "retry", "use reqwest", &[], 5)
    );
    let (first, first_replay) = one.unwrap();
    let (second, second_replay) = two.unwrap();
    assert_ne!(first_replay, second_replay);
    assert_eq!(first, holder);
    assert_eq!(second, holder);
    assert!(
        matches!(remember_keyed(&mut a,"retry","use curl",&[],5).await, Err(Error::RequestIdReused {memory_id: Some(id),..}) if id == holder)
    );
    assert_eq!(a.list(None, 10).await.unwrap().len(), 1);
    let (third, replayed) = remember_keyed(&mut a, "third", "use reqwest", &[], 5)
        .await
        .unwrap();
    assert!(!replayed);
    assert_ne!(third, holder);
    drop(a);
    assert_eq!(
        remember_keyed(&mut b, "third", "use reqwest", &[], 5)
            .await
            .unwrap(),
        (third, true)
    );
    assert_eq!(
        remember_keyed(&mut b, "retry", "use reqwest", &[], 5)
            .await
            .unwrap(),
        (holder, true)
    );
    assert_eq!(b.list(None, 10).await.unwrap().len(), 2);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn request_id_replays_an_identical_write_and_rejects_a_changed_one() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("idem".to_string());
    let mut client = Client::connect(&daemon.socket, ns.clone()).await.unwrap();

    let (first, replay) = remember_keyed(&mut client, "sess-42:end", "the decision", &["a"], 5)
        .await
        .unwrap();
    assert!(!replay, "first use is not a replay");

    let (second, replay) = remember_keyed(&mut client, "sess-42:end", "the decision", &["a"], 5)
        .await
        .unwrap();
    assert_eq!(second, first, "a retry names the same memory");
    assert!(replay, "the retry is marked as a replay");
    assert_eq!(client.list(None, 50).await.unwrap().len(), 1);

    // Different content, then different tags, under the same id.
    for (content, tags) in [("another decision", ["a"]), ("the decision", ["b"])] {
        let err = remember_keyed(&mut client, "sess-42:end", content, &tags, 5)
            .await
            .unwrap_err();
        assert!(
            matches!(
                &err,
                Error::RequestIdReused { request_id, memory_id }
                    if request_id == "sess-42:end" && memory_id.as_ref() == Some(&first)
            ),
            "expected request_id_reused, got {err:?}"
        );
    }
    let stored = client.list(None, 50).await.unwrap();
    assert_eq!(stored.len(), 1, "a rejected reuse stores nothing");
    assert_eq!(
        stored[0].content, "the decision",
        "the original is unchanged"
    );

    // The same id in another namespace is independent.
    let mut other = Client::connect(&daemon.socket, Namespace::Project("idem-2".to_string()))
        .await
        .unwrap();
    let (elsewhere, replay) = remember_keyed(&mut other, "sess-42:end", "the decision", &["a"], 5)
        .await
        .unwrap();
    assert!(!replay);
    assert_ne!(elsewhere, first);

    // A replay after the original was archived still names the original.
    client.delete(first.clone()).await.unwrap();
    let (again, replay) = remember_keyed(&mut client, "sess-42:end", "the decision", &["a"], 5)
        .await
        .unwrap();
    assert_eq!(again, first);
    assert!(replay);
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn request_id_is_validated_and_a_failed_write_does_not_consume_it() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("idem-fail".to_string());
    let mut client = Client::connect(&daemon.socket, ns).await.unwrap();

    // Malformed ids never reach the wire.
    assert!(matches!(
        client.set_next_request_id("has space".to_string()),
        Err(Error::InvalidArgument(_))
    ));
    // ...and the daemon rejects one sent raw, storing nothing.
    let raw = rb_proto::Request::Remember {
        content: "raw".into(),
        context: None,
        memory_type: MemoryType::Insight,
        importance: 5,
        keywords: vec![],
        tags: vec![],
        related_files: vec![],
        confidence: None,
        supersedes: None,
        anchors: vec![],
        evidence: None,
        human_curated: None,
        allow_curated_supersede: None,
        legacy_unknown: None,
        choice_key: None,
        request_id: Some("has space".into()),
    };
    assert!(matches!(
        client.request(raw).await.unwrap(),
        rb_proto::Response::Error { kind, .. } if kind == "invalid_argument"
    ));
    assert!(client.list(None, 50).await.unwrap().is_empty());

    // A write rejected by validation leaves its id unused...
    let rejected = remember_keyed(&mut client, "r2", "bad importance", &[], 0).await;
    assert!(matches!(rejected, Err(Error::InvalidArgument(_))));
    // ...so the corrected write with the same id is a first use.
    let (id, replay) = remember_keyed(&mut client, "r2", "bad importance", &[], 5)
        .await
        .unwrap();
    assert!(!replay);
    assert!(client.get(id).await.unwrap().is_some());
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn request_id_replayed_supersede_archives_the_target_once() {
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("idem-sup".to_string());
    let mut client = Client::connect(&daemon.socket, ns).await.unwrap();
    let old = client
        .remember(
            "old truth".into(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            None,
        )
        .await
        .unwrap();

    let mut ids = Vec::new();
    for _ in 0..2 {
        client.set_next_request_id("sup-1".to_string()).unwrap();
        let id = client
            .remember_superseding(
                "new truth".into(),
                None,
                MemoryType::Insight,
                5,
                vec![],
                vec![],
                vec![],
                None,
                old.clone(),
            )
            .await
            .unwrap();
        ids.push((id, client.last_remember_replayed()));
    }
    assert_eq!(ids[0].0, ids[1].0, "one replacement");
    assert!(!ids[0].1 && ids[1].1);
    let archived = client.get(old).await.unwrap().unwrap();
    assert_eq!(archived.superseded_by, Some(ids[0].0.clone()));
    let active = client.list(None, 50).await.unwrap();
    assert_eq!(active.len(), 1, "only the replacement is active");
    daemon.stop().await;
}

fn ranged_anchors(count: usize) -> Vec<rb_types::MemoryAnchor> {
    (0..count)
        .map(|i| {
            let mut anchor =
                rb_types::MemoryAnchor::parse_file_spec(&format!("src/{i}.rs:1-9")).unwrap();
            anchor.file_hash = Some("a".repeat(64));
            anchor.range_hash = Some("b".repeat(64));
            anchor
        })
        .collect()
}

async fn hashed_anchor_fixture(
    daemon: &RunningDaemon,
    anchors: Vec<rb_types::MemoryAnchor>,
) -> (Client, rb_types::MemoryNote) {
    use rb_store::{SqliteStore, Store};
    let ns = Namespace::Project("anchor-pages".into());
    let mut note = rb_types::MemoryNote::new(ns.clone(), "anchored".into(), MemoryType::Insight, 5);
    note.anchors = anchors;
    // Seed directly: the work list can exceed the size of a Remember request.
    SqliteStore::open(&daemon._dir.path().join("memory.db"), DIM)
        .unwrap()
        .insert_memory(&note, None)
        .unwrap();
    (Client::connect(&daemon.socket, ns).await.unwrap(), note)
}

#[tokio::test]
async fn hashed_anchor_pages_fit_the_wire_and_preserve_order_without_gaps() {
    let daemon = RunningDaemon::start(2).await;
    let (mut client, note) = hashed_anchor_fixture(&daemon, ranged_anchors(5000)).await;
    let mut listed = Vec::new();
    let mut pages = 0;
    loop {
        let response = client
            .request(rb_proto::Request::HashedAnchors {
                limit: 5000,
                offset: listed.len(),
                memory_ids: vec![],
            })
            .await
            .unwrap();
        assert!(serde_json::to_vec(&response).unwrap().len() <= rb_proto::MAX_FRAME_BYTES);
        let rb_proto::Response::HashedAnchors { anchors } = response else {
            panic!("expected a hashed anchor page");
        };
        if anchors.is_empty() {
            break;
        }
        pages += 1;
        listed.extend(anchors);
        assert!(listed.len() <= note.anchors.len());
    }
    assert!(pages > 1);
    assert_eq!(listed.len(), note.anchors.len());
    for (actual, expected) in listed.iter().zip(note.anchors) {
        assert_eq!(actual.memory_id, note.id);
        assert_eq!(actual.anchor, expected);
    }
    daemon.stop().await;
}

#[tokio::test]
async fn hashed_anchor_filtered_lookup_rejects_byte_overflow() {
    let daemon = RunningDaemon::start(2).await;
    let (mut client, note) = hashed_anchor_fixture(&daemon, ranged_anchors(5000)).await;
    assert!(matches!(
        client.hashed_anchors_for(5000, vec![note.id]).await,
        Err(Error::InvalidArgument(message)) if message.contains("1 MiB")
    ));
    daemon.stop().await;
}

#[tokio::test]
async fn hashed_anchor_filtered_lookup_requires_complete_results() {
    let daemon = RunningDaemon::start(2).await;
    let (mut client, note) = hashed_anchor_fixture(&daemon, ranged_anchors(2)).await;
    assert!(matches!(
        client.hashed_anchors_for(1, vec![note.id.clone()]).await,
        Err(Error::InvalidArgument(_))
    ));
    let mut ids: Vec<_> = (0..499).map(|_| rb_types::MemoryId::new()).collect();
    ids.push(note.id.clone());
    assert_eq!(
        client
            .hashed_anchors_for(2, ids.clone())
            .await
            .unwrap()
            .len(),
        2
    );
    ids.push(rb_types::MemoryId::new());
    assert!(matches!(
        client.hashed_anchors_for(2, ids).await,
        Err(Error::InvalidArgument(_))
    ));
    let page = client.hashed_anchors_for(1, Vec::new()).await.unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].anchor, note.anchors[0]);
    let tail = client
        .request(rb_proto::Request::HashedAnchors {
            limit: 1,
            offset: 1,
            memory_ids: vec![note.id],
        })
        .await
        .unwrap();
    assert!(matches!(tail, rb_proto::Response::HashedAnchors { anchors }
        if anchors.len() == 1 && anchors[0].anchor == note.anchors[1]));
    daemon.stop().await;
}

#[tokio::test]
async fn hashed_anchor_too_large_for_one_page_is_an_explicit_error() {
    let daemon = RunningDaemon::start(2).await;
    let mut anchors = ranged_anchors(1);
    anchors[0].value = "x".repeat(rb_proto::MAX_FRAME_BYTES);
    let (mut client, _) = hashed_anchor_fixture(&daemon, anchors).await;
    assert!(matches!(
        client.hashed_anchors(5000, 0).await,
        Err(Error::InvalidArgument(message)) if message.contains("1 MiB")
    ));
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn anchor_hashes_are_stored_validated_and_observed_over_the_wire() {
    use rb_types::{AnchorKind, AnchorObservation, AnchorStatus, MemoryAnchor, ObservedRepoState};
    let daemon = RunningDaemon::start(2).await;
    let ns = Namespace::Project("anchor-hash".to_string());
    let mut client = Client::connect(&daemon.socket, ns).await.unwrap();
    let hash = |c: char| c.to_string().repeat(64);

    let mut hashed = MemoryAnchor::new(AnchorKind::File, "src/db.rs").unwrap();
    hashed.file_hash = Some(hash('a'));
    let plain = MemoryAnchor::new(AnchorKind::File, "README.md").unwrap();
    let id = client
        .remember_anchored(
            "db notes".into(),
            None,
            MemoryType::Insight,
            5,
            vec![],
            vec![],
            vec![],
            None,
            vec![hashed.clone(), plain.clone()],
            None,
            None,
        )
        .await
        .unwrap();
    let stored = client.get(id.clone()).await.unwrap().unwrap();
    assert_eq!(stored.anchors, vec![hashed.clone(), plain]);

    // A hash on a commit anchor is rejected and nothing is stored.
    let mut bad = MemoryAnchor::new(AnchorKind::Commit, "abc123").unwrap();
    bad.file_hash = Some(hash('b'));
    let rejected = client
        .request(rb_proto::Request::Remember {
            content: "bad anchor".into(),
            context: None,
            memory_type: MemoryType::Insight,
            importance: 5,
            keywords: vec![],
            tags: vec![],
            related_files: vec![],
            confidence: None,
            supersedes: None,
            anchors: vec![bad],
            evidence: None,
            human_curated: None,
            allow_curated_supersede: None,
            legacy_unknown: None,
            choice_key: None,
            request_id: None,
        })
        .await
        .unwrap();
    assert!(matches!(
        rejected,
        rb_proto::Response::Error { kind, .. } if kind == "invalid_argument"
    ));
    assert_eq!(client.list(None, 50).await.unwrap().len(), 1);

    // The verification work list names the hashed anchor only.
    let work = client.hashed_anchors(100, 0).await.unwrap();
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].memory_id, id);
    assert_eq!(work[0].anchor, hashed);

    // Observations are recorded; one naming an unknown anchor is skipped.
    let changed = AnchorObservation::of(
        id.clone(),
        &hashed,
        AnchorStatus::Changed,
        Some(hash('c')),
        None,
    );
    let stray = AnchorObservation {
        path: "elsewhere.rs".into(),
        ..changed.clone()
    };
    let state = ObservedRepoState {
        head_commit: Some("deadbeef".into()),
        worktree_clean: true,
    };
    assert_eq!(
        client
            .report_anchor_observations(vec![changed.clone(), stray], state.clone())
            .await
            .unwrap(),
        1
    );
    // An invalid observation rejects the report.
    let invalid = AnchorObservation {
        current_hash: None,
        ..changed.clone()
    };
    assert!(matches!(
        client
            .report_anchor_observations(vec![invalid], state.clone())
            .await,
        Err(Error::InvalidArgument(_))
    ));

    // A report sent without waiting for the reply is still recorded.
    let mut fire = Client::connect(
        &daemon.socket,
        Namespace::Project("anchor-hash".to_string()),
    )
    .await
    .unwrap();
    let unchanged = AnchorObservation::of(
        id.clone(),
        &hashed,
        AnchorStatus::Unchanged,
        Some(hash('a')),
        None,
    );
    fire.report_anchor_observations_no_reply(vec![unchanged], state)
        .await
        .unwrap();
    drop(fire);
    daemon.stop().await;
}
