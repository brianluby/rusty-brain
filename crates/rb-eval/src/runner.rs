//! The harness runner: ingest fixtures, run golden queries, compute metrics,
//! and compare against committed baselines.
//!
//! Flow (spec §6): load fixtures -> `engine.remember` each (deterministic
//! vectors) -> for each golden query, `engine.recall` -> compute metrics vs
//! expected -> assert each metric >= its committed baseline.

use crate::backend::{eval_namespace, SqliteBackend, EVAL_DIM};
use crate::corpus::Corpus;
use crate::metrics;
use rb_embed::{DeterministicProvider, EmbedKind, EmbeddingProvider};
use rb_engine::{embedding_input, GraphTrial, MemoryEngine, Qualification, RememberInput};
use rb_search::FusionMode;
use rb_types::MemoryId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Instant;

/// `recall` over-fetch + metric horizon. Golden queries may override per-query.
const DEFAULT_K: usize = 5;
/// How many candidates to ask recall for (>= max metric k so top-k is filled).
const RECALL_LIMIT: usize = 10;

/// Aggregate metrics over the whole fixture run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EvalReport {
    /// Mean recall@k across golden queries (each query's own k, or `DEFAULT_K`).
    pub mean_recall_at_k: f64,
    /// Mean reciprocal rank across golden queries.
    pub mrr: f64,
    /// Mean dedup precision across golden queries (top-`DEFAULT_K`).
    pub dedup_precision: f64,
    /// Mean NDCG@k across golden queries (graded relevance; W1.0b). Ungraded
    /// queries fall back to binary relevance. `#[serde(default)]` so reports
    /// serialized before this field existed still parse.
    #[serde(default)]
    pub ndcg: f64,
    /// Per-channel hit-contribution aggregates across golden queries (W1.0).
    #[serde(default)]
    pub channels: ChannelContribution,
    /// Fraction of golden queries where recall ABSTAINED instead of serving
    /// (Vikunja #62): the abstention gate withholding a below-bar best match.
    /// `#[serde(default)]` so reports serialized before the field parse.
    #[serde(default)]
    pub abstain_rate: f64,
    /// Absolute count of abstention events across the run (Vikunja #62) —
    /// small corpora make the rate's denominator noisy; the count is exact.
    #[serde(default)]
    pub abstain_events: usize,
    /// Degraded recalls, including lexical hits served without a query vector.
    #[serde(default)]
    pub degraded_queries: usize,
    /// p50 recall latency in microseconds.
    pub p50_latency_us: u64,
    /// p99 recall latency in microseconds.
    pub p99_latency_us: u64,
}

/// Per-channel hit-contribution aggregates over a whole run (W1.0).
///
/// `*_query_rate` is the fraction of golden queries where that channel
/// contributed at least one RETURNED result (the Phase 1 gate's "FTS channel
/// contributes hits on >= 80% of natural-language goldens" reads
/// `fts_query_rate`). `*_hit_share` is the channel's share of all returned
/// results; a result surfaced by several channels counts toward each, so the
/// shares need not sum to 1.0.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct ChannelContribution {
    pub fts_query_rate: f64,
    pub vector_query_rate: f64,
    pub graph_query_rate: f64,
    pub fts_hit_share: f64,
    pub vector_hit_share: f64,
    pub graph_hit_share: f64,
}

/// Per-query channel attribution: how many of the query's RETURNED results
/// each channel contributed (multi-attributed results count for each channel).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct QueryChannelHits {
    pub returned: usize,
    pub fts: usize,
    pub vector: usize,
    pub graph: usize,
}

/// Committed baselines. The harness fails if a *quality* metric drops below its
/// baseline. Latency baselines are advisory (machine-dependent) and are not
/// asserted by default; they are recorded for observability.
#[derive(Debug, Clone, Deserialize)]
pub struct Baselines {
    pub mean_recall_at_k: f64,
    pub mrr: f64,
    pub dedup_precision: f64,
    /// NDCG@k over the authored per-query grades (W1.0a/W1.0b). Gated like the
    /// other quality metrics: the grades exist precisely to catch
    /// grade-ordering regressions that keep the binary metrics intact (e.g. a
    /// grade-3 primary answer swapping ranks with a grade-1 marginal one
    /// inside the top-5).
    pub ndcg: f64,
}

