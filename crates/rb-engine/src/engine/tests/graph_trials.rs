use super::*;
use crate::{FixedRepoState, GraphTrial};
use rb_types::{GraphTarget, MemoryState, RecallFilter};

const QUERY: &str = "orchestrator rollback";
const RESOLUTION: &str = "Canary rollback restored traffic";

fn chain(
    trial: GraphTrial,
    endpoint: &str,
) -> (
    MemoryEngine<MockBackend, KindLoggingProvider>,
    [MemoryId; 3],
) {
    let ns = Namespace::Project("rb".into());
    let now = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let eng = MemoryEngine::new(
        MockBackend::default(),
        KindLoggingProvider {
            kinds: Default::default(),
        },
        ns.clone(),
    )
    .with_graph_trial(trial)
    .with_fixed_now(now);
    let backend = eng.backend();
    let ids = ["Orchestrator rollback policy", "Canary metrics", endpoint].map(|text| {
        let mut row = note(ns.clone(), text, MemoryType::Insight, 7, &["ops"]);
        row.created_at = now;
        let id = row.id.clone();
        backend.insert_note(row);
        id
    });
    backend.set_keyword_results(vec![ids[0].clone()]);
    backend.set_vector_results(vec![]);
    backend.set_graph_neighbors(ids[0].clone(), vec![(ids[1].clone(), 1)]);
    let mut paths = backend.paths.lock().unwrap();
    paths.examined = 1;
    paths.targets.push(GraphTarget {
        bridges: vec![ids[1].clone()],
        note: backend.note_of(&ids[2]).unwrap(),
        observations: vec![],
        dependency_review: false,
    });
    drop(paths);
    (eng, ids)
}

#[tokio::test]
async fn only_independently_supported_path_is_served_and_credited() {
    for trial in [GraphTrial::Discover, GraphTrial::Admit] {
        for text in [
            RESOLUTION,
            "Canary scheduling",
            "Canary orchestrator scheduling",
            "Rollback reminder",
        ] {
            let (eng, ids) = chain(trial, text);
            let (out, trace) = eng
                .recall_traced(QUERY, 3, &Default::default(), &ids)
                .await
                .unwrap();
            let admit = trial == GraphTrial::Admit && text == RESOLUTION;
            assert_eq!(out.executed_graph, Some(trial));
            assert!(out.snapshot.is_some());
            assert!(out
                .results
                .iter()
                .map(|r| &r.memory.id)
                .eq(&ids[..2 + usize::from(admit)]));
            assert_eq!(trace.discovered_count, 2);
            let expansion = trace.expansion.unwrap();
            assert_eq!(expansion.examined, 1);
            let [hit] = expansion.candidates.as_slice() else {
                unreachable!()
            };
            assert_eq!((&hit.id, hit.graph_hops), (&ids[2], 2));
            assert!((hit.score - 0.136).abs() < 1e-6 && (hit.floor - 0.144).abs() < 1e-6);
            assert_eq!(
                (hit.supported, hit.served, hit.credited),
                (admit, admit, admit)
            );
            if admit {
                let result = &out.results[2];
                assert_eq!(result.score, hit.score);
                assert!(result.channels.graph && !result.channels.fts && !result.channels.vector);
                assert_eq!(result.channel_scores.unwrap().graph, Some(0.5));
            }
            assert_eq!(
                eng.embedder().kinds.lock().unwrap().as_slice(),
                &[EmbedKind::Query]
            );
            let backend = eng.backend();
            assert_eq!(backend.record_access_count(), 1);
            for (i, id) in ids.iter().enumerate() {
                assert_eq!(
                    backend.note_of(id).unwrap().access_count,
                    if i < 2 || admit { 1 } else { 0 }
                );
            }
            let requests = backend.path_requests.lock().unwrap();
            let [req] = requests.as_slice() else {
                unreachable!()
            };
            assert_eq!((&req.seed, req.generation), (&ids[0], 3));
            assert_eq!(req.bridges, ids[1..2]);
            assert_eq!(req.seen, ids[..2]);
        }
    }
}

