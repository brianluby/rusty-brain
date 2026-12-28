//! Controlled graph capacity, not an estimate of natural semantic recall.
use super::{Counted, Engine, Hit};
use crate::backend::{eval_namespace, SqliteBackend};
use crate::strategy::{Strategy, TrialStrategy};
use anyhow::Result;
use rb_embed::{DeterministicProvider, EmbedKind, EmbeddingProvider};
use rb_engine::{GraphTrial, MemoryBackend, MemoryEngine};
use rb_types::{LinkType, MemoryId, MemoryLink, MemoryNote, MemoryType, RecallFilter};
use serde_json::{json, Value};
use std::time::Instant;

const QUERY: &str = "orchestrator rollback";
const LIMIT: usize = 4;
const FILLERS: usize = LIMIT * 4 - 1;
const HUB: usize = 128;
const WARMUP: usize = 4;
const SAMPLES: usize = 100;
const ARMS: [TrialStrategy; 4] = [
    TrialStrategy::Base(Strategy::InstrumentedLinear),
    TrialStrategy::Graph(GraphTrial::Discover),
    TrialStrategy::Graph(GraphTrial::Admit),
    TrialStrategy::Combined,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Sparse,
    Hub,
    Unrelated,
    SubjectOnly,
    Ambiguous,
    Truncated,
    Direct,
    OneHop,
    Archived,
    Foreign,
    LowConfidence,
}

impl Case {
    fn excluded(self) -> bool {
        matches!(self, Self::Archived | Self::Foreign | Self::LowConfidence)
    }

    fn references(self) -> usize {
        match self {
            Self::Ambiguous => 2,
            Self::Truncated => 64,
            _ => 1,
        }
    }

    fn provenance(self) -> usize {
        if self == Self::Hub {
            HUB
        } else {
            0
        }
    }
}

// Stable indices: seed, bridge, endpoint(s), retired dependency, keyword fillers,
// then provenance destinations. Sparse and hub differ only in their links.
async fn fixture(
    case: Case,
    arm: TrialStrategy,
) -> Result<(Engine<DeterministicProvider>, Vec<MemoryId>)> {
    let now = "2026-01-01T00:00:00Z".parse()?;
    let engine = MemoryEngine::new(
        SqliteBackend::in_memory(32)?,
        Counted::new(DeterministicProvider::new(32), |_| 0),
        eval_namespace(),
    )
    .with_fixed_now(now);
    let engine = arm.configure(engine);
    let backend = engine.backend();
    let retired = 2 + case.references();
    let extra = if matches!(case, Case::Sparse | Case::Hub) {
        HUB
    } else {
        0
    };
    let count = retired + 1 + FILLERS + extra;
    let ids = (0..count)
        .map(|i| {
            // Put half the hub's excluded edges before the qualifying edge
            // even in target-ID order, not just in insertion order.
            let key = if count - i <= extra / 2 {
                count - i
            } else {
                HUB + i
            };
            format!("76420000-0000-4000-8000-{key:012}").parse()
        })
        .collect::<rb_types::Result<Vec<MemoryId>>>()?;
    for (i, id) in ids.iter().enumerate() {
        // FTS uses OR: omission of a vector alone cannot hide an exact word.
        // Fill the keyword window with stronger lexical hits below their own
        // serving floor. Verify the actual candidate boundary on every call.
        let filler = i > retired && i <= retired + FILLERS;
        let content = match i {
            0 => "orchestrator rollback policy orchestrator rollback",
            1 => "canary deployment",
            2 if case == Case::Direct => "orchestrator rollback restored traffic",
            2 if case == Case::Unrelated => "scheduling lunch in the garden",
            2 if case == Case::SubjectOnly => "canary orchestrator scheduling meeting",
            2 => "canary rollback restored traffic",
            3 if case == Case::Ambiguous => "canary rollback prevented outage",
            _ if filler => "orchestrator rollback old session sample data",
            _ => "historical meeting record",
        };
        let mut note = MemoryNote::new(eval_namespace(), content.into(), MemoryType::Insight, 7);
        note.id = id.clone();
        note.created_at = now;
        if filler {
            note.session_id = Some(format!("old-{i}"));
            note.importance = 1;
            note.created_at = "2020-01-01T00:00:00Z".parse()?;
            note.confidence = 0.2;
        }
        note.updated_at = note.created_at;
        if i == 1 {
            match case {
                Case::Foreign => note.namespace = rb_types::Namespace::Global,
                Case::LowConfidence => note.confidence = 0.05,
                _ => {}
            }
        }
        let vector = if i == 0 {
            engine
                .embedder()
                .embed(&[content.into()], EmbedKind::Document)
                .await?
                .pop()
        } else {
            None
        };
        backend.write(note, vector).await?;
    }
    let link = |source: usize, target: usize, link_type| MemoryLink {
        source_id: ids[source].clone(),
        target_id: ids[target].clone(),
        link_type,
        strength: 1.0,
        reason: "authored coding evidence fixture".into(),
        created_at: now,
    };
    backend.add_link(link(0, 1, LinkType::References)).await?;
    if case == Case::OneHop {
        backend.add_link(link(0, 2, LinkType::References)).await?;
    }
    for i in 0..case.provenance() {
        backend
            .add_link(link(1, count - 1 - i, LinkType::DerivedFrom))
            .await?;
    }
    for i in (2..retired).rev() {
        backend.add_link(link(1, i, LinkType::References)).await?;
    }
    // Both a first-pass result and a potential addition must carry a warning.
    for i in [0, 2] {
        backend
            .add_link(link(i, retired, LinkType::DerivedFrom))
            .await?;
    }
    backend.archive_for_eval(&ids[retired])?;
    if case == Case::Archived {
        backend.archive_for_eval(&ids[1])?;
    }
    Ok((engine, ids))
}

