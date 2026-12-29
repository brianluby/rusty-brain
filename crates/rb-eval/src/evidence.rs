//! Paired, offline development runs. Only the three reviewed inputs can enable
//! observation. Ordinary replay callers cannot attach a collector to custom data.
use crate::assertion_precision::{
    assert_exact_ids, IdSetAssertion, ReturnedEvidence, FIXTURE as PRECISION,
};
use crate::backend::SqliteBackend;
use crate::coding_memory::{CandidateEvidence, SOURCE as CODING};
use crate::replay::text_sha256;
use crate::strategy::{Strategy, TrialStrategy};
use anyhow::{ensure, Result};
use rb_embed::{EmbedKind, EmbeddingProvider};
use rb_engine::{Disposition, MemoryEngine, RecallTrace};
use rb_types::{AbstainReason, MemoryHistory, MemoryId, SearchResult};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicUsize, Ordering};

mod fanout;
mod graph;
pub use graph::graph_report;
mod preparation;
mod qualification;
use preparation::Frame;
pub(crate) use qualification::compare_pool;
pub use qualification::qualification_report;
#[cfg(test)]
mod tests;

const VECTORS: &str = include_str!("../fixtures/embeddings/coding-memory-all-MiniLM-L6-v2.json");
const CODING_HASH: &str = "42320615cbd5f781d0a7ffb531526b88813c89332a143928890414d910c7de80";
const PRECISION_HASH: &str = "daf37ec3ca9aa76c350ed313655cc310add3ef54ef316e795ffd0e9343fe61e6";
const VECTOR_HASH: &str = "489511cb2abf0a3ee9d8107a805efb86209340b765be6e7ea40fedebc2f73e79";

fn check_inputs(coding: &str, precision: &str, vectors: &str) -> Result<()> {
    ensure!(
        text_sha256(coding) == CODING_HASH
            && text_sha256(precision) == PRECISION_HASH
            && text_sha256(vectors) == VECTOR_HASH,
        "unreviewed development inputs"
    );
    Ok(())
}

// Delegate once, never retain provider inputs or vectors for diagnostics.
pub(crate) struct Counted<P> {
    inner: P,
    calls: AtomicUsize,
    substitutions: fn(&P) -> usize,
}
impl<P> Counted<P> {
    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }

    pub(crate) fn substitution_count(&self) -> usize {
        (self.substitutions)(&self.inner)
    }

    pub(crate) fn new(inner: P, substitutions: fn(&P) -> usize) -> Self {
        Self {
            inner,
            calls: AtomicUsize::new(0),
            substitutions,
        }
    }
}
#[async_trait::async_trait]
impl<P: EmbeddingProvider> EmbeddingProvider for Counted<P> {
    fn model_id(&self) -> &str {
        self.inner.model_id()
    }
    fn dim(&self) -> usize {
        self.inner.dim()
    }
    async fn embed(&self, texts: &[String], kind: EmbedKind) -> rb_types::Result<Vec<Vec<f32>>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.inner.embed(texts, kind).await
    }
}

type Engine<P> = MemoryEngine<SqliteBackend, Counted<P>>;

#[derive(Default, Copy, Clone, PartialEq, Serialize)]
pub(crate) struct Operations {
    embeddings: usize,
    backend: usize,
    credits: usize,
    substitutions: usize,
}
impl Operations {
    fn since(self, before: Self) -> Self {
        Self {
            embeddings: self.embeddings - before.embeddings,
            backend: self.backend - before.backend,
            credits: self.credits - before.credits,
            substitutions: self.substitutions - before.substitutions,
        }
    }
}

pub(crate) struct Request<'a> {
    pub case: &'a str,
    pub ordinal: usize,
    pub allowed: &'a [MemoryId],
    pub query: &'a str,
    pub limit: usize,
    pub expected: &'a [MemoryId],
    pub forbidden: &'a [MemoryId],
    pub contested: &'a [MemoryId],
}

pub(crate) struct Returned {
    pub rows: Vec<ReturnedEvidence>,
    pub contested: Vec<MemoryId>,
    pub abstained: Option<AbstainReason>,
}