impl Baselines {
    /// Parse committed baselines bundled at compile time.
    pub fn committed() -> Result<Self, String> {
        const RAW: &str = include_str!("../baselines.json");
        serde_json::from_str(RAW).map_err(|e| format!("baselines.json parse error: {e}"))
    }
}

/// Build a fresh in-memory engine over the deterministic provider, using the
/// given fusion mode (`Linear` is the committed-baseline default; `Rrf` is the
/// opt-in comparison path — spec §7).
fn build_engine(
    mode: FusionMode,
) -> rb_types::Result<MemoryEngine<SqliteBackend, DeterministicProvider>> {
    let backend = SqliteBackend::in_memory(EVAL_DIM)?;
    let embedder = DeterministicProvider::new(EVAL_DIM);
    Ok(MemoryEngine::new(backend, embedder, eval_namespace())
        .with_fusion_mode(mode)
        .with_fixed_now(eval_now()))
}

/// The pinned eval clock (2026-01-01T00:00:00Z): every corpus row is stamped
/// created/updated at this instant and ranking computes recency against it,
/// so `(now - created_at)` is exactly zero for every memory and metrics
/// reproduce bit-for-bit across runs. Without the pin, insert/query
/// wall-clock timing leaks into the recency prior and near-tied ranks flip
/// between runs (the `rrf_mode_is_deterministic_across_runs` flake).
pub fn eval_now() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(1_767_225_600, 0).expect("valid pinned eval timestamp")
}

/// Build a fresh in-memory engine over an arbitrary provider (real-model mode).
///
/// The store dimension is taken from the provider so the dim contract holds.
pub fn build_engine_with<P: EmbeddingProvider>(
    embedder: P,
) -> rb_types::Result<MemoryEngine<SqliteBackend, P>> {
    build_engine_with_at(embedder, eval_now())
}

/// Build a real-provider engine at an explicit evaluation instant.
///
/// W4.1 uses this to replay the same frozen inputs at five preregistered
/// chronological instants without reading wall-clock time.
pub fn build_engine_with_at<P: EmbeddingProvider>(
    embedder: P,
    now: chrono::DateTime<chrono::Utc>,
) -> rb_types::Result<MemoryEngine<SqliteBackend, P>> {
    let backend = SqliteBackend::in_memory(embedder.dim())?;
    Ok(MemoryEngine::new(backend, embedder, eval_namespace()).with_fixed_now(now))
}

/// Ingest the corpus through the engine, returning a fixture-key -> MemoryId map.
///
/// Each fixture is remembered with its authored enrichment fields supplied, so
/// the engine stores them verbatim (the `remember` path keeps caller-supplied
/// keywords/tags/context, falling back to heuristics only for empties).
///
/// A fixture's `confidence` (default `1.0`) is stamped on the stored row after
/// remember (the `remember` path always writes full trust), so the confidence
/// dampener (Feature C) is exercised by fixtures like the "poison" scenario.
async fn ingest<P: EmbeddingProvider>(
    engine: &MemoryEngine<SqliteBackend, P>,
    corpus: &Corpus,
) -> rb_types::Result<HashMap<String, MemoryId>> {
    let mut key_to_id: HashMap<String, MemoryId> = HashMap::new();
    for m in &corpus.memories {
        let context = if m.context.trim().is_empty() {
            None
        } else {
            Some(m.context.clone())
        };
        let id = engine
            .remember(RememberInput {
                legacy_unknown: false,
                content: m.content.clone(),
                context,
                memory_type: m.memory_type,
                importance: m.importance,
                keywords: m.keywords.clone(),
                tags: m.tags.clone(),
                related_files: Vec::new(),
                human_curated: false,
                confidence: None,
                provenance: Default::default(),
                anchors: Vec::new(),
                trust_class: None,
                choice_key: None,
            })
            .await?;
        // Apply the authored confidence (no-op at the 1.0 default).
        if (m.confidence - 1.0).abs() > f32::EPSILON {
            engine.backend().set_confidence(&id, m.confidence)?;
        }
        key_to_id.insert(m.key.clone(), id);
    }
    Ok(key_to_id)
}

