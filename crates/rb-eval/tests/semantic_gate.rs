//! W4.1 production-embedding gate and scheduled fusion diagnostics.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rb_engine::{GraphTrial, Qualification};
use rb_eval::runner::run_corpus_with_receipt;
use rb_eval::strategy::Strategy;
use rb_eval::{
    build_engine_with_at, check_semantic_floors, load_semantic_gate, EvalReport, FusionMode,
    QualityFloors,
};
use serde_json::json;

struct GateRun {
    report: EvalReport,
    executed_fusion: FusionMode,
    queries: usize,
    returned_rows: usize,
    content_bytes: usize,
    query_fallbacks: usize,
    fixture_bytes: usize,
}

fn semantic_mode(requested: Strategy) -> anyhow::Result<FusionMode> {
    anyhow::ensure!(
        requested == Strategy::Linear,
        "strategy unavailable for aggregate semantic replay: {requested:?}"
    );
    Ok(FusionMode::Linear)
}

async fn run_locked(
    mode: FusionMode,
    now: chrono::DateTime<chrono::Utc>,
    holdout: bool,
) -> (GateRun, QualityFloors) {
    let inputs = load_semantic_gate()
        .map_err(|_| "invalid frozen inputs")
        .expect("all frozen semantic-gate inputs validate");
    let mut corpus = inputs.corpus;
    if holdout {
        corpus.golden_queries = inputs.holdout_queries;
    }
    let floors = inputs.manifest.floors;
    let fixture_bytes = inputs.fixture_bytes;
    let engine = build_engine_with_at(inputs.replay, now)
        .expect("semantic-gate engine builds")
        .with_fusion_mode(mode);
    // Replay errors may contain a query preview. Only aggregates leave this scope.
    let (run, receipt) = run_corpus_with_receipt(&engine, &corpus)
        .await
        .map_err(|_| "frozen replay failed")
        .expect("strict replay covers every frozen document and query input");
    let query_fallbacks = engine.embedder().query_fallbacks();
    let queries = run.per_query.len();
    assert_eq!(queries, corpus.golden_queries.len());
    assert_eq!(run.report.degraded_queries, 0, "degraded frozen replay");
    assert_eq!(query_fallbacks, 0, "substituted frozen replay");
    let executed_fusion = receipt.expect("missing or incomplete fusion execution");
    assert_eq!(executed_fusion, mode, "unexpected fusion dispatch");
    let returned_rows = run.per_query.iter().map(|d| d.channels.returned).sum();
    let content_bytes = run
        .per_query
        .iter()
        .flat_map(|detail| &detail.ranked_keys)
        .filter_map(|key| corpus.memories.iter().find(|memory| &memory.key == key))
        .map(|memory| memory.content.len())
        .sum();
    (
        GateRun {
            report: run.report,
            executed_fusion,
            queries,
            returned_rows,
            content_bytes,
            query_fallbacks,
            fixture_bytes,
        },
        floors,
    )
}

fn diagnostics(label: &str, run: &GateRun, requested: Strategy) -> serde_json::Value {
    let executed = Strategy::from_execution(run.executed_fusion, false);
    requested.verify(executed).expect("verified semantic arm");
    json!({
        "label": label,
        "requested_strategy": requested,
        "executed_strategy": executed,
        "report": run.report,
        "queries": run.queries,
        "returned_rows": run.returned_rows,
        "returned_content_bytes": run.content_bytes,
        "approx_returned_content_tokens": run.content_bytes.div_ceil(4),
        "fixture_bytes": run.fixture_bytes,
        "query_fallbacks": run.query_fallbacks,
        "offline_provider_requests": 0,
        "provider_cost_usd": 0.0,
    })
}

#[test]
fn semantic_gate_rejects_observation_and_unavailable_arms_before_replay() {
    for requested in [
        Strategy::InstrumentedLinear,
        Strategy::Qualification,
        Strategy::Graph,
        Strategy::Combined,
    ] {
        assert!(semantic_mode(requested).is_err());
    }
}

#[test]
fn unqualified_strategy_label_is_not_an_execution_receipt() {
    let label = Strategy::Qualification;
    assert_eq!(json!(label), "qualification");
    assert!(label.verify(Some(label)).is_err());
}

#[tokio::test]
async fn receipt_requires_completed_queries_and_distinguishes_rrf() {
    let mut corpus = rb_eval::load_committed_corpus().unwrap();
    corpus.memories.truncate(1);
    corpus.golden_queries.truncate(1);
    corpus.dedup_clusters.clear();
    let engine = || {
        rb_eval::build_engine_with(rb_embed::DeterministicProvider::new(32))
            .unwrap()
            .with_fusion_mode(FusionMode::Rrf)
    };
    let (_, receipt) = run_corpus_with_receipt(&engine(), &corpus).await.unwrap();
    assert_eq!(receipt, Some(FusionMode::Rrf));
    assert!(Strategy::Linear
        .verify(receipt.and_then(|mode| Strategy::from_execution(mode, false)))
        .is_err());

    corpus.golden_queries.clear();
    let (_, receipt) = run_corpus_with_receipt(&engine(), &corpus).await.unwrap();
    assert_eq!(receipt, None);
}

