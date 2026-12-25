//! #85 topology/history/ID regressions; deterministic probes are not semantic proof.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use rb_embed::DeterministicProvider;
use rb_eval::assertion_precision::assert_exact_ids;
use rb_eval::coding_memory::{run_replay, run_with, QueryReport, VECTOR_PATH};
use rb_types::MemoryId;

fn id(number: u32) -> MemoryId {
    format!("12470000-0000-4000-8000-{number:012}")
        .parse()
        .unwrap()
}

/// One-hop-only evidence must really be absent from both direct channels.
#[tokio::test]
async fn graph_fixture_has_exact_topology_and_never_disguises_two_hop_as_pass() {
    let report = run_with(|| Ok(DeterministicProvider::new(32)))
        .await
        .unwrap();
    let one = report
        .cases
        .iter()
        .find(|c| c.id == "controlled-one-hop-incident")
        .unwrap();
    let query = &one.queries[0];
    assert!(one.passed, "{:?}", query.failures);
    let candidates = query.candidates.as_ref().unwrap();
    assert!(candidates.topology_passed);
    assert!(!candidates.keyword_ids.contains(&id(5)));
    assert!(!candidates.vector_ids.contains(&id(5)));
    let incident = query
        .returned_evidence
        .iter()
        .find(|r| r.id == id(5))
        .unwrap();
    assert!(incident.channels.graph && !incident.channels.fts && !incident.channels.vector);

    let two = report
        .cases
        .iter()
        .find(|c| c.id == "controlled-two-hop-incident")
        .unwrap();
    assert_eq!(two.category, "unsupported_two_hop");
    let query = &two.queries[0];
    assert!(query.candidates.as_ref().unwrap().topology_passed);
    assert!(query.assertion.extra_ids.is_empty());
    if !query.returned_evidence.iter().any(|row| row.id == id(8)) {
        assert!(!two.passed && !query.passed);
        assert!(query.assertion.missing_ids.contains(&id(8).to_string()));
        assert!(query.failures.iter().any(|f| f == "missing_evidence"));
    }
}

/// Current recall and explicit history have different, fixed evidence contracts.
#[tokio::test]
async fn current_and_prior_use_active_recall_and_explicit_history() {
    let report = run_with(|| Ok(DeterministicProvider::new(32)))
        .await
        .unwrap();
    let case = report
        .cases
        .iter()
        .find(|c| c.id == "current-and-prior-decision")
        .unwrap();
    assert!(case.passed, "{:?}", case.queries);
    assert_eq!(case.queries[0].assertion.returned_ids, [id(10).to_string()]);
    assert!(case.queries[0].forbidden_returned_ids.is_empty());
    let prior = &case.queries[1];
    assert!(prior.candidates.is_none() && prior.returned_evidence.is_empty());
    let history = prior.history.as_ref().unwrap();
    assert_eq!(
        history
            .chain
            .iter()
            .map(|e| e.id.clone())
            .collect::<Vec<_>>(),
        [id(9), id(10)]
    );
    assert!(history.chain[0].archived && !history.chain[0].current);
    assert!(!history.chain[1].archived && history.chain[1].current);
    assert!(!history.truncated);
}

/// Opposing near-identical facts remain distinct, contested, and not merged.
#[tokio::test]
async fn conflict_requires_both_exact_ids_and_forbids_obsolete_instruction() {
    let report = run_with(|| Ok(DeterministicProvider::new(32)))
        .await
        .unwrap();
    let case = report
        .cases
        .iter()
        .find(|c| c.id == "near-identical-conflicting-instructions")
        .unwrap();
    assert!(case.passed, "{:?}", case.queries[0]);
    assert!(case.queries[0].forbidden_returned_ids.is_empty());
    assert!(case.queries[0].failures.is_empty());
}