/// Ingest the corpus into `engine` (use a fresh one) and return each fixture
/// key's stored composite document vector: `embedding_input` of the note the
/// engine actually stored, embedded as a document by the engine's provider.
/// With a strict replay provider every vector is the recorded one; a miss is
/// an error rather than a fallback. Shadow arms (#86 MMR) use this to compare
/// candidates without touching the measured recall run.
pub async fn document_vectors<P: EmbeddingProvider>(
    engine: &MemoryEngine<SqliteBackend, P>,
    corpus: &Corpus,
) -> rb_types::Result<HashMap<String, Vec<f32>>> {
    let key_to_id = ingest(engine, corpus).await?;
    let mut vectors = HashMap::with_capacity(key_to_id.len());
    for (key, id) in key_to_id {
        let note = engine
            .get(id)
            .await?
            .ok_or_else(|| rb_types::Error::Storage(format!("stored fixture {key} missing")))?;
        let vector = engine
            .embedder()
            .embed(&[embedding_input(&note)], EmbedKind::Document)
            .await?
            .pop()
            .ok_or_else(|| rb_types::Error::Storage(format!("no vector for fixture {key}")))?;
        vectors.insert(key, vector);
    }
    Ok(vectors)
}

/// Run the full fixture suite and produce an aggregate report.
pub async fn run_eval() -> rb_types::Result<EvalReport> {
    let corpus = Corpus::from_json(include_str!("../fixtures/corpus.json"))
        .map_err(|e| rb_types::Error::Storage(format!("corpus load failed: {e}")))?;
    run_corpus(&corpus).await
}

/// Run an explicit corpus (used by `run_eval` and by integration tests that
/// inject hand-built corpora, e.g. the confidence "poison" scenario). Uses the
/// committed-default `Linear` fusion.
pub async fn run_corpus(corpus: &Corpus) -> rb_types::Result<EvalReport> {
    Ok(run_corpus_detailed(corpus).await?.report)
}

/// Run the committed fixtures under an explicit fusion mode. Lets a maintainer
/// measure `Rrf` without touching the default-`Linear` regression gate.
pub async fn run_eval_mode(mode: FusionMode) -> rb_types::Result<EvalReport> {
    let corpus = Corpus::from_json(include_str!("../fixtures/corpus.json"))
        .map_err(|e| rb_types::Error::Storage(format!("corpus load failed: {e}")))?;
    Ok(run_corpus_detailed_mode(&corpus, mode).await?.report)
}

/// Per-metric delta (`Rrf` minus `Linear`) over the same fixtures, plus the two
/// underlying reports. A positive delta means `Rrf` improved that metric. This
/// is observability only — it never flips the default; the eval-gated flip is a
/// later, intentional commit (spec §7).
#[derive(Debug, Clone)]
pub struct ModeComparison {
    pub linear: EvalReport,
    pub rrf: EvalReport,
    pub recall_at_k_delta: f64,
    pub mrr_delta: f64,
    pub dedup_precision_delta: f64,
}

/// Run a corpus under both `Linear` and `Rrf` and report the metric deltas.
pub async fn compare_modes(corpus: &Corpus) -> rb_types::Result<ModeComparison> {
    let linear = run_corpus_detailed_mode(corpus, FusionMode::Linear)
        .await?
        .report;
    let rrf = run_corpus_detailed_mode(corpus, FusionMode::Rrf)
        .await?
        .report;
    Ok(ModeComparison {
        recall_at_k_delta: rrf.mean_recall_at_k - linear.mean_recall_at_k,
        mrr_delta: rrf.mrr - linear.mrr,
        dedup_precision_delta: rrf.dedup_precision - linear.dedup_precision,
        linear,
        rrf,
    })
}