#[tokio::test]
async fn qualified_linear_cannot_supply_an_ordinary_linear_receipt() {
    let mut corpus = rb_eval::load_committed_corpus().unwrap();
    corpus.memories.clear();
    corpus.golden_queries.truncate(1);
    corpus.golden_queries[0].query = "synthetic empty store probe".into();
    corpus.golden_queries[0].expected.clear();
    corpus.golden_queries[0].grades.clear();
    let engine = || rb_eval::build_engine_with(rb_embed::DeterministicProvider::new(32)).unwrap();
    for trial in [
        engine().with_qualification(Qualification::Joint),
        engine().with_graph_trial(GraphTrial::Discover),
        engine().with_graph_trial(GraphTrial::Admit),
        engine()
            .with_qualification(Qualification::Joint)
            .with_graph_trial(GraphTrial::Admit),
    ] {
        let (run, receipt) = run_corpus_with_receipt(&trial, &corpus).await.unwrap();
        assert_eq!(run.report.degraded_queries, 0);
        assert_eq!(receipt, None);
    }
}

#[tokio::test]
#[ignore = "manual aggregate-only comparison after freezing the Joint policy"]
async fn qualification_gate_diagnostic() -> anyhow::Result<()> {
    let report = serde_json::to_value(rb_eval::semantic_gate::qualification_gate().await?)?;
    assert!(report["passed"].is_boolean());
    for (split, count) in [("golden", 72), ("holdout", 20)] {
        for arm in ["baseline", "candidate"] {
            let result = &report[split][arm];
            assert_eq!(result["queries"], count);
            assert!(result["p95_latency_us"].is_u64());
            assert_eq!(result["executed_strategy"], result["requested_strategy"]);
        }
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

#[tokio::test]
#[ignore = "manual aggregate-only comparison after freezing the graph admission policy"]
async fn graph_gate_diagnostic() -> anyhow::Result<()> {
    let report = rb_eval::semantic_gate::graph_gate().await?;
    let stock = json!("linear");
    for (arm, strategy) in [
        ("graph", json!({"graph": "admit"})),
        ("combined", json!("combined")),
    ] {
        let pair = &report[arm];
        for (split, count) in [("golden", 72), ("holdout", 20)] {
            let comparison = &pair[split];
            assert!(comparison["snapshots_passed"].is_boolean());
            for (side, expected) in [("baseline", &stock), ("candidate", &strategy)] {
                let result = &comparison[side];
                assert_eq!(result["queries"], count);
                assert_eq!(&result["requested_strategy"], expected);
                assert_eq!(&result["executed_strategy"], expected);
                assert!(result.get("per_query").is_none());
                assert!(result.get("samples").is_none());
            }
        }
        assert_eq!(
            pair["passed"],
            pair["golden"]["passed"] == true && pair["holdout"]["passed"] == true
        );
    }
    assert_eq!(
        report["passed"],
        report["graph"]["passed"] == true && report["combined"]["passed"] == true
    );
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// A missing query vector can still produce lexical hits without a substitution.
#[tokio::test]
async fn missing_development_query_counts_degradation_without_fallback() {
    let mut corpus = rb_eval::load_committed_corpus().unwrap();
    corpus.memories.truncate(1);
    corpus.golden_queries.truncate(1);
    corpus.dedup_clusters.clear();
    let memory = &corpus.memories[0];
    let query = &mut corpus.golden_queries[0];
    query.query = format!("{} unrecordeddevelopmentprobe", memory.content);
    query.expected = vec![memory.key.clone()];
    query.grades.clear();
    let engine =
        rb_eval::build_engine_with(rb_eval::ReplayProvider::committed_strict().unwrap()).unwrap();
    let (run, receipt) = run_corpus_with_receipt(&engine, &corpus).await.unwrap();
    assert_eq!(receipt, None);
    assert_eq!(run.per_query[0].channels.fts, 1);
    assert_eq!(engine.embedder().query_fallbacks(), 0);
    assert_eq!(json!(run.report)["degraded_queries"], 1);
}

#[tokio::test]
async fn production_embedding_linear_gate_passes_goldens_and_untouched_holdout() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .to_utc();
    let requested = Strategy::Linear;
    let mode = semantic_mode(requested).expect("supported semantic strategy");
    let (golden, floors) = run_locked(mode, now, false).await;
    let (holdout, _) = run_locked(mode, now, true).await;

    check_semantic_floors("golden", &golden.report, floors)
        .expect("golden aggregate meets every preregistered floor");
    check_semantic_floors("holdout", &holdout.report, floors)
        .expect("untouched holdout aggregate meets every preregistered floor");

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "gate": "W4.1-production-embedding",
            "fusion_mode": format!("{mode:?}"),
            "golden": diagnostics("golden", &golden, requested),
            "holdout": diagnostics("holdout-aggregate-only", &holdout, requested),
            "decision": "keep_linear",
        }))
        .unwrap()
    );
}

#[tokio::test]
#[ignore = "scheduled/manual aggregate-only diagnostic: runs Linear and RRF at five \
            preregistered chronological instants; it does not change the default"]
async fn five_seed_linear_rrf_diagnostic() {
    let manifest = load_semantic_gate()
        .map_err(|_| "invalid frozen inputs")
        .expect("gate inputs validate")
        .manifest;
    let mut rows = Vec::new();

    for seed in &manifest.chronological_seeds {
        let now = chrono::DateTime::parse_from_rfc3339(seed).unwrap().to_utc();
        for mode in [FusionMode::Linear, FusionMode::Rrf] {
            let (golden, _) = run_locked(mode, now, false).await;
            let (holdout, _) = run_locked(mode, now, true).await;
            rows.push(json!({
                "seed": seed,
                "mode": format!("{mode:?}"),
                "golden_executed_fusion": format!("{:?}", golden.executed_fusion),
                "holdout_executed_fusion": format!("{:?}", holdout.executed_fusion),
                "golden": golden.report,
                "holdout": holdout.report,
            }));
        }
    }

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "gate": "W4.1-five-seed-fusion-diagnostic",
            "holdout_policy": "aggregate-only",
            "default_decision": manifest.default_decision,
            "runs": rows,
        }))
        .unwrap()
    );
}