/// Missing semantic inputs are a hard failure, not keyword fallback or fake vectors.
#[tokio::test]
async fn empty_real_fixture_fails_closed() {
    let error = run_replay(r#"{"model_id":"all-MiniLM-L6-v2","dim":384,"vectors":[]}"#)
        .await
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<rb_types::Error>(),
        Some(rb_types::Error::Embedding(_))
    ));
}

/// Record only new #85 semantic inputs using the real local model, never Voyage.
#[cfg(feature = "record-local")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "manual local ONNX recording; isolated #85 inputs only"]
async fn record_coding_memory_local_vectors() {
    use rb_embed::EmbeddingProvider;
    use rb_engine::MemoryEngine;
    use rb_eval::{
        backend::{eval_namespace, SqliteBackend},
        RecordingProvider,
    };
    let local = rb_embed::LocalProvider::load("all-MiniLM-L6-v2").unwrap();
    let recorder = RecordingProvider::new(local);
    let engine = MemoryEngine::new(
        SqliteBackend::in_memory(recorder.dim()).unwrap(),
        recorder,
        eval_namespace(),
    );
    rb_eval::coding_memory::record_inputs(&engine)
        .await
        .unwrap();
    let fixture = engine.embedder().fixture("Real local all-MiniLM-L6-v2 #85-only development vectors; no frozen corpus or sealed holdout. Graph-only documents are recorded even though their stored vectors are deliberately omitted. Regenerate: cargo test --locked -p rb-eval --features record-local --test coding_memory record_coding_memory_local_vectors -- --ignored --exact --nocapture").unwrap();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(VECTOR_PATH);
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&fixture).unwrap() + "\n",
    )
    .unwrap();
    println!(
        "Recorded {} real vectors into {}",
        fixture.vectors.len(),
        path.display()
    );
}

/// Verify the evidence independently of the runner's verdict, even for diagnostics.
fn check_observation(query: &QueryReport, label: &serde_json::Value, category: &str) {
    let ids = |field: &str| -> Vec<MemoryId> {
        label.get(field).map_or_else(Vec::new, |value| {
            serde::Deserialize::deserialize(value).unwrap()
        })
    };
    assert_eq!(label["query"], query.query);
    assert_eq!(label["limit"], query.limit);
    assert_eq!(query.expect_abstention, label["expect_abstention"] == true);
    assert_eq!(query.forbidden_ids, ids("forbidden_ids"));
    let contested = ids("expected_contested_ids");
    assert_eq!(query.expected_contested_ids, contested);
    assert!(assert_exact_ids(&contested, &query.observed_contested_ids).passed);
    assert_eq!(query.expected_current_ids, ids("expected_current_ids"));
    assert_eq!(query.expected_archived_ids, ids("expected_archived_ids"));
    assert_ne!(
        query.abstain_reason,
        Some(rb_types::AbstainReason::DegradedBackend)
    );
    let observed: Vec<_> = if label.get("history_target").is_some() {
        assert_eq!(query.surface, "SqliteStore::memory_history");
        assert!(query.candidates.is_none() && query.returned_evidence.is_empty());
        let history = query.history.as_ref().unwrap();
        assert!(!history.truncated && !history.cycle_detected);
        for entry in &history.chain {
            assert_eq!(entry.contested, contested.contains(&entry.id));
            assert_eq!(
                entry.current,
                query.expected_current_ids.contains(&entry.id)
            );
            assert_eq!(
                entry.archived,
                query.expected_archived_ids.contains(&entry.id)
            );
            assert_eq!(
                entry.is_target,
                label["history_target"] == entry.id.to_string()
            );
        }
        history.chain.iter().map(|entry| entry.id.clone()).collect()
    } else {
        assert_eq!(query.surface, "MemoryEngine::recall_with_status");
        assert!(query.history.is_none());
        let candidates = query.candidates.as_ref().unwrap();
        assert!(candidates.topology_passed);
        if let Some(graph) = label.get("graph_only") {
            let target: MemoryId = graph["target"].as_str().unwrap().parse().unwrap();
            assert_eq!(graph["seed"], candidates.keyword_ids[0].to_string());
            assert_eq!(graph["hops"], candidates.authored_hops.unwrap());
            assert_eq!(candidates.graph_only_target.as_ref(), Some(&target));
            assert!(!candidates.keyword_ids.contains(&target));
            assert!(!candidates.vector_ids.contains(&target));
        }
        for row in &query.returned_evidence {
            let hits = row.channels;
            assert!(row.score.is_finite() && (hits.fts || hits.vector || hits.graph));
            assert!(!hits.fts || candidates.keyword_ids.contains(&row.id));
            assert!(!hits.vector || candidates.vector_ids.contains(&row.id));
            if category == "direct_multi_fact" {
                assert!(hits.fts || hits.vector);
            }
            if Some(&row.id) == candidates.graph_only_target.as_ref() {
                assert!(hits.graph && !hits.fts && !hits.vector);
            }
        }
        query
            .returned_evidence
            .iter()
            .map(|row| row.id.clone())
            .collect()
    };
    assert!(observed.len() <= query.limit);
    let assertion = assert_exact_ids(&ids("expected_ids"), &observed);
    assert_eq!(query.assertion, assertion);
    let forbidden: Vec<_> = observed
        .iter()
        .filter(|id| query.forbidden_ids.contains(id))
        .cloned()
        .collect();
    assert_eq!(query.forbidden_returned_ids, forbidden);
    let mut failures = Vec::new();
    if query.expect_abstention != query.abstain_reason.is_some()
        || (query.expect_abstention && !observed.is_empty())
    {
        failures.push("abstention_contract");
    }
    for (ids, reason) in [
        (&assertion.missing_ids, "missing_evidence"),
        (&assertion.extra_ids, "extra_evidence"),
        (&assertion.duplicate_ids, "duplicate_evidence"),
    ] {
        if !ids.is_empty() {
            failures.push(reason);
        }
    }
    if !forbidden.is_empty() {
        failures.push("forbidden_evidence");
    }
    assert_eq!(query.passed, failures.is_empty());
    assert_eq!(query.failures.len(), failures.len());
    for reason in failures {
        assert!(query.failures.iter().any(|f| f == reason), "{query:?}");
    }
}