/// Run the committed fixtures under both modes and report the deltas.
pub async fn compare_modes_committed() -> rb_types::Result<ModeComparison> {
    let corpus = Corpus::from_json(include_str!("../fixtures/corpus.json"))
        .map_err(|e| rb_types::Error::Storage(format!("corpus load failed: {e}")))?;
    compare_modes(&corpus).await
}

/// Per-query detail produced by [`run_corpus_detailed`]. Lets a maintainer see
/// exactly which fixture *keys* recall surfaced, in order — the readable diff a
/// regression needs ("which result reordered?"). `Serialize` so the baseline
/// artifact can freeze per-query attribution.
#[derive(Debug, Clone, Serialize)]
pub struct QueryDetail {
    pub query: String,
    /// Fixture keys in recall order (ids resolved back to authored keys). Ids
    /// recall surfaces that are not in the corpus map are omitted.
    pub ranked_keys: Vec<String>,
    /// Expected fixture keys for this query.
    pub expected_keys: Vec<String>,
    pub recall_at_k: f64,
    pub reciprocal_rank: f64,
    pub dedup_precision: f64,
    /// NDCG@k over the query's authored grades (binary fallback when ungraded).
    pub ndcg: f64,
    /// Which channels contributed the returned results (W1.0 attribution).
    pub channels: QueryChannelHits,
    /// Why recall abstained on this query, when it did (Vikunja #62): `None`
    /// on a served query. Scorecards read this to separate "declined to
    /// answer" from "answered and missed".
    #[serde(default)]
    pub abstained: Option<rb_types::AbstainReason>,
    /// This query's recall wall time. Kept out of serialized artifacts so the
    /// frozen per-query shape is unchanged; shadow arms (#86) pair it with
    /// their own per-query step time before taking percentiles.
    #[serde(skip)]
    pub recall_latency_us: u64,
}

/// Full run output: the aggregate report plus per-query detail.
#[derive(Debug, Clone)]
pub struct DetailedRun {
    pub report: EvalReport,
    pub per_query: Vec<QueryDetail>,
}

/// Run a corpus through the default deterministic engine (`Linear` fusion) and
/// return both the aggregate report and per-query detail. This is the committed
/// regression gate's path; the default does not change.
pub async fn run_corpus_detailed(corpus: &Corpus) -> rb_types::Result<DetailedRun> {
    run_corpus_detailed_mode(corpus, FusionMode::Linear).await
}

/// Run a corpus through the deterministic engine under an explicit fusion mode.
/// Used by the mode-comparison harness to evaluate `Linear` vs `Rrf` over the
/// same fixtures without flipping the default.
pub async fn run_corpus_detailed_mode(
    corpus: &Corpus,
    mode: FusionMode,
) -> rb_types::Result<DetailedRun> {
    let engine = build_engine(mode)?;
    run_corpus_with(&engine, corpus).await
}

/// Run a corpus through an explicit engine (any provider). The deterministic
/// path delegates here; the real-model `#[ignore]` mode calls it with a Voyage
/// or local engine built via [`build_engine_with`].
pub async fn run_corpus_with<P: EmbeddingProvider>(
    engine: &MemoryEngine<SqliteBackend, P>,
    corpus: &Corpus,
) -> rb_types::Result<DetailedRun> {
    Ok(run_corpus_with_receipt(engine, corpus).await?.0)
}

