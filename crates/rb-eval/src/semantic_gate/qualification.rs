//! Matched, offline Linear versus frozen trials. No traces or per-query output.
use super::{
    check_semantic_floors, load_semantic_gate, Corpus, EvalReport, QualityFloors,
    SemanticGateInputs,
};
use crate::metrics::latency_percentile;
use crate::runner::{build_engine_with, eval_now, run_dispatched, Dispatch};
use crate::strategy::{Strategy, TrialStrategy};
use crate::ReplayProvider;
use anyhow::{anyhow, ensure, Result};
use rb_embed::{EmbedKind, EmbeddingProvider};
use rb_engine::{GraphTrial, Qualification};
use rb_search::FusionMode;
use serde::Serialize;
use std::sync::atomic::{AtomicUsize, Ordering};

const JOINT: TrialStrategy = TrialStrategy::Qualification(Qualification::Joint);
const GRAPH: TrialStrategy = TrialStrategy::Graph(GraphTrial::Admit);
const MAX_LOSS: f64 = 0.01;
const MAX_LATENCY_INCREASE_PERCENT: u64 = 10;

/// Replay each frozen split on two fresh stores, using the same strict recording,
/// pinned clock and query order. Gate failures are evidence; incomplete replays
/// and unverifiable execution return an error instead of a partial report.
pub async fn qualification_gate() -> Result<impl Serialize> {
    trial_gate(&mut frozen_inputs()?, JOINT).await
}

/// Test each admission policy against its own fresh stock Linear replay.
/// Keep the independent verdicts even if the combined policy regresses.
pub async fn graph_gate() -> Result<serde_json::Value> {
    let mut inputs = frozen_inputs()?;
    let graph = trial_gate(&mut inputs, GRAPH).await?;
    let combined = trial_gate(&mut inputs, TrialStrategy::Combined).await?;
    Ok(serde_json::json!({
        "passed": graph["passed"] == true && combined["passed"] == true,
        "graph": graph,
        "combined": combined,
    }))
}

fn frozen_inputs() -> Result<SemanticGateInputs> {
    load_semantic_gate().map_err(|_| anyhow!("invalid frozen semantic inputs"))
}

async fn trial_gate(
    inputs: &mut SemanticGateInputs,
    trial: TrialStrategy,
) -> Result<serde_json::Value> {
    let manifest = &inputs.manifest;
    let corpus = &mut inputs.corpus;
    let golden = pair(corpus, &inputs.replay, manifest.floors, trial).await?;
    std::mem::swap(&mut corpus.golden_queries, &mut inputs.holdout_queries);
    let holdout = pair(corpus, &inputs.replay, manifest.floors, trial).await?;
    std::mem::swap(&mut corpus.golden_queries, &mut inputs.holdout_queries);
    Ok(serde_json::json!({
        "passed": golden.passed && holdout.passed,
        "inputs": {
            "model": manifest.embedding.model_id,
            "fixture_sha256": manifest.embedding.fixture_sha256,
            "corpus_sha256": manifest.corpus.sha256,
            "holdout_sha256": manifest.holdout.sha256,
            "memories": manifest.corpus.memories,
            "clock": eval_now().to_rfc3339(),
            "k": 5,
        },
        "floors": manifest.floors,
        "max_quality_loss": MAX_LOSS,
        "max_latency_increase_percent": MAX_LATENCY_INCREASE_PERCENT,
        "golden": golden,
        "holdout": holdout,
    }))
}

async fn pair(
    corpus: &Corpus,
    replay: &ReplayProvider,
    floors: QualityFloors,
    trial: TrialStrategy,
) -> Result<Comparison> {
    let baseline = measure(corpus, replay, TrialStrategy::Base(Strategy::Linear)).await?;
    let candidate = measure(corpus, replay, trial).await?;
    Ok(compare(baseline, candidate, floors))
}

// A strict replay miss contains a text preview. Strip it before the engine can
// log the error on degraded recall, not just at the public Result boundary.
struct AggregateReplay<'a> {
    replay: &'a ReplayProvider,
    calls: AtomicUsize,
    errors: AtomicUsize,
}

#[async_trait::async_trait]
impl EmbeddingProvider for AggregateReplay<'_> {
    fn model_id(&self) -> &str {
        self.replay.model_id()
    }

    fn dim(&self) -> usize {
        self.replay.dim()
    }

    async fn embed(&self, texts: &[String], kind: EmbedKind) -> rb_types::Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.replay.embed(texts, kind).await.map_err(|_| {
            self.errors.fetch_add(1, Ordering::Relaxed);
            rb_types::Error::Embedding("frozen semantic replay failed".into())
        })
    }
}