/// Offline recorded development replay; only recording itself is opt-in.
#[tokio::test]
async fn replay_coding_memory_recorded_vectors() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(VECTOR_PATH);
    let report = run_replay(&std::fs::read_to_string(path).unwrap())
        .await
        .unwrap();
    assert_eq!(report.schema_version, 1);
    assert_eq!(report.model_id, "all-MiniLM-L6-v2");
    assert_eq!(
        report.fixture_sha256,
        "42320615cbd5f781d0a7ffb531526b88813c89332a143928890414d910c7de80"
    );
    assert_eq!(
        report.vectors_sha256.unwrap(),
        "489511cb2abf0a3ee9d8107a805efb86209340b765be6e7ea40fedebc2f73e79"
    );
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/coding_memory.json")).unwrap();
    let labels = fixture["cases"].as_array().unwrap();
    assert_eq!(report.cases.len(), labels.len());
    for (case, label) in report.cases.iter().zip(labels) {
        assert_eq!(label["id"], case.id);
        assert_eq!(label["category"], case.category);
        let queries = label["queries"].as_array().unwrap();
        assert_eq!(case.queries.len(), queries.len());
        for (query, label) in case.queries.iter().zip(queries) {
            check_observation(query, label, &case.category);
        }
        assert_eq!(case.passed, case.queries.iter().all(|query| query.passed));
        match case.id.as_str() {
            "indexed-decision-and-incident"
            | "controlled-one-hop-incident"
            | "current-and-prior-decision"
            | "near-identical-conflicting-instructions" => {
                assert!(case.passed, "{case:?}");
            }
            "unanswered-deployment-region" | "controlled-two-hop-incident" => {
                println!("diagnostic: {}", serde_json::to_string(case).unwrap());
            }
            _ => unreachable!("unreviewed coding case"),
        }
    }
}