/// Certify ordinary fusion only for a nonempty, complete, healthy replay.
/// Qualification and graph trials must never be mistaken for stock Linear.
pub async fn run_corpus_with_receipt<P: EmbeddingProvider>(
    engine: &MemoryEngine<SqliteBackend, P>,
    corpus: &Corpus,
) -> rb_types::Result<(DetailedRun, Option<FusionMode>)> {
    let measured = run_dispatched(engine, corpus, || {}).await?;
    let receipt = match measured.dispatch {
        Some((mode, None, None)) if measured.run.report.degraded_queries == 0 => Some(mode),
        _ => None,
    };
    Ok((measured.run, receipt))
}

pub(crate) type Dispatch = (FusionMode, Option<Qualification>, Option<GraphTrial>);

pub(crate) struct MeasuredRun {
    pub run: DetailedRun,
    pub dispatch: Option<Dispatch>,
    pub unverified_queries: usize,
    pub latencies_us: Vec<u64>,
}

/// A degraded but completed query still has a dispatch. Keep its health separate
/// so the comparison can report negative evidence, not an incomplete replay.
/// Sample counters after ingest and each recall, outside the latency interval.
pub(crate) async fn run_dispatched<P: EmbeddingProvider>(
    engine: &MemoryEngine<SqliteBackend, P>,
    corpus: &Corpus,
    mut sample: impl FnMut(),
) -> rb_types::Result<MeasuredRun> {
    let key_to_id = ingest(engine, corpus).await?;
    sample();
    // Reverse map so recall ids can be reported as authored keys.
    let id_to_key: HashMap<String, String> = key_to_id
        .iter()
        .map(|(k, id)| (id.to_string(), k.clone()))
        .collect();

    // Resolve dedup clusters to id strings once.
    let id_clusters: Vec<Vec<String>> = corpus
        .dedup_clusters
        .iter()
        .map(|c| {
            c.members
                .iter()
                .filter_map(|k| key_to_id.get(k))
                .map(|id| id.to_string())
                .collect()
        })
        .collect();

    let mut per_query: Vec<QueryDetail> = Vec::new();
    let mut rr_inputs: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    let mut latencies_us: Vec<u64> = Vec::new();
    let mut degraded_queries = 0;
    let mut unverified_queries = 0;
    let mut dispatch = None;
    let mut consistent = true;

    for q in &corpus.golden_queries {
        let started = Instant::now();
        let outcome = engine
            .recall_with_status(&q.query, RECALL_LIMIT, &rb_types::RecallFilter::default())
            .await?;
        let recall_latency_us = started.elapsed().as_micros() as u64;
        sample();
        latencies_us.push(recall_latency_us);
        degraded_queries += usize::from(outcome.degraded);
        unverified_queries += usize::from(outcome.snapshot.is_none());
        let actual = (
            outcome.executed_fusion,
            outcome.executed_qualification,
            outcome.executed_graph,
        );
        consistent &= *dispatch.get_or_insert(actual) == actual;
        let results = outcome.results;
        let abstained = outcome.abstained;

        let ranked: Vec<String> = results.iter().map(|r| r.memory.id.to_string()).collect();
        let expected: Vec<String> = q
            .expected
            .iter()
            .filter_map(|k| key_to_id.get(k))
            .map(|id| id.to_string())
            .collect();

        let k = q.k.unwrap_or(DEFAULT_K);
        let recall = metrics::recall_at_k(&ranked, &expected, k);
        let rr = metrics::reciprocal_rank(&ranked, &expected);
        let dedup = metrics::dedup_precision(&ranked, &id_clusters, DEFAULT_K);
        let ndcg = metrics::ndcg_at_k(&ranked, &expected, &q.grades, k);
        // Per-channel attribution (W1.0): how many returned results each
        // channel contributed, read off the engine's `SearchResult.channels`.
        let channels = QueryChannelHits {
            returned: results.len(),
            fts: results.iter().filter(|r| r.channels.fts).count(),
            vector: results.iter().filter(|r| r.channels.vector).count(),
            graph: results.iter().filter(|r| r.channels.graph).count(),
        };
        rr_inputs.push((ranked.clone(), expected));

        per_query.push(QueryDetail {
            query: q.query.clone(),
            ranked_keys: ranked
                .iter()
                .filter_map(|id| id_to_key.get(id).cloned())
                .collect(),
            expected_keys: q.expected.clone(),
            recall_at_k: recall,
            reciprocal_rank: rr,
            dedup_precision: dedup,
            ndcg,
            channels,
            abstained,
            recall_latency_us,
        });
    }

    let mean_recall_at_k = mean(&per_query.iter().map(|d| d.recall_at_k).collect::<Vec<_>>());
    let mrr = metrics::mrr(&rr_inputs);
    let dedup_precision = mean(
        &per_query
            .iter()
            .map(|d| d.dedup_precision)
            .collect::<Vec<_>>(),
    );
    let ndcg = mean(&per_query.iter().map(|d| d.ndcg).collect::<Vec<_>>());
    let channels = aggregate_channels(&per_query);
    // Abstention events (Vikunja #62): rate + exact count, so a no-answer
    // holdout can assert "abstention rises" while golden runs assert "no
    // golden abstains" from the same report.
    let abstain_events = per_query.iter().filter(|d| d.abstained.is_some()).count();
    let abstain_rate = if per_query.is_empty() {
        0.0
    } else {
        abstain_events as f64 / per_query.len() as f64
    };

    let report = EvalReport {
        mean_recall_at_k,
        mrr,
        dedup_precision,
        ndcg,
        channels,
        abstain_rate,
        abstain_events,
        degraded_queries,
        p50_latency_us: metrics::p50(&latencies_us),
        p99_latency_us: metrics::p99(&latencies_us),
    };
    Ok(MeasuredRun {
        run: DetailedRun { report, per_query },
        dispatch: dispatch.filter(|_| consistent),
        unverified_queries,
        latencies_us,
    })
}