#[derive(Serialize)]
struct Arm {
    requested_strategy: TrialStrategy,
    executed_strategy: TrialStrategy,
    queries: usize,
    #[serde(flatten)]
    report: EvalReport,
    p95_latency_us: u64,
    query_fallbacks: usize,
    embedding_errors: usize,
    embedding_calls_including_ingest: usize,
    backend_calls_including_ingest: usize,
    #[serde(skip)]
    unverified_queries: usize,
    // Cumulative (backend, embedding) calls in frozen query order.
    #[serde(skip)]
    samples: Vec<(usize, usize)>,
}

async fn measure(
    corpus: &Corpus,
    replay: &ReplayProvider,
    requested: TrialStrategy,
) -> Result<Arm> {
    let prior_fallbacks = replay.query_fallbacks();
    let engine = build_engine_with(AggregateReplay {
        replay,
        calls: AtomicUsize::new(0),
        errors: AtomicUsize::new(0),
    })?
    .with_fusion_mode(FusionMode::Linear);
    ensure!(
        matches!(
            requested,
            TrialStrategy::Base(Strategy::Linear) | JOINT | GRAPH | TrialStrategy::Combined
        ),
        "unsupported semantic arm"
    );
    let engine = requested.configure(engine);
    let mut samples = Vec::with_capacity(corpus.golden_queries.len() + 1);
    let measured = run_dispatched(&engine, corpus, || {
        samples.push((
            engine.backend().operation_counts().0,
            engine.embedder().calls.load(Ordering::Relaxed),
        ));
    })
    .await
    .map_err(|_| anyhow!("incomplete frozen semantic replay for {requested:?}"))?;
    let queries = measured.run.per_query.len();
    ensure!(
        queries > 0
            && queries == corpus.golden_queries.len()
            && queries == measured.latencies_us.len()
            && samples.len() == queries + 1,
        "incomplete frozen query count"
    );
    let executed_strategy = verify_dispatch(requested, measured.dispatch)?;
    Ok(Arm {
        requested_strategy: requested,
        executed_strategy,
        queries,
        report: measured.run.report,
        p95_latency_us: latency_percentile(&measured.latencies_us, 95.0),
        query_fallbacks: replay.query_fallbacks() - prior_fallbacks,
        embedding_errors: engine.embedder().errors.load(Ordering::Relaxed),
        embedding_calls_including_ingest: engine.embedder().calls.load(Ordering::Relaxed),
        backend_calls_including_ingest: engine.backend().operation_counts().0,
        unverified_queries: measured.unverified_queries,
        samples,
    })
}

fn verify_dispatch(requested: TrialStrategy, dispatch: Option<Dispatch>) -> Result<TrialStrategy> {
    let executed = dispatch.and_then(|(fusion, qualification, graph)| {
        TrialStrategy::from_graph_dispatch(fusion, qualification, graph, false)
    });
    requested.verify(executed)?;
    executed.ok_or_else(|| anyhow!("missing semantic execution receipt"))
}

#[derive(Serialize)]
struct Comparison {
    passed: bool,
    baseline: Arm,
    candidate: Arm,
    baseline_floor_error: Option<String>,
    candidate_floor_error: Option<String>,
    recall_at_5_delta: f64,
    mrr_delta: f64,
    ndcg_at_5_delta: f64,
    p50_limit_us: u64,
    p95_limit_us: u64,
    p99_limit_us: u64,
    quality_passed: bool,
    latency_passed: bool,
    replay_passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshots_passed: Option<bool>,
    calls_passed: bool,
}