#[tokio::test]
async fn missing_query_evidence_and_ambiguity_never_waive_the_floor() {
    for query in [
        "orchestrator",
        "rollback",
        "rollback rollback",
        "different rollback",
        "what is rollback",
    ] {
        let (eng, _) = chain(GraphTrial::Admit, RESOLUTION);
        assert_eq!(
            eng.recall(query, 4, &Default::default())
                .await
                .unwrap()
                .len(),
            2
        );
    }
    let (eng, ids) = chain(GraphTrial::Admit, "Lunch with rollback organizers");
    eng.backend()
        .notes
        .lock()
        .unwrap()
        .get_mut(&ids[1])
        .unwrap()
        .content = "Canary with metrics".into();
    assert_eq!(
        eng.recall(QUERY, 3, &Default::default())
            .await
            .unwrap()
            .len(),
        2
    );
    for truncated in [false, true] {
        let (eng, ids) = chain(GraphTrial::Admit, RESOLUTION);
        {
            let mut paths = eng.backend().paths.lock().unwrap();
            if truncated {
                paths.truncated = true;
            } else {
                // An untraced competing answer must still veto admission.
                let mut other = paths.targets[0].clone();
                other.note.id = MemoryId::new();
                paths.targets.push(other);
                paths.examined = 2;
            }
        }
        let (out, trace) = eng
            .recall_traced(QUERY, 4, &Default::default(), &ids)
            .await
            .unwrap();
        let expansion = trace.expansion.unwrap();
        assert_eq!(expansion.truncated, truncated);
        assert_eq!(expansion.ambiguous, !truncated);
        assert_eq!(expansion.candidates[0].supported, !truncated);
        assert_eq!(expansion.excluded_count, usize::from(!truncated));
        assert_eq!(expansion.candidates.len(), 1);
        assert!(!expansion.candidates[0].credited && !expansion.candidates[0].served);
        assert_eq!(out.results.len(), 2);
    }
}

#[tokio::test]
async fn expansion_preserves_warnings_even_without_tracing_and_never_exposes_outgoing_ids() {
    let (eng, ids) = chain(GraphTrial::Admit, RESOLUTION);
    let eng = eng
        .with_qualification(Qualification::Joint)
        .with_repo_state_provider(Arc::new(FixedRepoState::new(Some(
            rb_types::RepoSnapshot::at("bbbbbbbb"),
        ))));
    let backend = eng.backend();
    backend.link_contradicts(&ids[1], &ids[2]);
    {
        let mut paths = backend.paths.lock().unwrap();
        let target = &mut paths.targets[0];
        target.note.contested = true;
        target.dependency_review = true;
        let mut file =
            rb_types::MemoryAnchor::new(rb_types::AnchorKind::File, "src/db.rs").unwrap();
        file.file_hash = Some("a".repeat(64));
        target.observations.push(rb_types::RecordedObservation {
            observation: rb_types::AnchorObservation::of(
                ids[2].clone(),
                &file,
                rb_types::AnchorStatus::Changed,
                Some("b".repeat(64)),
                None,
            ),
            state: rb_types::ObservedRepoState {
                head_commit: Some("bbbbbbbb".into()),
                worktree_clean: true,
            },
        });
        target.note.anchors.push(file);
    }
    let results = eng.recall(QUERY, 4, &Default::default()).await.unwrap();
    let hit = &results[2];
    assert!(hit.memory.contested && hit.dependency_review && hit.stale);
    assert_eq!(hit.stale_reason, Some(rb_types::StaleReason::AnchorChanged));
    assert!(results[1].memory.contested);
    assert!(results.iter().all(|r| r.memory.links.is_empty()));
    backend.set_fail_record_access(true);
    let (_, trace) = eng
        .recall_traced(QUERY, 4, &Default::default(), &ids)
        .await
        .unwrap();
    let expansion = trace.expansion.unwrap();
    assert!(expansion.candidates[0].served && !expansion.candidates[0].credited);
}

#[tokio::test]
async fn excluded_nodes_never_contribute_a_path_or_access() {
    for i in 0..3 {
        for reason in ["scope", "state", "trust", "confidence", "tags", "contested"] {
            let (eng, ids) = chain(GraphTrial::Admit, RESOLUTION);
            let backend = eng.backend();
            let mut excluded = backend.note_of(&ids[i]).unwrap();
            match reason {
                "scope" => excluded.namespace = Namespace::Project("foreign".into()),
                "state" => excluded.archived_at = Some(eng.now()),
                "trust" => excluded.legacy_unknown = true,
                "confidence" => excluded.confidence = 0.0,
                "tags" => excluded.tags.clear(),
                "contested" => excluded.contested = true,
                _ => unreachable!(),
            }
            if i == 2 {
                backend.paths.lock().unwrap().targets[0].note = excluded;
            } else {
                backend.insert_note(excluded);
                if reason == "contested" {
                    backend.link_contradicts(&ids[i], &ids[2]);
                }
            }
            let filter = RecallFilter {
                tags: vec!["ops".into()],
                contested: Some(false),
                ..Default::default()
            };
            let (out, trace) = eng.recall_traced(QUERY, 4, &filter, &ids).await.unwrap();
            assert!(out.results.iter().all(|r| r.memory.id != ids[i]
                && r.memory.id != ids[2]
                && r.memory.links.is_empty()));
            assert_eq!(
                backend.path_requests.lock().unwrap().len(),
                usize::from(i == 2)
            );
            assert!(trace.expansion.is_none_or(|e| e.candidates.is_empty()));
            assert_eq!(backend.note_of(&ids[2]).unwrap().access_count, 0);
        }
    }
}