#[derive(Default)]
struct Measurements {
    micros: Vec<u128>,
    backend: usize,
    embeddings: usize,
    credits: usize,
    examined: usize,
    vm_steps: usize,
    truncated: bool,
    max_backend: usize,
    max_embeddings: usize,
    false_expansions: usize,
    missing_warnings: usize,
    invalid: usize,
    hits: Option<Vec<Hit>>,
}

impl Measurements {
    async fn sample(
        &mut self,
        case: Case,
        arm: TrialStrategy,
        engine: &Engine<DeterministicProvider>,
        ids: &[MemoryId],
        measured: bool,
    ) -> Result<()> {
        let (calls, credits) = engine.backend().operation_counts();
        let embeddings = engine.embedder().calls();
        let started = Instant::now();
        let (out, trace) = engine
            .recall_traced(QUERY, LIMIT, &RecallFilter::default(), ids)
            .await?;
        let elapsed = started.elapsed().as_micros();
        let (after, credited) = engine.backend().operation_counts();
        let cost = (
            after - calls,
            engine.embedder().calls() - embeddings,
            credited - credits,
        );
        self.max_backend = self.max_backend.max(cost.0);
        self.max_embeddings = self.max_embeddings.max(cost.1);
        if measured {
            self.micros.push(elapsed);
        }
        let baseline = arm == ARMS[0];
        let request = !baseline && !case.excluded();
        let earlier = matches!(case, Case::Direct | Case::OneHop);
        let admit = matches!(case, Case::Sparse | Case::Hub)
            && matches!(
                arm,
                TrialStrategy::Graph(GraphTrial::Admit) | TrialStrategy::Combined
            );
        let expected = 1 + usize::from(!case.excluded()) + usize::from(earlier || admit);
        let served = |id: &MemoryId| out.results.iter().any(|r| r.memory.id == *id);
        let mut valid = trace.linear_executed
            && TrialStrategy::from_graph_dispatch(
                out.executed_fusion,
                out.executed_qualification,
                out.executed_graph,
                trace.linear_executed,
            ) == Some(arm)
            && !out.degraded
            && out.snapshot.is_some()
            && out.abstained.is_none()
            && trace.graph_seed.as_ref() == Some(&ids[0])
            && trace.requested_depth == Some(1)
            && trace.excluded_count == 0
            && trace
                .candidates
                .iter()
                .filter(|c| c.keyword_rank.is_some())
                .count()
                == LIMIT * 4
            && out.results.len() == expected
            && cost.2 == expected
            && cost.1 == 1
            && served(&ids[0])
            && served(&ids[1]) != case.excluded()
            && served(&ids[2]) == (earlier || admit)
            && trace.candidates.iter().all(|c| c.credited == served(&c.id))
            && (!matches!(case, Case::Archived | Case::Foreign)
                || trace.candidates.iter().all(|c| c.id != ids[1]))
            && trace
                .candidates
                .iter()
                .any(|c| c.id == ids[0] && c.keyword_rank == Some(0) && c.vector_rank.is_some())
            && (case.excluded()
                || trace.candidates.iter().any(|c| {
                    c.id == ids[1]
                        && c.graph_hops == Some(1)
                        && c.keyword_rank.is_none()
                        && c.vector_rank.is_none()
                }));
        let endpoint = trace.candidates.iter().find(|c| c.id == ids[2]);
        valid &= match case {
            Case::Direct => {
                endpoint.is_some_and(|c| c.keyword_rank.is_some() && c.graph_hops.is_none())
            }
            Case::OneHop => endpoint.is_some_and(|c| {
                c.graph_hops == Some(1) && c.keyword_rank.is_none() && c.vector_rank.is_none()
            }),
            _ => endpoint.is_none(),
        };
        for row in &out.results {
            let id = &row.memory.id;
            let warning = id == &ids[0] || id == &ids[2];
            self.missing_warnings += usize::from(warning && !row.dependency_review);
            valid &= row.dependency_review == warning
                && !row.memory.contested
                && !row.stale
                && row.stale_reason.is_none()
                && (baseline || row.memory.links.is_empty());
            if id == &ids[2] && admit {
                valid &= row.channels.graph
                    && !row.channels.fts
                    && !row.channels.vector
                    && row.channel_scores.is_some_and(|s| s.graph == Some(0.5))
                    && (row.score - 0.136).abs() < 1e-6;
            }
            let allowed = id == &ids[0]
                || (id == &ids[1] && !case.excluded())
                || (id == &ids[2] && (earlier || admit));
            self.false_expansions += usize::from(!allowed);
        }
        valid &= trace.expansion.is_some() == request;
        if let Some(expansion) = &trace.expansion {
            let edges = case.references().min(8);
            valid &= !expansion.failed
                && expansion.excluded_count == 0
                && expansion.vm_steps > 0
                && expansion.examined == edges
                && expansion.truncated == (case == Case::Truncated)
                && expansion.candidates.len() == if earlier { 0 } else { edges };
            let ambiguous = case == Case::Ambiguous
                && matches!(
                    arm,
                    TrialStrategy::Graph(GraphTrial::Admit) | TrialStrategy::Combined
                );
            valid &= expansion.ambiguous == ambiguous;
            for (i, c) in expansion.candidates.iter().enumerate() {
                valid &= ids.get(i + 2) == Some(&c.id)
                    && c.graph_hops == 2
                    && (c.score - 0.136).abs() < 1e-6
                    && (c.floor - 0.144).abs() < 1e-6
                    && c.served == admit
                    && c.credited == admit
                    && c.supported == (admit || ambiguous);
            }
            self.examined = self.examined.max(expansion.examined);
            self.vm_steps = self.vm_steps.max(expansion.vm_steps);
            self.truncated |= expansion.truncated;
        }
        if let Some(hits) = &self.hits {
            valid &= cost == (self.backend, self.embeddings, self.credits)
                && hits.len() == out.results.len()
                && hits
                    .iter()
                    .zip(&out.results)
                    .all(|(hit, row)| *hit == Hit::from(row));
        } else {
            (self.backend, self.embeddings, self.credits) = cost;
            self.hits = Some(out.results.iter().map(Hit::from).collect());
        }
        self.invalid += usize::from(!valid);
        Ok(())
    }
}