#[derive(PartialEq, Serialize)]
struct Hit {
    id: MemoryId,
    score: f32,
    channels: rb_types::ChannelHits,
    signals: Option<rb_types::ChannelScores>,
    trust: rb_types::TrustClass,
    contested: bool,
    stale: bool,
    stale_reason: Option<rb_types::StaleReason>,
    dependency_review: bool,
}
impl From<&SearchResult> for Hit {
    fn from(row: &SearchResult) -> Self {
        Self {
            id: row.memory.id.clone(),
            score: row.score,
            channels: row.channels,
            signals: row.channel_scores,
            trust: row.memory.trust_class,
            contested: row.memory.contested,
            stale: row.stale,
            stale_reason: row.stale_reason,
            dependency_review: row.dependency_review,
        }
    }
}

#[derive(PartialEq, Serialize)]
struct Observed {
    suite: &'static str,
    // Check the actual query against the approved ordinal without emitting either text or digest.
    #[serde(skip)]
    input_hash: String,
    case: String,
    ordinal: usize,
    surface: &'static str,
    provider: String,
    dimensions: usize,
    limit: usize,
    assertion: IdSetAssertion,
    forbidden_returned: Vec<MemoryId>,
    contested: IdSetAssertion,
    hits: Vec<Hit>,
    history: Option<Vec<HistoryState>>,
    abstained: Option<AbstainReason>,
    refusal_expected: Option<bool>,
    degraded: bool,
    snapshot_available: Option<bool>,
    operations: Operations,
    probe: Option<CandidateEvidence>,
    probe_operations: Operations,
    renderer: Option<Frame>,
    hook: Option<Frame>,
}
#[derive(PartialEq, Serialize)]
struct HistoryState {
    id: MemoryId,
    current: bool,
    archived: bool,
    contested: bool,
    target: bool,
}
#[derive(Serialize)]
struct Phase {
    #[serde(flatten)]
    observed: Observed,
    baseline_executed: Option<TrialStrategy>,
    executed: Option<TrialStrategy>,
    trace: Option<RecallTrace>,
    not_retrieved: Vec<MemoryId>,
}

#[derive(Default)]
pub(crate) struct Run {
    // None: legacy report only; no side data or prompt preparation.
    strategy: Option<TrialStrategy>,
    phases: Vec<Phase>,
}

impl Run {
    pub(crate) fn configure<P: EmbeddingProvider>(&self, engine: Engine<P>) -> Engine<P> {
        match self.strategy {
            Some(strategy) => strategy.configure(engine),
            None => engine,
        }
    }