fn mean(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    xs.iter().sum::<f64>() / xs.len() as f64
}

/// Fold per-query channel attribution into run-level rates and shares (W1.0).
fn aggregate_channels(per_query: &[QueryDetail]) -> ChannelContribution {
    if per_query.is_empty() {
        return ChannelContribution::default();
    }
    let queries = per_query.len() as f64;
    let rate = |hit: fn(&QueryChannelHits) -> usize| {
        per_query.iter().filter(|d| hit(&d.channels) > 0).count() as f64 / queries
    };
    let total_returned: usize = per_query.iter().map(|d| d.channels.returned).sum();
    let share = |hit: fn(&QueryChannelHits) -> usize| {
        if total_returned == 0 {
            0.0
        } else {
            per_query.iter().map(|d| hit(&d.channels)).sum::<usize>() as f64 / total_returned as f64
        }
    };
    ChannelContribution {
        fts_query_rate: rate(|c| c.fts),
        vector_query_rate: rate(|c| c.vector),
        graph_query_rate: rate(|c| c.graph),
        fts_hit_share: share(|c| c.fts),
        vector_hit_share: share(|c| c.vector),
        graph_hit_share: share(|c| c.graph),
    }
}

/// Assert that a report meets the committed baselines, returning a readable
/// diff string on the first regression. Quality metrics only; latency is
/// advisory and not gated (machine-dependent).
pub fn check_against_baselines(report: &EvalReport, baselines: &Baselines) -> Result<(), String> {
    let tol = 1e-9;
    let mut failures: Vec<String> = Vec::new();
    let mut gate = |name: &str, actual: f64, baseline: f64| {
        if actual + tol < baseline {
            failures.push(format!(
                "{name}: actual {actual:.4} < baseline {baseline:.4}"
            ));
        }
    };
    gate(
        "mean_recall_at_k",
        report.mean_recall_at_k,
        baselines.mean_recall_at_k,
    );
    gate("mrr", report.mrr, baselines.mrr);
    gate(
        "dedup_precision",
        report.dedup_precision,
        baselines.dedup_precision,
    );
    gate("ndcg", report.ndcg, baselines.ndcg);

    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "rb-eval regression(s):\n  {}",
            failures.join("\n  ")
        ))
    }
}
