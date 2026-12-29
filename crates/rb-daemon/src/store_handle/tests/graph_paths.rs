//! Real pooled reads, writer commits and buffered credits, without a wire trial switch.
use super::*;
use rb_embed::{DeterministicProvider, EmbedKind, EmbeddingProvider};
use rb_engine::{FixedRepoState, GraphTrial, MemoryEngine};
use rb_types::{
    AnchorKind, AnchorObservation, AnchorStatus, LinkType, MemoryAnchor, MemoryLink,
    ObservedRepoState, RecallFilter, RepoSnapshot, StaleReason,
};

const QUERY: &str = "orchestrator rollback";
const RESOLUTION: &str = "canary rollback restored traffic";
const LIMIT: usize = 4;
const HEAD: &str = "bbbbbbbb";
const NOW: i64 = 1_800_000_000;

fn reference(source: &MemoryId, target: &MemoryId) -> MemoryLink {
    MemoryLink {
        source_id: source.clone(),
        target_id: target.clone(),
        link_type: LinkType::References,
        reason: "incident investigation".into(),
        strength: 1.0,
        created_at: chrono::Utc::now(),
    }
}

fn engine(handle: &StoreHandle) -> MemoryEngine<StoreHandle, DeterministicProvider> {
    MemoryEngine::new(
        handle.clone(),
        DeterministicProvider::new(DIM),
        Namespace::Global,
    )
    .with_fixed_now(chrono::DateTime::from_timestamp(NOW, 0).unwrap())
    .with_repo_state_provider(Arc::new(FixedRepoState::new(Some(RepoSnapshot::at(HEAD)))))
}

async fn incident(h: &StoreHandle, resolution: &str) -> [MemoryId; 3] {
    let ns = Namespace::Global;
    let seed = note(&ns, QUERY);
    let mut bridge = note(&ns, "canary deployment");
    bridge.importance = 8;
    let mut target = note(&ns, resolution);
    target.importance = 7;
    let mut file = MemoryAnchor::new(AnchorKind::File, "src/router.rs").unwrap();
    file.file_hash = Some("a".repeat(64));
    target.anchors.push(file);
    let ids = [seed.id.clone(), bridge.id.clone(), target.id.clone()];
    for mut row in [seed, bridge, target] {
        row.created_at = chrono::DateTime::from_timestamp(NOW, 0).unwrap();
        h.write(row, None).await.unwrap();
    }
    // FTS ORs terms. Fill its window with shorter eligible hits that fail the
    // ordinary floor, not by disabling the index or weakening admission.
    for i in 1..LIMIT * 4 {
        let mut weak = note(&ns, &format!("rollback {i}"));
        weak.importance = 1;
        weak.confidence = 0.25;
        h.write(weak, None).await.unwrap();
    }
    for pair in ids.windows(2) {
        h.add_link(reference(&pair[0], &pair[1])).await.unwrap();
    }
    ids
}