    pub(crate) fn scope<'a>(&self, ids: impl Iterator<Item = &'a MemoryId>) -> Vec<MemoryId> {
        if self.strategy.is_some() {
            ids.cloned().collect()
        } else {
            Vec::new()
        }
    }

    pub(crate) fn start<P: EmbeddingProvider>(&self, engine: &Engine<P>) -> Operations {
        if self.strategy.is_none() {
            return Operations::default();
        }
        let (backend, credits) = engine.backend().operation_counts();
        let provider = engine.embedder();
        Operations {
            backend,
            credits,
            embeddings: provider.calls(),
            substitutions: provider.substitution_count(),
        }
    }

    pub(crate) async fn recall<P: EmbeddingProvider>(
        &mut self,
        engine: &Engine<P>,
        req: Request<'_>,
        probe: Option<&CandidateEvidence>,
        before: Operations,
    ) -> Result<Returned> {
        let start = self.start(engine);
        let filter = rb_types::RecallFilter::default();
        let (outcome, trace) = match self.strategy {
            Some(
                TrialStrategy::Base(Strategy::InstrumentedLinear)
                | TrialStrategy::Qualification(_)
                | TrialStrategy::Graph(_)
                | TrialStrategy::Combined,
            ) => {
                let (outcome, trace) = engine
                    .recall_traced(req.query, req.limit, &filter, req.allowed)
                    .await?;
                (outcome, Some(trace))
            }
            None | Some(TrialStrategy::Base(Strategy::Linear)) => (
                engine
                    .recall_with_status(req.query, req.limit, &filter)
                    .await?,
                None,
            ),
            _ => anyhow::bail!("unsupported strategy"),
        };
        ensure!(!outcome.degraded, "unexpected degraded development recall");
        let returned = Returned {
            rows: outcome
                .results
                .iter()
                .map(|r| ReturnedEvidence {
                    id: r.memory.id.clone(),
                    score: r.score,
                    channels: r.channels,
                })
                .collect(),
            contested: outcome
                .results
                .iter()
                .filter(|r| r.memory.contested)
                .map(|r| r.memory.id.clone())
                .collect(),
            abstained: outcome.abstained,
        };
        let Some(strategy) = self.strategy else {
            return Ok(returned);
        };
        let executed = TrialStrategy::from_graph_dispatch(
            outcome.executed_fusion,
            outcome.executed_qualification,
            outcome.executed_graph,
            trace.as_ref().is_some_and(|t| t.linear_executed),
        );
        strategy.verify(executed)?;
        let ids: Vec<_> = returned.rows.iter().map(|r| r.id.clone()).collect();
        ensure!(
            ids.iter().all(|id| req.allowed.contains(id)),
            "out-of-scope recall"
        );
        if let Some(probe) = probe {
            ensure!(
                probe
                    .keyword_ids
                    .iter()
                    .chain(&probe.vector_ids)
                    .all(|id| req.allowed.contains(id)),
                "out-of-scope probe"
            );
        }
        let hits: Vec<_> = outcome.results.iter().map(Hit::from).collect();
        let (preview, frame) =
            rb_tokens::context::prepare_replay(outcome.results, outcome.abstained);
        let suite = if probe.is_some() {
            "recorded"
        } else {
            "deterministic"
        };
        let renderer = Frame::measure(preview.as_deref(), &hits, None)?;
        let hook = Frame::measure(frame.as_deref(), &hits, outcome.abstained)?;
        let not_retrieved = match &trace {
            Some(t) => req
                .expected
                .iter()
                .filter(|id| {
                    !t.candidates.iter().any(|c| c.id == **id)
                        && !t
                            .expansion
                            .as_ref()
                            .is_some_and(|e| e.candidates.iter().any(|c| c.id == **id))
                })
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        self.phases.push(Phase {
            executed,
            trace,
            not_retrieved,
            baseline_executed: None,
            observed: Observed {
                suite,
                case: req.case.into(),
                input_hash: text_sha256(req.query),
                ordinal: req.ordinal,
                surface: "recall",
                provider: engine.embedder().model_id().into(),
                dimensions: engine.embedder().dim(),
                limit: req.limit,
                assertion: assert_exact_ids(req.expected, &ids),
                forbidden_returned: ids
                    .into_iter()
                    .filter(|id| req.forbidden.contains(id))
                    .collect(),
                contested: assert_exact_ids(req.contested, &returned.contested),
                hits,
                history: None,
                abstained: outcome.abstained,
                refusal_expected: Some(req.expected.is_empty()),
                degraded: outcome.degraded,
                snapshot_available: Some(outcome.snapshot.is_some()),
                operations: self.start(engine).since(start),
                probe: probe.cloned(),
                probe_operations: start.since(before),
                renderer: Some(renderer),
                hook: Some(hook),
            },
        });
        Ok(returned)
    }

    pub(crate) fn history<P: EmbeddingProvider>(
        &mut self,
        req: &Request<'_>,
        timeline: &MemoryHistory,
        engine: &Engine<P>,
        before: Operations,
        failures: &[String],
    ) -> Result<()> {
        if self.strategy.is_none() {
            return Ok(());
        }
        ensure!(
            !timeline.truncated && !timeline.cycle_detected && failures.is_empty(),
            "incomplete development history"
        );
        let ids: Vec<_> = timeline.chain.iter().map(|row| row.id.clone()).collect();
        ensure!(
            ids.iter().all(|id| req.allowed.contains(id)),
            "out-of-scope history"
        );
        let contested: Vec<_> = timeline
            .chain
            .iter()
            .filter(|row| row.contested)
            .map(|row| row.id.clone())
            .collect();
        let history = timeline
            .chain
            .iter()
            .map(|row| HistoryState {
                id: row.id.clone(),
                current: row.current,
                archived: row.archived,
                contested: row.contested,
                target: row.is_target,
            })
            .collect();
        self.phases.push(Phase {
            executed: None,
            baseline_executed: None,
            trace: None,
            not_retrieved: Vec::new(),
            observed: Observed {
                suite: "recorded",
                case: req.case.into(),
                input_hash: text_sha256(req.query),
                ordinal: req.ordinal,
                surface: "history",
                provider: engine.embedder().model_id().into(),
                dimensions: engine.embedder().dim(),
                limit: req.limit,
                assertion: assert_exact_ids(req.expected, &ids),
                forbidden_returned: ids
                    .into_iter()
                    .filter(|id| req.forbidden.contains(id))
                    .collect(),
                contested: assert_exact_ids(req.contested, &contested),
                hits: Vec::new(),
                history: Some(history),
                abstained: None,
                refusal_expected: None,
                degraded: false,
                snapshot_available: None,
                operations: self.start(engine).since(before),
                probe: None,
                probe_operations: Operations::default(),
                renderer: None,
                hook: None,
            },
        });
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        // Derive expected keys from frozen inputs, never from observed successes.
        #[derive(Deserialize)]
        struct Manifest {
            cases: Vec<Case>,
        }
        #[derive(Deserialize)]
        struct Case {
            id: String,
            queries: Vec<Query>,
        }
        #[derive(Deserialize)]
        struct Query {
            history_target: Option<MemoryId>,
            query: String,
            expected_ids: Vec<MemoryId>,
            limit: usize,
        }
        let mut phases = self.phases.iter();
        let strategy = self
            .strategy
            .ok_or_else(|| anyhow::anyhow!("no arm requested"))?;
        for (suite, raw) in [("recorded", CODING), ("deterministic", PRECISION)] {
            let manifest: Manifest = serde_json::from_str(raw)?;
            for case in manifest.cases {
                for (ordinal, query) in case.queries.into_iter().enumerate() {
                    let phase = phases
                        .next()
                        .ok_or_else(|| anyhow::anyhow!("missing phase"))?;
                    let o = &phase.observed;
                    ensure!(
                        o.suite == suite
                            && o.case == case.id
                            && o.ordinal == ordinal
                            && o.input_hash == text_sha256(&query.query)
                            && o.limit == query.limit,
                        "wrong replay phase"
                    );
                    ensure!(
                        !o.degraded
                            && o.operations.substitutions == 0
                            && o.probe_operations.substitutions == 0,
                        "degraded or substituted replay"
                    );
                    if let Some(target) = query.history_target {
                        ensure!(
                            o.surface == "history"
                                && o.history.as_ref().is_some_and(|rows| rows
                                    .iter()
                                    .any(|r| r.id == target && r.target))
                                && o.operations
                                    == Operations {
                                        backend: 1,
                                        ..Default::default()
                                    }
                                && phase.trace.is_none()
                                && phase.executed.is_none(),
                            "invalid history phase"
                        );
                        continue;
                    }
                    strategy.verify(phase.executed)?;
                    ensure!(
                        o.surface == "recall"
                            && o.operations.embeddings == 1
                            && o.operations.backend > 0
                            && o.operations.credits == o.hits.len(),
                        "invalid recall operations"
                    );
                    ensure!(
                        o.abstained != Some(AbstainReason::DegradedBackend)
                            && o.abstained.is_some() == o.hits.is_empty(),
                        "inconsistent abstention"
                    );
                    ensure!(
                        o.renderer.is_some()
                            && o.hook.is_some()
                            && (o.abstained.is_some() || o.renderer == o.hook),
                        "missing or inconsistent preparation"
                    );
                    let ids: Vec<_> = o.hits.iter().map(|hit| hit.id.clone()).collect();
                    ensure!(
                        assert_exact_ids(&query.expected_ids, &ids) == o.assertion,
                        "wrong query verdict"
                    );
                    ensure!(
                        (strategy != TrialStrategy::Base(Strategy::Linear))
                            == phase.trace.is_some(),
                        "missing or unexpected trace"
                    );
                    if let Some(trace) = &phase.trace {
                        let added = graph::validate_expansion(strategy, trace, o)?;
                        ensure!(
                            trace.linear_executed
                                && trace.limit == o.limit
                                && trace.discovered_count
                                    == trace.excluded_count + trace.candidates.len()
                                && trace.candidates.iter().filter(|c| c.credited).count() + added
                                    == ids.len(),
                            "incomplete trace"
                        );
                        for c in &trace.candidates {
                            ensure!(
                                c.keyword_rank.is_some()
                                    || c.vector_rank.is_some()
                                    || c.graph_hops.is_some(),
                                "missing discovery evidence"
                            );
                            ensure!(
                                c.credited == (c.disposition == Disposition::Served),
                                "invalid credit"
                            );
                            ensure!(
                                c.assessment.is_some()
                                    == (c.rank.is_some()
                                        && matches!(
                                            strategy,
                                            TrialStrategy::Qualification(_)
                                                | TrialStrategy::Combined
                                        ))
                                    && c.assessment.is_some_and(|a| !a.accepted)
                                        == (c.disposition == Disposition::Unsupported),
                                "missing or inconsistent support assessment"
                            );
                            if matches!(
                                c.disposition,
                                Disposition::Unsupported
                                    | Disposition::BelowFloor
                                    | Disposition::Served
                                    | Disposition::Withheld
                                    | Disposition::SlotExhausted
                            ) {
                                ensure!(
                                    c.score.is_some()
                                        && c.adjusted.is_some()
                                        && c.rank.is_some()
                                        && c.raw_rank.is_some()
                                        && c.trust_multiplier.is_some()
                                        && c.session_multiplier.is_some(),
                                    "missing scoring evidence"
                                );
                                ensure!(
                                    c.floor.is_some()
                                        == (c.disposition != Disposition::SlotExhausted),
                                    "inconsistent floor evaluation"
                                );
                            }
                        }
                        for (slot, id) in ids.iter().take(ids.len() - added).enumerate() {
                            ensure!(
                                trace.candidates.iter().any(|c| &c.id == id
                                    && c.disposition == Disposition::Served
                                    && c.credited
                                    && c.slot == Some(slot)
                                    && c.adjusted == Some(o.hits[slot].score)
                                    && c.score.is_some()),
                                "served row missing from trace"
                            );
                        }
                    }
                }
            }
        }
        ensure!(phases.next().is_none(), "unexpected extra phase");
        Ok(())
    }
}