#[tokio::test]
async fn skip_without_active_linear_selected_prefix_capacity_and_opening() {
    for case in [
        "full", "seed", "bridge", "rrf", "archived", "all", "refused", "open", "baseline",
    ] {
        let (mut eng, ids) = chain(GraphTrial::Admit, RESOLUTION);
        let mut filter = RecallFilter::default();
        let mut limit = 3;
        match case {
            "full" => limit = 2,
            "seed" => eng.backend().set_keyword_results(vec![]),
            "bridge" => eng.backend().set_graph_neighbors(ids[0].clone(), vec![]),
            "rrf" => eng = eng.with_fusion_mode(FusionMode::Rrf),
            "archived" => {
                filter.state = MemoryState::Archived;
                for row in eng.backend().notes.lock().unwrap().values_mut() {
                    row.archived_at = Some(eng.now());
                }
            }
            "all" => filter.state = MemoryState::All,
            "refused" => eng = eng.with_abstain_threshold(Some(0.9)),
            "open" => *eng.backend().audit_fault.lock().unwrap() = Some("open"),
            "baseline" => eng.graph_trial = None,
            _ => unreachable!(),
        }
        let (out, trace) = eng
            .recall_traced(QUERY, limit, &filter, &ids)
            .await
            .unwrap();
        assert_eq!(
            out.executed_graph.is_some(),
            !matches!(case, "rrf" | "baseline")
        );
        assert!(
            trace.expansion.is_none() && eng.backend().path_requests.lock().unwrap().is_empty(),
            "{case}"
        );
        if case == "refused" {
            assert!(out.results.is_empty() && trace.withheld);
        }
    }
    let (eng, _) = chain(GraphTrial::Admit, RESOLUTION);
    let eng = MemoryEngine::new(eng.backend, QueryFailingProvider, eng.namespace)
        .with_graph_trial(GraphTrial::Admit);
    let out = eng
        .recall_with_status(QUERY, 4, &Default::default())
        .await
        .unwrap();
    assert!(out.degraded && eng.backend().path_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn earlier_candidates_even_below_floor_cannot_reappear_as_expansion() {
    for channel in ["keyword", "vector", "one-hop", "weak"] {
        let (eng, ids) = chain(GraphTrial::Admit, RESOLUTION);
        let backend = eng.backend();
        match channel {
            "keyword" => backend.set_keyword_results(vec![ids[0].clone(), ids[2].clone()]),
            "vector" => backend.set_vector_results(vec![(ids[2].clone(), 0.2)]),
            "weak" => backend.set_vector_results(vec![(ids[2].clone(), 1.0)]),
            "one-hop" => backend.set_graph_neighbors(
                ids[0].clone(),
                vec![(ids[1].clone(), 1), (ids[2].clone(), 1)],
            ),
            _ => unreachable!(),
        }
        let (out, trace) = eng
            .recall_traced(QUERY, 5, &Default::default(), &ids)
            .await
            .unwrap();
        assert!(backend.path_requests.lock().unwrap()[0]
            .seen
            .contains(&ids[2]));
        assert!(trace.expansion.unwrap().candidates.is_empty());
        assert_eq!(out.results.len(), if channel == "weak" { 2 } else { 3 });
        if let Some(hit) = out.results.iter().find(|r| r.memory.id == ids[2]) {
            assert_eq!(hit.channels.graph, channel == "one-hop");
            assert_eq!(hit.channels.fts, channel == "keyword");
            assert_eq!(hit.channels.vector, channel == "vector");
        }
    }
}

#[tokio::test]
async fn only_the_first_four_served_bridges_are_read_and_a_fifth_vetoes_admission() {
    for count in [4, 5] {
        let (eng, ids) = chain(GraphTrial::Admit, RESOLUTION);
        let backend = eng.backend();
        let mut bridges = vec![ids[1].clone()];
        for _ in 1..count {
            let mut bridge = backend.note_of(&ids[1]).unwrap();
            bridge.id = MemoryId::new();
            bridges.push(bridge.id.clone());
            backend.insert_note(bridge);
        }
        backend.set_graph_neighbors(
            ids[0].clone(),
            bridges.iter().map(|id| (id.clone(), 1)).collect(),
        );
        let (out, trace) = eng
            .recall_traced(QUERY, 8, &Default::default(), &ids)
            .await
            .unwrap();
        let expansion = trace.expansion.unwrap();
        assert_eq!(expansion.truncated, count == 5);
        assert_eq!(
            backend.path_requests.lock().unwrap()[0].bridges,
            bridges[..4]
        );
        assert_eq!(
            out.results.iter().any(|r| r.memory.id == ids[2]),
            count == 4
        );
    }
}

#[tokio::test]
async fn joint_exclusion_cannot_be_reversed_by_a_supported_path() {
    let (eng, ids) = chain(GraphTrial::Admit, RESOLUTION);
    // A vector-attributed bridge must pass its own qualification instead of inheriting the seed.
    eng.backend()
        .set_vector_results(vec![(ids[1].clone(), 1.0)]);
    let eng = eng.with_qualification(Qualification::Joint);
    let (out, trace) = eng
        .recall_traced(QUERY, 4, &Default::default(), &ids)
        .await
        .unwrap();
    assert_eq!(out.results.len(), 1);
    assert_eq!(out.results[0].memory.id, ids[0]);
    assert_eq!(trace.candidates[1].disposition, Disposition::Unsupported);
    assert!(trace.expansion.is_none() && eng.backend().path_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn mandatory_dispute_failure_propagates_and_optional_warning_failure_prevents_expansion() {
    let (eng, _) = chain(GraphTrial::Admit, RESOLUTION);
    let backend = eng.backend();
    backend.set_fail_contradicts(true);
    let filter = RecallFilter {
        contested: Some(false),
        ..Default::default()
    };
    assert!(eng.recall(QUERY, 3, &filter).await.is_err());
    for disputes in [true, false] {
        backend.set_fail_contradicts(disputes);
        backend.set_fail_dependency_reviews(!disputes);
        let out = eng
            .recall_with_status(QUERY, 3, &Default::default())
            .await
            .unwrap();
        assert!(out.snapshot.is_none());
        assert_eq!(out.results.len(), 2);
        assert!(backend.path_requests.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn graph_receipt_never_exposes_an_unselected_bridge_or_unverified_endpoint() {
    let (eng, ids) = chain(GraphTrial::Admit, RESOLUTION);
    let backend = eng.backend();
    backend.paths.lock().unwrap().targets[0].bridges = vec![MemoryId::new()];
    let (out, trace) = eng
        .recall_traced(QUERY, 3, &Default::default(), &ids)
        .await
        .unwrap();
    assert_eq!(out.results.len(), 2);
    assert!(trace.expansion.unwrap().candidates.is_empty());
    backend.paths.lock().unwrap().targets[0].bridges = vec![ids[1].clone()];
    *backend.audit_fault.lock().unwrap() = Some("changing");
    let (out, trace) = eng
        .recall_traced(QUERY, 3, &Default::default(), &ids)
        .await
        .unwrap();
    assert_eq!(out.results.len(), 2);
    assert!(trace.expansion.unwrap().candidates.is_empty());
    assert_eq!(backend.note_of(&ids[2]).unwrap().access_count, 0);
}

#[tokio::test]
async fn endpoint_uses_real_confidence_and_session_priors_and_is_redacted_after_selection() {
    let (eng, ids) = chain(GraphTrial::Admit, RESOLUTION);
    {
        let mut paths = eng.backend().paths.lock().unwrap();
        let target = &mut paths.targets[0];
        target.note.session_id = Some("incident".into());
        target.note.confidence = 0.5;
    }
    let (out, trace) = eng
        .recall_traced(QUERY, 3, &Default::default(), &ids)
        .await
        .unwrap();
    let expansion = trace.expansion.unwrap();
    let row = &expansion.candidates[0];
    assert!((row.score - 0.0408).abs() < 1e-6 && (row.floor - 0.0576).abs() < 1e-6);
    assert_eq!(out.results[2].score, row.score);
    let (out, trace) = eng
        .recall_traced(QUERY, 3, &Default::default(), &ids[..2])
        .await
        .unwrap();
    assert_eq!(out.results[2].memory.id, ids[2]);
    let hidden = trace.expansion.unwrap();
    assert!(hidden.candidates.is_empty() && hidden.excluded_count == 1);
}

#[tokio::test]
async fn failed_or_racing_read_never_certifies_or_credits_expansion() {
    for fault in ["paths", "close", "missing"] {
        let (eng, ids) = chain(GraphTrial::Admit, RESOLUTION);
        *eng.backend().audit_fault.lock().unwrap() = Some(fault);
        let (out, trace) = eng
            .recall_traced(QUERY, 3, &Default::default(), &ids)
            .await
            .unwrap();
        let expansion = trace.expansion.unwrap();
        assert!(expansion.failed && expansion.candidates.is_empty());
        assert!(out.snapshot.is_none());
        assert_eq!(out.results.len(), 2);
        assert_eq!(eng.backend().note_of(&ids[2]).unwrap().access_count, 0);
    }
}