pub(super) async fn compare() -> Result<Value> {
    run(SAMPLES).await
}

async fn run(paired_samples: usize) -> Result<Value> {
    use Case::*;
    let mut cases = Vec::new();
    let mut controls_passed = true;
    let mut storage_passed = true;
    let mut latency_passed = true;
    let mut sparse = None;
    let mut false_expansions = 0;
    for case in [
        Sparse,
        Hub,
        Unrelated,
        SubjectOnly,
        Ambiguous,
        Truncated,
        Direct,
        OneHop,
        Archived,
        Foreign,
        LowConfidence,
    ] {
        let mut fixtures = Vec::new();
        for arm in ARMS {
            fixtures.push(fixture(case, arm).await?);
        }
        let mut observations = ARMS.map(|_| Measurements::default());
        let samples = if matches!(case, Sparse | Hub | Truncated) {
            paired_samples
        } else {
            1
        };
        for round in 0..WARMUP + samples {
            // Rotate the starting arm to avoid systematic warm-cache advantage.
            for offset in 0..ARMS.len() {
                let i = (round + offset) % ARMS.len();
                let (engine, ids) = &fixtures[i];
                observations[i]
                    .sample(case, ARMS[i], engine, ids, round >= WARMUP)
                    .await?;
            }
        }
        for m in &mut observations {
            m.micros.sort_unstable();
        }
        let mut arms = Vec::new();
        let base_calls = observations[0].backend;
        let base_embeddings = observations[0].embeddings;
        let base_hits = observations[0].hits.as_deref().unwrap_or_default();
        for (i, m) in observations.iter().enumerate() {
            let (engine, ids) = &fixtures[i];
            let notes = engine
                .backend()
                .get_many(eval_namespace(), ids.clone())
                .await?;
            let hits = m.hits.as_deref().unwrap_or_default();
            let foreign_ok = case != Foreign
                || engine
                    .backend()
                    .get(rb_types::Namespace::Global, ids[1].clone())
                    .await?
                    .is_some_and(|n| n.access_count == 0);
            let credits_ok = foreign_ok
                && notes.len() == ids.len() - usize::from(case == Foreign)
                && notes.iter().all(|n| {
                    n.access_count
                        == if hits.iter().any(|h| h.id == n.id) {
                            (WARMUP + samples) as u64
                        } else {
                            0
                        }
                });
            let extra = usize::from(i > 0 && !case.excluded());
            let hub_reference = sparse
                .as_ref()
                .filter(|_| case == Hub)
                .map(|prev: &[Measurements; 4]| &prev[i]);
            let invariant = hub_reference.is_none_or(|prev| {
                m.hits == prev.hits && m.examined == prev.examined && m.truncated == prev.truncated
            });
            let bounded_work = hub_reference.is_none_or(|prev| m.vm_steps <= prev.vm_steps);
            let percentile = |p: usize| (p * samples).div_ceil(100) - 1;
            let latency_ok = samples == 1
                || [50, 95, 99]
                    .map(percentile)
                    .iter()
                    .all(|&j| m.micros[j] * 10 <= observations[0].micros[j] * 11);
            let valid = m.invalid == 0
                && m.false_expansions == 0
                && credits_ok
                && invariant
                && hits.starts_with(base_hits)
                && m.backend == base_calls + extra
                && m.embeddings == base_embeddings;
            controls_passed &= valid;
            storage_passed &= bounded_work;
            latency_passed &= latency_ok;
            false_expansions += m.false_expansions;
            arms.push(json!({
                "arm": ARMS[i], "passed": valid && latency_ok && bounded_work, "invalid_calls": m.invalid,
                "controls_passed": valid, "storage_passed": bounded_work, "latency_passed": (samples > 1).then_some(latency_ok),
                "false_expansions": m.false_expansions, "missing_warnings": m.missing_warnings,
                "credits_per_call": m.credits, "stored_credits_match": credits_ok,
                "backend_per_call": m.backend, "max_backend_delta": m.max_backend as i64 - base_calls as i64,
                "embeddings_per_call": m.embeddings, "max_embedding_delta": m.max_embeddings as i64 - base_embeddings as i64,
                "max_examined_ranking_edges": m.examined, "max_window_vm_steps": m.vm_steps,
                "observed_truncated": m.truncated,
                "provenance_invariant": invariant,
                "latency_us": (samples > 1).then(|| json!({"p50": m.micros[percentile(50)], "p95": m.micros[percentile(95)], "p99": m.micros[percentile(99)]}))
            }));
        }
        cases.push(json!({
            "case": format!("{case:?}"), "samples_per_arm": samples,
            "seed_references": 1 + usize::from(case == OneHop), "bridge_references": case.references(),
            "bridge_provenance": case.provenance(), "warning_dependencies": 2, "arms": arms,
        }));
        if case == Sparse {
            sparse = Some(observations);
        }
    }
    Ok(
        json!({"passed": controls_passed && storage_passed && latency_passed, "false_expansions": false_expansions,
        "controls_passed":controls_passed, "storage_passed":storage_passed, "latency_passed":latency_passed,
        "warmup_per_arm": WARMUP, "workload": "controlled vector omission and keyword cutoff; traced SQLite recall, rotating paired arms", "cases": cases}),
    )
}

#[cfg(test)]
#[tokio::test]
async fn fanout_gate_keeps_discovery_uncredited_and_rejects_cost_growth() -> Result<()> {
    let report = run(2).await?;
    let cases = report["cases"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing cases"))?;
    assert_eq!(report["false_expansions"], 0);
    let sparse = &cases[0]["arms"];
    assert_eq!(sparse[1]["credits_per_call"], 2, "{sparse}");
    assert_eq!(sparse[2]["credits_per_call"], 3, "{sparse}");
    for case in cases {
        for arm in case["arms"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("missing arms"))?
        {
            assert_eq!(arm["invalid_calls"], 0, "{case}");
            assert_eq!(arm["stored_credits_match"], true, "{case}");
            // A genuine increase in storage work is a negative experiment,
            // not a test failure. It must make certification impossible.
            assert_eq!(arm["controls_passed"], true, "{case}");
            if arm["storage_passed"] == false || arm["latency_passed"] == false {
                assert_eq!(report["passed"], false);
            }
        }
    }
    Ok(())
}
