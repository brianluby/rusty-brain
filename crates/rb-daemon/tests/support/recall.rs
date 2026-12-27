//! One stock Linear corpus and the same queries for every transport and renderer.
use rb_proto::Client;
use rb_types::{AbstainReason, LinkType, MemoryId, MemoryType, SearchResult};

pub const DIM: usize = 8;
pub const CASES: [(&str, Option<AbstainReason>, bool); 4] = [
    ("weak", Some(AbstainReason::BelowThreshold), false),
    ("outage", Some(AbstainReason::DegradedBackend), true),
    ("lantern", None, true),
    ("cobalt", None, false),
];

// All documents are e0 except for an orthogonal control. Queries choose
// their cosine with e0 directly, independent of lexical retrieval.
pub struct CalibratedVectors;

#[async_trait::async_trait]
impl rb_embed::EmbeddingProvider for CalibratedVectors {
    fn model_id(&self) -> &str {
        "gate-fixture"
    }

    fn dim(&self) -> usize {
        DIM
    }

    async fn embed(
        &self,
        texts: &[String],
        kind: rb_embed::EmbedKind,
    ) -> rb_types::Result<Vec<Vec<f32>>> {
        texts
            .iter()
            .map(|text| {
                let mut v = vec![0.0; DIM];
                match kind {
                    rb_embed::EmbedKind::Document => {
                        v[if text.starts_with("orthogonal") { 2 } else { 0 }] = 1.0
                    }
                    rb_embed::EmbedKind::Query => match text.as_str() {
                        "lantern" | "outage" => {
                            return Err(rb_types::Error::Embedding("offline".into()))
                        }
                        "strong" | "cobalt" => v[0] = 1.0,
                        "floor" => v[1] = 1.0,
                        "weak" => {
                            v[0] = 0.2;
                            v[1] = 0.96_f32.sqrt();
                        }
                        other => panic!("unexpected query {other}"),
                    },
                }
                Ok(v)
            })
            .collect()
    }
}

pub async fn seed_hit(uds: &mut Client, text: &str, confidence: f32) -> MemoryId {
    uds.remember(
        text.into(),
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

pub struct Dispute {
    direct: MemoryId,
    opposing: MemoryId,
    excluded: MemoryId,
}

pub async fn seed_dispute(uds: &mut Client) -> Dispute {
    let direct = seed_hit(uds, "Enable the cobalt lantern", 1.0).await;
    let opposing = seed_hit(uds, "Disable the beacon", 1.0).await;
    let excluded = seed_hit(uds, "cobalt lantern WITHHELD-DETAIL", 0.0).await;
    let retired = seed_hit(uds, "Obsolete manual", 1.0).await;
    uds.link(
        direct.clone(),
        opposing.clone(),
        LinkType::Contradicts,
        None,
    )
    .await
    .unwrap();
    uds.link(direct.clone(), retired.clone(), LinkType::DerivedFrom, None)
        .await
        .unwrap();
    uds.delete(retired).await.unwrap();
    Dispute {
        direct,
        opposing,
        excluded,
    }
}

impl Dispute {
    pub fn assert_hits(&self, hits: &[SearchResult], degraded: bool) {
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert_eq!(hits[0].memory.id, self.direct);
        assert_eq!(hits[1].memory.id, self.opposing);
        assert!(hits[0].dependency_review && !hits[1].dependency_review);
        assert!(hits[0].channels.fts && !hits[1].channels.fts);
        assert!(hits[1].channels.graph);
        for hit in hits {
            assert!(hit.memory.contested);
            assert_eq!(hit.channels.vector, !degraded);
        }
    }

    pub fn assert_text(&self, text: &str, reason: Option<AbstainReason>, dependency_marker: &str) {
        assert!(
            !text.contains("WITHHELD-DETAIL") && !text.contains(&self.excluded.to_string()),
            "{text}"
        );
        if let Some(reason) = reason {
            assert!(text.contains(reason.as_str()), "{text}");
            assert!(
                !text.contains("cobalt") && !text.contains("beacon"),
                "{text}"
            );
        } else {
            assert!(!text.contains("abstained"), "{text}");
        }
        for (id, subject, pending) in [
            (&self.direct, "cobalt", true),
            (&self.opposing, "beacon", false),
        ] {
            let handle = id.to_string();
            assert_eq!(
                text.matches(&handle).count(),
                usize::from(reason.is_none()),
                "{text}"
            );
            if let Some(line) = text.lines().find(|line| line.contains(&handle)) {
                assert!(
                    line.contains(subject) && line.contains("contested"),
                    "{line}"
                );
                assert_eq!(line.contains(dependency_marker), pending, "{line}");
            }
        }
    }

    // Shutdown drains buffered credits. Reading these via `get` would itself add credit.
    pub async fn assert_credits(&self, dir: &tempfile::TempDir, served: i64) {
        let db = rb_daemon::StoreHandle::start(dir.path().join("memory.db"), DIM, 1).unwrap();
        let rows = db.memories_for_recalibration(10).await.unwrap();
        db.shutdown().await;
        for (id, count) in [
            (&self.direct, served),
            (&self.opposing, served),
            (&self.excluded, 0),
        ] {
            let row = rows.iter().find(|r| r.id == *id).unwrap();
            assert_eq!(row.access_count, count, "{id}");
        }
    }
}

pub async fn bind(dir: &tempfile::TempDir) -> (std::path::PathBuf, rb_daemon::Daemon) {
    let socket = dir.path().join("runtime/sock");
    let config = rb_daemon::DaemonConfig {
        socket_path: socket.clone(),
        db_path: dir.path().join("memory.db"),
        read_pool_size: 2,
        jobs_config: Default::default(),
        retention_policy: None,
        request_idle_timeout: None,
        enrich: None,
        fusion_mode: rb_daemon::FusionMode::Linear,
        abstain_threshold: None,
        write_gate: Default::default(),
        http: None,
    };
    let mut daemon =
        rb_daemon::Daemon::bind(config, rb_daemon::SharedEmbedder::new(CalibratedVectors))
            .await
            .unwrap();
    daemon.set_audit_timeout_for_test(std::time::Duration::from_secs(5));
    (socket, daemon)
}