async fn replay(strategy: TrialStrategy) -> Result<Run> {
    Ok(replay_with_verdicts(strategy).await?.0)
}

async fn replay_with_verdicts(strategy: TrialStrategy) -> Result<(Run, usize, usize)> {
    check_inputs(CODING, PRECISION, VECTORS)?;
    let mut run = Run {
        strategy: Some(strategy),
        phases: Vec::new(),
    };
    let recorded = crate::coding_memory::replay_into(VECTORS, &mut run).await?;
    let deterministic = crate::assertion_precision::replay_into(&mut run).await?;
    run.validate()?;
    let supported = recorded
        .cases
        .iter()
        .filter(|case| {
            !matches!(case.category.as_str(), "abstention" | "unsupported_two_hop") && case.passed
        })
        .count();
    Ok((run, supported, deterministic.passed_required_cases))
}

/// The side report is emitted only after every phase agrees with a fresh baseline.
pub async fn paired_report() -> Result<impl Serialize> {
    #[derive(Serialize)]
    struct Report {
        schema_version: u8,
        run: String,
        clock: &'static str,
        coding_sha256: &'static str,
        precision_sha256: &'static str,
        vectors_sha256: &'static str,
        baseline_requested: TrialStrategy,
        requested: TrialStrategy,
        phases: Vec<Phase>,
    }
    let baseline = replay(TrialStrategy::Base(Strategy::Linear)).await?;
    let mut observed = replay(TrialStrategy::Base(Strategy::InstrumentedLinear)).await?;
    for (base, trial) in baseline.phases.into_iter().zip(&mut observed.phases) {
        ensure!(base.observed == trial.observed, "tracing changed replay");
        trial.baseline_executed = base.executed;
    }
    Ok(Report {
        schema_version: 1,
        run: chrono::Utc::now().to_rfc3339(),
        clock: "2026-01-01T00:00:00Z",
        coding_sha256: CODING_HASH,
        precision_sha256: PRECISION_HASH,
        vectors_sha256: VECTOR_HASH,
        baseline_requested: TrialStrategy::Base(Strategy::Linear),
        requested: TrialStrategy::Base(Strategy::InstrumentedLinear),
        phases: observed.phases,
    })
}