async fn assert_credits(h: &StoreHandle, ids: &[MemoryId], expected: &[u64]) {
    h.flush_accesses().await.unwrap();
    let rows = h.get_many(Namespace::Global, ids.to_vec()).await.unwrap();
    let counts: Vec<_> = rows.iter().map(|m| m.access_count).collect();
    assert_eq!(counts, expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_and_admission_preserve_warnings_filters_and_credits() {
    let dir = tempfile::tempdir().unwrap();
    let h = audit_handle(dir.path().join("graph.db"), 2);
    let ids = incident(&h, RESOLUTION).await;
    let target = &ids[2];
    let ns = Namespace::Global;
    let opposed = note(&ns, "conflicting report");
    let retired = note(&ns, "former runbook");
    for (row, link_type) in [
        (opposed, LinkType::Contradicts),
        (retired, LinkType::DerivedFrom),
    ] {
        let id = row.id.clone();
        h.write(row, None).await.unwrap();
        h.add_link(MemoryLink {
            link_type,
            ..reference(target, &id)
        })
        .await
        .unwrap();
        if link_type == LinkType::DerivedFrom {
            h.archive(ns.clone(), id).await.unwrap();
        }
    }
    let row = h.get(ns.clone(), target.clone()).await.unwrap().unwrap();
    let missing = AnchorObservation::of(
        target.clone(),
        &row.anchors[0],
        AnchorStatus::Missing,
        None,
        None,
    );
    h.record_anchor_observations(
        ns,
        vec![missing],
        ObservedRepoState {
            head_commit: Some(HEAD.into()),
            worktree_clean: true,
        },
    )
    .await
    .unwrap();

    let filter = RecallFilter::default();
    let before = h.read_pool_metrics().acquired;
    let baseline = engine(&h)
        .recall_with_status(QUERY, LIMIT, &filter)
        .await
        .unwrap();
    let reads = h.read_pool_metrics().acquired - before;
    assert!(baseline.results.iter().map(|r| &r.memory.id).eq(&ids[..2]));
    assert!(baseline.snapshot.is_some());
    let before = h.read_pool_metrics().acquired;
    let (discovery, trace) = engine(&h)
        .with_graph_trial(GraphTrial::Discover)
        .recall_traced(QUERY, LIMIT, &filter, &ids)
        .await
        .unwrap();
    assert_eq!(h.read_pool_metrics().acquired - before, reads + 1);
    assert!(discovery.results.iter().map(|r| &r.memory.id).eq(&ids[..2]));
    for (hit, ordinary) in discovery.results.iter().zip(&baseline.results) {
        assert_eq!(hit.score, ordinary.score);
        assert_eq!(hit.channels, ordinary.channels);
    }
    assert!(discovery.snapshot.is_some());
    let expansion = trace.expansion.unwrap();
    assert_eq!(expansion.candidates.len(), 1);
    let candidate = &expansion.candidates[0];
    assert_eq!(&candidate.id, target);
    assert_eq!(candidate.graph_hops, 2);
    assert!(candidate.score < candidate.floor && !candidate.served && !candidate.credited);
    assert_credits(&h, &ids, &[2, 2, 0]).await;

    let trial = engine(&h).with_graph_trial(GraphTrial::Admit);
    let (out, trace) = trial
        .recall_traced(QUERY, LIMIT, &filter, &ids)
        .await
        .unwrap();
    assert!(out.snapshot.is_some());
    assert!(out.results.iter().map(|r| &r.memory.id).eq(&ids));
    let hit = &out.results[2];
    assert!(hit.channels.graph && !hit.channels.fts && !hit.channels.vector);
    assert!(hit.memory.contested && hit.dependency_review && hit.stale);
    assert_eq!(hit.stale_reason, Some(StaleReason::AnchorChanged));
    assert!(hit.memory.links.is_empty());
    let candidate = &trace.expansion.unwrap().candidates[0];
    assert!(candidate.served && candidate.credited && candidate.supported);
    assert_eq!(hit.score, candidate.score);
    assert_credits(&h, &ids, &[3, 3, 1]).await;

    let undisputed = RecallFilter {
        contested: Some(false),
        ..Default::default()
    };
    let (filtered, trace) = trial
        .recall_traced(QUERY, LIMIT, &undisputed, &ids)
        .await
        .unwrap();
    assert!(filtered.snapshot.is_some());
    assert!(filtered.results.iter().map(|r| &r.memory.id).eq(&ids[..2]));
    assert!(filtered.results.iter().all(|r| r.memory.links.is_empty()));
    assert!(trace.expansion.unwrap().candidates.is_empty());
    assert_credits(&h, &ids, &[4, 4, 1]).await;

    let no_bridge = RecallFilter {
        max_importance: Some(7),
        ..Default::default()
    };
    let (filtered, trace) = trial
        .recall_traced(QUERY, LIMIT, &no_bridge, &ids)
        .await
        .unwrap();
    assert!(filtered.results.iter().map(|r| &r.memory.id).eq(&ids[..1]));
    assert!(filtered.results[0].memory.links.is_empty());
    assert!(filtered.snapshot.is_some());
    assert!(trace.expansion.is_none());
    assert_credits(&h, &ids, &[5, 4, 1]).await;

    let direct = engine(&h).recall("traffic", 1, &filter).await.unwrap();
    assert_eq!(direct[0].memory.id, *target);
    assert_eq!(direct[0].memory.contested, hit.memory.contested);
    assert_eq!(direct[0].dependency_review, hit.dependency_review);
    assert_eq!(direct[0].stale_reason, hit.stale_reason);
    assert!(direct[0].channels.fts);
    assert_credits(&h, &ids, &[5, 4, 2]).await;
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edge_committed_after_ranking_cannot_complete_the_opening_path() {
    let dir = tempfile::tempdir().unwrap();
    let h = audit_handle(dir.path().join("race.db"), 1);
    let ids = incident(&h, RESOLUTION).await;
    h.delete_link(ids[1].clone(), ids[2].clone(), LinkType::References)
        .await
        .unwrap();
    let pause = Arc::new(AuditPause::default());
    let mut racing = h.clone();
    racing.audit_pause = Some((AuditPoint::BeforeDispute, pause.clone()));
    let trial = engine(&racing).with_graph_trial(GraphTrial::Admit);
    let filter = RecallFilter::default();
    let writer = async {
        pause.entered.notified().await;
        // The edges never coexist during this recall.
        h.delete_link(ids[0].clone(), ids[1].clone(), LinkType::References)
            .await
            .unwrap();
        h.add_link(reference(&ids[1], &ids[2])).await.unwrap();
        pause.release.notify_one();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(trial.recall_traced(QUERY, LIMIT, &filter, &ids), writer)
    })
    .await
    .unwrap();
    let (out, trace) = result.unwrap();
    assert!(out.snapshot.is_none());
    assert!(out.results.iter().map(|r| &r.memory.id).eq(&ids[..2]));
    let expansion = trace.expansion.unwrap();
    assert!(expansion.failed && expansion.candidates.is_empty());
    assert_credits(&h, &ids, &[1, 1, 0]).await;

    h.add_link(reference(&ids[0], &ids[1])).await.unwrap();
    let after = engine(&h)
        .with_graph_trial(GraphTrial::Admit)
        .recall_with_status(QUERY, LIMIT, &filter)
        .await
        .unwrap();
    assert!(after.snapshot.is_some());
    assert!(after.results.iter().map(|r| &r.memory.id).eq(&ids));
    assert_credits(&h, &ids, &[2, 2, 1]).await;
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neither_edge_can_be_missing_reversed_generated_ambiguous_or_provenance() {
    let dir = tempfile::tempdir().unwrap();
    let h = audit_handle(dir.path().join("edges.db"), 1);
    let ids = incident(&h, RESOLUTION).await;
    let trial = engine(&h).with_graph_trial(GraphTrial::Admit);
    let filter = RecallFilter::default();
    let direct = note(&Namespace::Global, "orchestrator operational instruction");
    let direct_id = direct.id.clone();
    h.write(direct, None).await.unwrap();
    for pair in ids.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        h.delete_link(a.clone(), b.clone(), LinkType::References)
            .await
            .unwrap();
        let similar = MemoryLink {
            reason: "similar".into(),
            ..reference(a, b)
        };
        let provenance = MemoryLink {
            link_type: LinkType::DerivedFrom,
            ..reference(a, b)
        };
        for (replacement, generated) in [
            (None, false),
            (Some(reference(b, a)), false),
            (Some(similar.clone()), true),
            (Some(similar), false),
            (Some(provenance), false),
        ] {
            if let Some(edge) = &replacement {
                if generated {
                    h.add_generated_link(edge.clone()).await.unwrap();
                } else {
                    h.add_link(edge.clone()).await.unwrap();
                }
            }
            let (out, trace) = trial
                .recall_traced(QUERY, LIMIT, &filter, &ids)
                .await
                .unwrap();
            assert!(out.snapshot.is_some(), "{replacement:?}");
            assert_eq!(out.results[0].memory.id, ids[0]);
            assert!(out
                .results
                .iter()
                .any(|r| { r.memory.id == direct_id && r.channels.fts && !r.channels.graph }));
            assert!(out.results.iter().all(|r| r.memory.id != ids[2]));
            assert!(out.results.iter().all(|r| r.memory.links.is_empty()));
            assert!(trace.expansion.is_none_or(|e| e.candidates.is_empty()));
            if let Some(edge) = replacement {
                h.delete_link(edge.source_id, edge.target_id, edge.link_type)
                    .await
                    .unwrap();
            }
        }
        h.add_link(reference(a, b)).await.unwrap();
    }
    // Generated and legacy similarity still preserve ordinary first-hop behavior.
    assert_credits(&h, &ids, &[10, 7, 0]).await;
    assert_credits(&h, &[direct_id], &[10]).await;
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diamond_support_is_order_independent_and_ambiguity_counts_endpoints() {
    for (importance, topic) in [(9, "routing"), (7, "routing"), (9, "canary")] {
        let dir = tempfile::tempdir().unwrap();
        let h = audit_handle(dir.path().join("diamond.db"), 1);
        let [seed, canary, target] = incident(&h, RESOLUTION).await;
        let mut bridge = note(&Namespace::Global, topic);
        bridge.importance = importance;
        bridge.created_at = chrono::DateTime::from_timestamp(NOW, 0).unwrap();
        let other = bridge.id.clone();
        h.write(bridge, None).await.unwrap();
        h.add_link(reference(&seed, &other)).await.unwrap();
        h.add_link(reference(&other, &target)).await.unwrap();
        let ids = if importance > 8 {
            [seed, other.clone(), canary, target]
        } else {
            [seed, canary, other.clone(), target]
        };
        let trial = engine(&h).with_graph_trial(GraphTrial::Admit);
        let (out, trace) = trial
            .recall_traced(QUERY, LIMIT, &Default::default(), &ids)
            .await
            .unwrap();
        assert!(out.results.iter().map(|r| &r.memory.id).eq(&ids));
        let expansion = trace.expansion.unwrap();
        assert_eq!(expansion.examined, 2);
        assert!(!expansion.ambiguous);
        assert_eq!(expansion.candidates.len(), 1);
        let hit = &expansion.candidates[0];
        assert!(hit.id == ids[3] && hit.supported && hit.served && hit.credited);
        assert_credits(&h, &ids, &[1, 1, 1, 1]).await;

        // A distinct, untraced answer must veto admission, even when the
        // original endpoint's only supporting path goes through bridge two.
        let rival = note(
            &Namespace::Global,
            &format!("{topic} rollback restored service"),
        );
        let rival_id = rival.id.clone();
        h.write(rival, None).await.unwrap();
        h.add_link(reference(&other, &rival_id)).await.unwrap();
        let (out, trace) = trial
            .recall_traced(QUERY, LIMIT, &Default::default(), &ids)
            .await
            .unwrap();
        assert!(out.results.iter().map(|r| &r.memory.id).eq(&ids[..3]));
        let expansion = trace.expansion.unwrap();
        assert!(expansion.ambiguous && expansion.candidates[0].supported);
        assert_eq!(expansion.excluded_count, 1);
        assert_credits(&h, &ids, &[2, 2, 2, 1]).await;
        assert_credits(&h, &[rival_id], &[0]).await;
        h.shutdown().await;
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_and_shorter_routes_take_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let h = audit_handle(dir.path().join("precedence.db"), 1);
    let ids = incident(&h, RESOLUTION).await;
    let trial = engine(&h).with_graph_trial(GraphTrial::Admit);
    let filter = RecallFilter::default();
    h.add_link(reference(&ids[0], &ids[2])).await.unwrap();
    let (shorter, trace) = trial
        .recall_traced(QUERY, LIMIT, &filter, &ids)
        .await
        .unwrap();
    assert!(shorter.snapshot.is_some());
    assert_eq!(shorter.results.len(), 3);
    let first = trace.candidates.iter().find(|c| c.id == ids[2]).unwrap();
    assert_eq!(first.graph_hops, Some(1));
    assert!(first.keyword_rank.is_none());
    assert!(trace.expansion.unwrap().candidates.is_empty());
    h.delete_link(ids[0].clone(), ids[2].clone(), LinkType::References)
        .await
        .unwrap();

    // Give the same eligible endpoint an independent direct vector hit.
    let row = h
        .get(Namespace::Global, ids[2].clone())
        .await
        .unwrap()
        .unwrap();
    let embedding = trial
        .embedder()
        .embed(&[QUERY.into()], EmbedKind::Query)
        .await
        .unwrap()
        .remove(0);
    h.update_vector(
        row.id.clone(),
        embedding,
        "deterministic".into(),
        rb_engine::EMBEDDING_INPUT_VERSION.into(),
        (&row).into(),
    )
    .await
    .unwrap();
    for intact in [true, false] {
        if !intact {
            h.delete_link(ids[1].clone(), ids[2].clone(), LinkType::References)
                .await
                .unwrap();
        }
        let (direct, trace) = trial
            .recall_traced(QUERY, LIMIT, &filter, &ids)
            .await
            .unwrap();
        assert!(direct.snapshot.is_some());
        let hit = direct
            .results
            .iter()
            .find(|r| r.memory.id == ids[2])
            .unwrap();
        assert!(hit.channels.vector && !hit.channels.fts && !hit.channels.graph);
        assert_eq!(trace.graph_seed.as_ref(), Some(&ids[0]));
        assert!(trace.expansion.unwrap().candidates.is_empty());
    }
    assert_credits(&h, &ids, &[3, 3, 3]).await;
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreign_bridge_cannot_connect_local_notes_or_trigger_expansion() {
    let dir = tempfile::tempdir().unwrap();
    let h = audit_handle(dir.path().join("scope.db"), 1);
    let ids = incident(&h, RESOLUTION).await;
    h.delete_link(ids[0].clone(), ids[1].clone(), LinkType::References)
        .await
        .unwrap();
    let foreign = Namespace::Project("foreign".into());
    let bridge = note(&foreign, "canary deployment");
    let id = bridge.id.clone();
    h.write(bridge, None).await.unwrap();
    h.add_link(reference(&ids[0], &id)).await.unwrap();
    h.add_link(reference(&id, &ids[2])).await.unwrap();
    let (out, trace) = engine(&h)
        .with_graph_trial(GraphTrial::Admit)
        .recall_traced(QUERY, LIMIT, &Default::default(), &ids)
        .await
        .unwrap();
    assert!(out.snapshot.is_some());
    assert!(out.results.iter().map(|r| &r.memory.id).eq(&ids[..1]));
    assert!(out.results[0].memory.links.is_empty());
    assert!(trace.expansion.is_none());
    assert_credits(&h, &ids, &[1, 0, 0]).await;
    assert_eq!(h.get(foreign, id).await.unwrap().unwrap().access_count, 0);
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsupported_continuation_is_traversed_but_never_credited() {
    let dir = tempfile::tempdir().unwrap();
    let h = audit_handle(dir.path().join("unrelated.db"), 1);
    let ids = incident(&h, "canary scheduling").await;
    let (out, trace) = engine(&h)
        .with_graph_trial(GraphTrial::Admit)
        .recall_traced(QUERY, LIMIT, &Default::default(), &ids)
        .await
        .unwrap();
    assert!(out.snapshot.is_some());
    assert!(out.results.iter().map(|r| &r.memory.id).eq(&ids[..2]));
    let candidate = &trace.expansion.unwrap().candidates[0];
    assert_eq!(candidate.id, ids[2]);
    assert!(!candidate.supported && !candidate.served && !candidate.credited);
    assert_credits(&h, &ids, &[1, 1, 0]).await;
    h.shutdown().await;
}