fn compare(baseline: Arm, candidate: Arm, floors: QualityFloors) -> Comparison {
    let a = &baseline.report;
    let b = &candidate.report;
    let baseline_floor_error = check_semantic_floors("baseline", a, floors).err();
    let candidate_floor_error = check_semantic_floors("candidate", b, floors).err();
    let recall_at_5_delta = b.mean_recall_at_k - a.mean_recall_at_k;
    let mrr_delta = b.mrr - a.mrr;
    let ndcg_at_5_delta = b.ndcg - a.ndcg;
    let quality_passed = baseline_floor_error.is_none()
        && candidate_floor_error.is_none()
        && [recall_at_5_delta, mrr_delta, ndcg_at_5_delta]
            .iter()
            .all(|&delta| delta + f64::EPSILON >= -MAX_LOSS);
    let limit = |us: u64| us + us * MAX_LATENCY_INCREASE_PERCENT / 100;
    let p50_limit_us = limit(a.p50_latency_us);
    let p95_limit_us = limit(baseline.p95_latency_us);
    let p99_limit_us = limit(a.p99_latency_us);
    let latency_passed = b.p50_latency_us <= p50_limit_us
        && candidate.p95_latency_us <= p95_limit_us
        && b.p99_latency_us <= p99_limit_us;
    let replay_passed = [&baseline, &candidate].iter().all(|arm| {
        arm.query_fallbacks == 0 && arm.embedding_errors == 0 && arm.report.degraded_queries == 0
    });
    let graph = matches!(candidate.executed_strategy, GRAPH | TrialStrategy::Combined);
    let snapshots_passed =
        graph.then_some(baseline.unverified_queries == 0 && candidate.unverified_queries == 0);
    // A cheaper query must not subsidize a second expansion or another embed.
    let calls_passed = candidate.embedding_calls_including_ingest
        <= baseline.embedding_calls_including_ingest
        && candidate.backend_calls_including_ingest
            <= baseline.backend_calls_including_ingest + usize::from(graph) * baseline.queries
        && (!graph
            || baseline
                .samples
                .windows(2)
                .zip(candidate.samples.windows(2))
                .all(|(a, b)| {
                    b[1].0 - b[0].0 <= a[1].0 - a[0].0 + 1 && b[1].1 - b[0].1 <= a[1].1 - a[0].1
                }));
    Comparison {
        passed: quality_passed
            && latency_passed
            && replay_passed
            && snapshots_passed != Some(false)
            && calls_passed,
        baseline,
        candidate,
        baseline_floor_error,
        candidate_floor_error,
        recall_at_5_delta,
        mrr_delta,
        ndcg_at_5_delta,
        p50_limit_us,
        p95_limit_us,
        p99_limit_us,
        quality_passed,
        latency_passed,
        replay_passed,
        snapshots_passed,
        calls_passed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::ChannelContribution;

    fn sample(strategy: TrialStrategy) -> Arm {
        Arm {
            requested_strategy: strategy,
            executed_strategy: strategy,
            queries: 2,
            samples: vec![(100, 23), (110, 24), (120, 25)],
            unverified_queries: 0,
            report: EvalReport {
                mean_recall_at_k: 0.96,
                mrr: 0.96,
                ndcg: 0.96,
                dedup_precision: 1.0,
                channels: ChannelContribution {
                    fts_query_rate: 1.0,
                    vector_query_rate: 1.0,
                    ..Default::default()
                },
                abstain_rate: 0.0,
                abstain_events: 0,
                degraded_queries: 0,
                p50_latency_us: 100,
                p99_latency_us: 300,
            },
            p95_latency_us: 200,
            query_fallbacks: 0,
            embedding_errors: 0,
            embedding_calls_including_ingest: 25,
            backend_calls_including_ingest: 120,
        }
    }

    fn floors() -> QualityFloors {
        QualityFloors {
            mean_recall_at_k: 0.8,
            mrr: 0.7,
            ndcg: 0.75,
            dedup_precision: 0.9,
            fts_query_rate: 0.8,
            vector_query_rate: 0.95,
            graph_query_rate: 0.0,
        }
    }

    #[test]
    fn graph_budget_is_per_query_and_requires_verified_snapshots_on_both_sides() {
        for arm in [GRAPH, TrialStrategy::Combined] {
            let check = |change: fn(&mut Arm, &mut Arm)| {
                let mut stock = sample(TrialStrategy::Base(Strategy::Linear));
                let mut trial = sample(arm);
                trial.samples = vec![(100, 23), (111, 24), (122, 25)];
                trial.backend_calls_including_ingest = 122;
                change(&mut stock, &mut trial);
                compare(stock, trial, floors())
            };
            assert!(check(|_, _| {}).passed);
            // Identical totals must not mask a breach on a single query.
            assert!(!check(|_, c| c.samples[1].0 += 1).passed);
            assert!(!check(|_, c| c.samples[1].1 += 1).passed);
            assert!(!check(|b, _| b.unverified_queries = 1).passed);
            assert!(!check(|_, c| c.unverified_queries = 1).passed);
            assert!(!check(|_, c| c.report.degraded_queries = 1).passed);
            assert!(!check(|_, c| c.report.mrr = 0.94).passed);
            assert!(!check(|_, c| c.p95_latency_us = 221).passed);
        }
    }

    #[test]
    fn qualification_keeps_equality_but_rejects_each_regression_independently() {
        let floors = floors();
        let check = |change: fn(&mut Arm)| {
            let mut candidate = sample(JOINT);
            candidate.report.mean_recall_at_k = 0.95;
            candidate.report.mrr = 0.95;
            candidate.report.ndcg = 0.95;
            candidate.report.p50_latency_us = 110;
            candidate.p95_latency_us = 220;
            candidate.report.p99_latency_us = 330;
            change(&mut candidate);
            compare(
                sample(TrialStrategy::Base(Strategy::Linear)),
                candidate,
                floors,
            )
        };
        assert!(check(|_| {}).passed);
        assert!(!check(|c| c.report.mean_recall_at_k = 0.949).passed);
        assert!(!check(|c| c.report.mrr = 0.949).passed);
        assert!(!check(|c| c.report.ndcg = 0.949).passed);
        assert!(!check(|c| c.report.channels.vector_query_rate = 0.94).passed);
        assert!(!check(|c| c.report.p50_latency_us += 1).passed);
        assert!(!check(|c| c.p95_latency_us += 1).passed);
        assert!(!check(|c| c.report.p99_latency_us += 1).passed);
        assert!(!check(|c| c.report.degraded_queries = 1).passed);
        assert!(!check(|c| c.query_fallbacks = 1).passed);
        assert!(!check(|c| c.embedding_errors = 1).passed);
        assert!(!check(|c| c.embedding_calls_including_ingest += 1).passed);
        assert!(!check(|c| c.backend_calls_including_ingest += 1).passed);
        let mut baseline = sample(TrialStrategy::Base(Strategy::Linear));
        baseline.report.dedup_precision = 0.8;
        assert!(!compare(baseline, sample(JOINT), floors).passed);
    }

    #[test]
    fn qualification_rejects_missing_substituted_and_mixed_dispatch() {
        let stock = TrialStrategy::Base(Strategy::Linear);
        let joint = Some(Qualification::Joint);
        let admit = Some(GraphTrial::Admit);
        for (qualification, graph, expected) in [
            (None, None, stock),
            (joint, None, JOINT),
            (None, admit, GRAPH),
            (joint, admit, TrialStrategy::Combined),
        ] {
            let dispatch = Some((FusionMode::Linear, qualification, graph));
            for requested in [stock, JOINT, GRAPH, TrialStrategy::Combined] {
                assert_eq!(
                    verify_dispatch(requested, dispatch).is_ok(),
                    requested == expected
                );
                assert!(verify_dispatch(requested, None).is_err());
                let rrf = Some((FusionMode::Rrf, qualification, graph));
                assert!(verify_dispatch(requested, rrf).is_err());
            }
        }
        for dispatch in [
            (FusionMode::Linear, Some(Qualification::Property), None),
            (FusionMode::Linear, None, Some(GraphTrial::Discover)),
            (FusionMode::Linear, joint, Some(GraphTrial::Discover)),
        ] {
            for requested in [JOINT, GRAPH, TrialStrategy::Combined] {
                assert!(verify_dispatch(requested, Some(dispatch)).is_err());
            }
        }
    }

    #[tokio::test]
    async fn graph_arms_verify_skipped_queries_without_reporting_query_details() {
        let mut corpus = crate::load_committed_corpus().unwrap();
        let replay = ReplayProvider::committed_strict().unwrap();
        corpus.golden_queries.truncate(2);
        corpus.memories.clear();
        corpus.dedup_clusters.clear();
        for requested in [GRAPH, TrialStrategy::Combined] {
            let arm = measure(&corpus, &replay, requested).await.unwrap();
            assert_eq!(arm.executed_strategy, requested);
            assert_eq!(arm.unverified_queries, 0);
            assert_eq!(arm.report.degraded_queries, 0);
            let report = serde_json::to_string(&arm).unwrap();
            assert!(!report.contains(&corpus.golden_queries[0].query));
            assert!(!report.contains("samples"));
        }
    }

    #[tokio::test]
    async fn qualification_redacts_replay_failures_and_rejects_incomplete_runs() {
        let mut corpus = crate::load_committed_corpus().unwrap();
        let replay = ReplayProvider::committed_strict().unwrap();
        corpus.golden_queries.truncate(1);
        corpus.memories.truncate(1);
        corpus.dedup_clusters.clear();
        corpus.golden_queries[0].query = "private probe".into();
        let arm = measure(&corpus, &replay, TrialStrategy::Base(Strategy::Linear))
            .await
            .unwrap();
        assert_eq!(arm.report.degraded_queries, 1);
        assert_eq!(arm.embedding_errors, 1);
        assert_eq!(arm.query_fallbacks, 0);
        assert!(!serde_json::to_string(&arm)
            .unwrap()
            .contains("private probe"));
        corpus.memories[0].content = "private document".into();
        let error = measure(&corpus, &replay, TrialStrategy::Base(Strategy::Linear))
            .await
            .err()
            .unwrap();
        assert!(!format!("{error:#}").contains("private document"));
        corpus.memories.clear();
        corpus.golden_queries.clear();
        assert!(
            measure(&corpus, &replay, TrialStrategy::Base(Strategy::Linear))
                .await
                .is_err()
        );
    }
}
