//! Offline paired qualification controls. Only hash-locked inputs can request traces.

use crate::assertion_precision::{assert_exact_ids, IdSetAssertion, ReturnedEvidence, FIXTURE};
use crate::backend::{eval_namespace, SqliteBackend, EVAL_DIM};
use crate::corpus::FixtureMemory;
use crate::evidence::Counted;
use crate::replay::{text_sha256, EmbeddingFixture, ReplayProvider};
use crate::strategy::{Strategy, TrialStrategy, QUALIFICATION_ARMS};
use anyhow::{ensure, Context, Result};
use rb_embed::{DeterministicProvider, EmbeddingProvider};
use rb_engine::{
    embedding_input, MemoryBackend, MemoryEngine, Provenance, Qualification, RecallTrace,
    RememberInput, Support,
};
use rb_types::{AbstainReason, MemoryId, MemoryType, Namespace, RecallFilter};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

type Source = (&'static str, &'static str);
const DEVELOPMENT: Source = (
    include_str!("../fixtures/qualification/development.json"),
    "00632ede4b6052fc16e16ec92d8fb006d4eab5a91caebe9869948303a275969a",
);
const CONFIRMATION: Source = (
    include_str!("../fixtures/qualification/confirmation.json"),
    "f03a3c594325d367e9ed16d2070eb9aa7f055f56a101df85475117a987653044",
);
const TOPICS_HASH: &str = "daf37ec3ca9aa76c350ed313655cc310add3ef54ef316e795ffd0e9343fe61e6";
const GOLDEN_HASH: &str = "7d33087001142b95097551e564fe18d6ae9cd6e474e9d7c5779c2358acc9102e";
const RECORDING_HASH: &str = "716dd5edeb275d73d553ebbfdd59a4404ac7db03dae4f214765e40fa1e2ba818";

#[derive(Deserialize)]
struct Case<'a> {
    #[serde(default)]
    family: &'a str,
    #[serde(alias = "id")]
    subject: &'a str,
    namespace: Option<&'a str>,
    memories: Vec<Belief<'a>>,
    queries: Vec<Query<'a>>,
}

#[derive(Deserialize)]
struct Belief<'a> {
    id: MemoryId,
    content: &'a str,
    session_id: Option<&'a str>,
    importance: Option<u8>,
    document_sha256: Option<&'a str>,
}

#[derive(Deserialize)]
struct Query<'a> {
    #[serde(default)]
    facet: &'a str,
    query: &'a str,
    query_sha256: Option<&'a str>,
    expected_ids: Vec<MemoryId>,
}

fn cases((raw, hash): Source) -> Result<Vec<Case<'static>>> {
    ensure!(text_sha256(raw) == hash, "unreviewed contrast labels");
    let cases: Vec<Case> = serde_json::from_str(raw)?;
    for case in &cases {
        ensure!(
            case.queries.iter().any(|q| q.expected_ids.is_empty())
                && case.queries.iter().any(|q| !q.expected_ids.is_empty()),
            "unpaired contrast"
        );
        for q in &case.queries {
            ensure!(
                q.expected_ids
                    .iter()
                    .all(|id| case.memories.iter().any(|m| m.id == *id)),
                "unknown label"
            );
        }
    }
    Ok(cases)
}

// Only replay the exact golden keys. No query-to-document fallback, other queries
// or new vectors; a missing recording blocks the comparison before any trial.
struct Recording {
    memory: FixtureMemory,
    vectors: EmbeddingFixture,
}

fn recording(case: &Case<'_>) -> Result<Recording> {
    const GOLDEN: &str = include_str!("../fixtures/corpus.json");
    const VECTORS: &str = include_str!("../fixtures/embeddings/all-MiniLM-L6-v2.json");
    ensure!(
        text_sha256(GOLDEN) == GOLDEN_HASH && text_sha256(VECTORS) == RECORDING_HASH,
        "unreviewed golden inputs"
    );
    let corpus = crate::Corpus::from_json(GOLDEN)?;
    let memory = corpus
        .memories
        .into_iter()
        .find(|m| m.key == case.subject)
        .context("missing golden document")?;
    ensure!(
        case.memories.len() == 1 && memory.content == case.memories[0].content,
        "wrong golden document"
    );
    for q in &case.queries {
        let golden = corpus
            .golden_queries
            .iter()
            .find(|g| g.query == q.query)
            .context("not a development query")?;
        ensure!(
            golden.expected.contains(&memory.key) != q.expected_ids.is_empty()
                && q.query_sha256 == Some(text_sha256(q.query).as_str()),
            "golden label or key mismatch"
        );
    }
    let mut vectors: EmbeddingFixture = serde_json::from_str(VECTORS)?;
    vectors.vectors.retain(|v| {
        let key = Some(v.text_sha256.as_str());
        match v.input_kind.as_str() {
            "document" => case.memories[0].document_sha256 == key,
            "query" => case.queries.iter().any(|q| q.query_sha256 == key),
            _ => false,
        }
    });
    ensure!(
        vectors.vectors.len() == case.queries.len() + 1,
        "missing exact recording"
    );
    Ok(Recording { memory, vectors })
}

#[derive(Default, Serialize)]
struct Totals {
    questions: usize,
    exact: usize,
    positives: usize,
    retained: usize,
    missing: usize,
    extra: usize,
    duplicate: usize,
    negatives: usize,
    healthy_refusals: usize,
    false_admissions: usize,
    vector_only_controls: usize,
    vector_only_verified: usize,
    backend_overruns: usize,
    lost_vs_baseline: usize,
    lost_vs_joint: Option<usize>,
}

#[derive(Default, Serialize)]
struct Facet {
    supported: usize,
    unsupported: usize,
    uncertain: usize,
    uncertain_positives: usize,
    uncertain_missing: usize,
    uncertain_lost_vs_baseline: usize,
    uncertain_lost_vs_joint: Option<usize>,
}

#[derive(Serialize)]
struct Question {
    family: &'static str,
    subject: &'static str,
    facet: &'static str,
    order: &'static str,
    swapped: bool,
    ordinal: usize,
    executed: TrialStrategy,
    provider: String,
    dimensions: usize,
    degraded: bool,
    document_sha256: Option<&'static str>,
    query_sha256: Option<&'static str>,
    embeddings: usize,
    substitutions: usize,
    backend: usize,
    backend_overrun: bool,
    vector_only_verified: Option<bool>,
    credits: usize,
    assertion: IdSetAssertion,
    hits: Vec<ReturnedEvidence>,
    abstained: Option<AbstainReason>,
    trace: RecallTrace,
    passed: bool,
}

#[derive(Serialize)]
struct Arm {
    requested: TrialStrategy,
    totals: Totals,
    families: BTreeMap<&'static str, Totals>,
    facets: BTreeMap<&'static str, Facet>,
    questions: Vec<Question>,
    passed: bool,
}

/// The reference treatment is Joint; isolated and uncertainty-rejection arms
/// are diagnostics, never alternative routes to a pass.
#[derive(Serialize)]
pub struct ContrastReport {
    confirmation: bool,
    fixture_sha256: &'static str,
    golden_sha256: &'static str,
    recording_sha256: &'static str,
    original_topics_sha256: Option<&'static str>,
    arms: Vec<Arm>,
    pub passed: bool,
}

impl Arm {
    fn summarize(&mut self, baseline: Option<&Arm>, joint: Option<&Arm>) -> Result<()> {
        if let Some(base) = baseline {
            ensure!(
                base.questions.len() == self.questions.len(),
                "incomplete comparison"
            );
        }
        for (i, q) in self.questions.iter_mut().enumerate() {
            q.backend_overrun = baseline.is_some_and(|b| q.backend > b.questions[i].backend);
            let base = baseline.map_or(&*q, |b| &b.questions[i]);
            let joint = joint.map(|j| &j.questions[i]);
            ensure!(
                q.subject == base.subject
                    && q.ordinal == base.ordinal
                    && q.order == base.order
                    && q.swapped == base.swapped,
                "unpaired recall"
            );
            let a = &q.assertion;
            let lost = |other: &Question| {
                a.missing_ids
                    .iter()
                    .filter(|id| other.assertion.returned_ids.contains(id))
                    .count()
            };
            for counts in [&mut self.totals, self.families.entry(q.family).or_default()] {
                counts.questions += 1;
                counts.backend_overruns += usize::from(q.backend_overrun);
                if let Some(verified) = q.vector_only_verified {
                    counts.vector_only_controls += 1;
                    counts.vector_only_verified += usize::from(verified);
                }
                counts.exact += usize::from(q.passed);
                counts.positives += a.expected_ids.len();
                counts.retained += a.expected_ids.len() - a.missing_ids.len();
                counts.missing += a.missing_ids.len();
                counts.extra += a.extra_ids.len();
                counts.duplicate += a.duplicate_ids.len();
                counts.lost_vs_baseline += lost(base);
                if let Some(j) = joint {
                    *counts.lost_vs_joint.get_or_insert(0) += lost(j);
                }
                if a.expected_ids.is_empty() {
                    counts.negatives += 1;
                    counts.healthy_refusals += usize::from(q.passed);
                    counts.false_admissions += usize::from(!q.hits.is_empty());
                }
            }
            if baseline.is_some() {
                crate::evidence::compare_pool(&base.trace, &q.trace)?;
            }
            for c in &q.trace.candidates {
                let Some(decision) = c.assessment else {
                    continue;
                };
                for (name, support) in [
                    ("qualifier", decision.qualifier),
                    ("property", decision.property),
                    ("vector", decision.vector),
                ] {
                    let facet = self.facets.entry(name).or_default();
                    if joint.is_some() {
                        facet.uncertain_lost_vs_joint.get_or_insert(0);
                    }
                    match support {
                        Support::NotApplicable => (),
                        Support::Supported => facet.supported += 1,
                        Support::Unsupported => facet.unsupported += 1,
                        Support::Uncertain => {
                            facet.uncertain += 1;
                            let id = c.id.to_string();
                            facet.uncertain_positives += usize::from(a.expected_ids.contains(&id));
                            if a.missing_ids.contains(&id) {
                                facet.uncertain_missing += 1;
                                facet.uncertain_lost_vs_baseline +=
                                    usize::from(base.assertion.returned_ids.contains(&id));
                                if let Some(j) = joint {
                                    *facet.uncertain_lost_vs_joint.get_or_insert(0) +=
                                        usize::from(j.assertion.returned_ids.contains(&id));
                                }
                            }
                        }
                    }
                }
            }
        }
        self.passed = self.totals.questions != 0
            && self.totals.questions == self.totals.exact
            && self.totals.backend_overruns == 0
            && self.totals.vector_only_controls == self.totals.vector_only_verified;
        Ok(())
    }
}

impl Case<'static> {
    async fn series<P: EmbeddingProvider>(
        &self,
        arm: &mut Arm,
        provider: Counted<P>,
        golden: Option<&FixtureMemory>,
        order: &'static str,
        swapped: bool,
        turns: &[usize],
    ) -> Result<()> {
        let namespace = self
            .namespace
            .map_or_else(|| Ok(eval_namespace()), Namespace::parse_db_string)?;
        let mut engine = MemoryEngine::new(
            SqliteBackend::in_memory(provider.dim())?,
            provider,
            namespace,
        )
        .with_fixed_now("2026-01-01T00:00:00Z".parse()?);
        engine = arm.requested.configure(engine);
        let mut allowed = Vec::with_capacity(self.memories.len());
        for (index, m) in self.memories.iter().enumerate() {
            // Match each policy to its own chatter. Leave cross-topic chatter alone.
            let source = if swapped {
                [2, 3, 0, 1].get(index).copied().unwrap_or(index)
            } else {
                index
            };
            let session_id = self.memories[source].session_id.map(String::from);
            let (mut note, vector) = engine
                .compose_note(RememberInput {
                    content: m.content.into(),
                    context: golden
                        .filter(|g| !g.context.is_empty())
                        .map(|g| g.context.clone()),
                    memory_type: golden.map_or(MemoryType::Insight, |g| g.memory_type),
                    importance: golden.map_or(m.importance.unwrap_or(7), |g| g.importance),
                    keywords: golden.map(|g| g.keywords.clone()).unwrap_or_default(),
                    tags: golden.map(|g| g.tags.clone()).unwrap_or_default(),
                    provenance: Provenance {
                        session_id,
                        ..Default::default()
                    },
                    confidence: Some(1.0),
                    legacy_unknown: false,
                    human_curated: false,
                    related_files: Vec::new(),
                    anchors: Vec::new(),
                    trust_class: None,
                    choice_key: None,
                })
                .await?;
            ensure!(vector.is_some(), "blocked: missing document embedding");
            if let Some(key) = m.document_sha256 {
                let input = embedding_input(&note);
                ensure!(text_sha256(&input) == key, "wrong composed document key");
                for q in &self.queries {
                    ensure!(
                        !q.query
                            .split(|c: char| !c.is_alphanumeric())
                            .filter(|w| !w.is_empty())
                            .any(|w| input
                                .split(|c: char| !c.is_alphanumeric())
                                .any(|t| t.eq_ignore_ascii_case(w))),
                        "literal overlap in recorded control"
                    );
                }
            }
            note.id = m.id.clone();
            allowed.push(m.id.clone());
            engine.backend().write(note, vector).await?;
        }
        for &ordinal in turns {
            let q = &self.queries[ordinal];
            let before = engine.backend().operation_counts();
            let calls = engine.embedder().calls();
            let (out, trace) = engine
                .recall_traced(q.query, 5, &RecallFilter::default(), &allowed)
                .await?;
            let embeddings = engine.embedder().calls() - calls;
            let substitutions = engine.embedder().substitution_count();
            let after = engine.backend().operation_counts();
            let credits = after.1 - before.1;
            let executed = TrialStrategy::from_graph_dispatch(
                out.executed_fusion,
                out.executed_qualification,
                out.executed_graph,
                trace.linear_executed,
            );
            arm.requested.verify(executed)?;
            ensure!(
                trace.linear_executed
                    && embeddings == 1
                    && substitutions == 0
                    && !out.degraded
                    && credits == out.results.len()
                    && trace.excluded_count == 0
                    && trace.expansion.is_none()
                    && out.snapshot.is_some()
                    && trace.discovered_count == allowed.len()
                    && trace.candidates.len() == allowed.len(),
                "incomplete or degraded trial"
            );
            let ids: Vec<_> = out.results.iter().map(|r| r.memory.id.clone()).collect();
            for c in &trace.candidates {
                ensure!(
                    c.score.is_some()
                        && c.assessment.is_some() == out.executed_qualification.is_some()
                        && c.credited == ids.contains(&c.id),
                    "invalid assessment or credit"
                );
            }
            // Porter stemming can match even with zero shared literal tokens. Such a
            // control cannot certify vector-only retrieval; keep the actual evidence.
            let vector_only_verified = (golden.is_some()
                || (self.family == "collision" && q.expected_ids.is_empty()))
            .then(|| {
                trace.candidates.iter().all(|c| {
                    c.keyword_rank.is_none() && c.graph_hops.is_none() && c.vector_rank.is_some()
                })
            });
            for (slot, row) in out.results.iter().enumerate() {
                ensure!(
                    trace.candidates.iter().any(|c| c.id == row.memory.id
                        && c.slot == Some(slot)
                        && c.adjusted == Some(row.score)
                        && row.channels.fts == c.keyword_rank.is_some()
                        && row.channels.vector == c.vector_rank.is_some()
                        && row.channels.graph == c.graph_hops.is_some()),
                    "inconsistent result attribution"
                );
            }
            let hits = out
                .results
                .into_iter()
                .map(|r| ReturnedEvidence {
                    id: r.memory.id,
                    score: r.score,
                    channels: r.channels,
                })
                .collect();
            let assertion = assert_exact_ids(&q.expected_ids, &ids);
            let passed = assertion.passed
                && out.abstained
                    == q.expected_ids
                        .is_empty()
                        .then_some(AbstainReason::BelowThreshold);
            arm.questions.push(Question {
                family: self.family,
                subject: self.subject,
                facet: q.facet,
                order,
                swapped,
                ordinal,
                executed: executed.context("missing execution receipt")?,
                provider: engine.embedder().model_id().into(),
                dimensions: engine.embedder().dim(),
                degraded: out.degraded,
                document_sha256: self.memories[0].document_sha256,
                query_sha256: q.query_sha256,
                embeddings,
                substitutions,
                backend: after.0 - before.0,
                backend_overrun: false,
                vector_only_verified,
                credits,
                assertion,
                hits,
                abstained: out.abstained,
                trace,
                passed,
            });
        }
        Ok(())
    }
}

/// Run one frozen partition. The original two-topic ordering probe is a
/// development diagnostic only; confirmation never reuses its subjects.
pub async fn compare(confirmation: bool) -> Result<ContrastReport> {
    compare_arms(confirmation, false).await
}

/// These partitions have no authored paths: even one added request here is
/// a regression. Recheck Joint's original controls, not just its five wins.
pub(crate) async fn combined(confirmation: bool) -> Result<serde_json::Value> {
    let report = compare_arms(confirmation, true).await?;
    let mut counts = serde_json::Map::new();
    for arm in &report.arms {
        let key = match arm.requested {
            TrialStrategy::Base(Strategy::InstrumentedLinear) => "linear",
            TrialStrategy::Combined => "combined",
            _ => anyhow::bail!("wrong contrast strategy"),
        };
        counts.insert(key.into(), serde_json::to_value(&arm.totals)?);
    }
    Ok(
        serde_json::json!({"fixture_sha256": report.fixture_sha256, "passed": report.passed, "totals": counts}),
    )
}

async fn compare_arms(confirmation: bool, combined: bool) -> Result<ContrastReport> {
    let source = if confirmation {
        CONFIRMATION
    } else {
        DEVELOPMENT
    };
    let mut cases = cases(source)?;
    if !confirmation {
        #[derive(Deserialize)]
        struct Precision<'a> {
            #[serde(borrow)]
            cases: Vec<Case<'a>>,
        }
        ensure!(
            text_sha256(FIXTURE) == TOPICS_HASH,
            "unreviewed topic fixture"
        );
        let mut original = serde_json::from_str::<Precision>(FIXTURE)?
            .cases
            .into_iter()
            .find(|c| c.subject == "session-topic-drift")
            .context("missing topic probe")?;
        original.family = "original-topics";
        original.queries[0].facet = "authentication";
        original.queries[1].facet = "storage";
        cases.push(original);
    }
    let recorded = cases
        .iter()
        .find(|c| c.family == "vector")
        .context("missing paraphrase control")?;
    let recording = recording(recorded).context("blocked: unavailable golden recording")?;
    let mut arms: Vec<Arm> = Vec::new();
    let (selected, candidates): (_, &[_]) = if combined {
        (TrialStrategy::Combined, &[TrialStrategy::Combined])
    } else {
        (
            TrialStrategy::Qualification(Qualification::Joint),
            &QUALIFICATION_ARMS.map(TrialStrategy::Qualification),
        )
    };
    for requested in std::iter::once(TrialStrategy::Base(Strategy::InstrumentedLinear))
        .chain(candidates.iter().copied())
    {
        let mut arm = Arm {
            requested,
            totals: Totals::default(),
            families: BTreeMap::new(),
            facets: BTreeMap::new(),
            questions: Vec::new(),
            passed: false,
        };
        for case in &cases {
            let deterministic = || Counted::new(DeterministicProvider::new(EVAL_DIM), |_| 0);
            let turns: Vec<_> = (0..case.queries.len()).collect();
            match case.family {
                "topics" | "original-topics" => {
                    for swapped in [false, true] {
                        for ordinal in &turns {
                            case.series(
                                &mut arm,
                                deterministic(),
                                None,
                                "isolated",
                                swapped,
                                std::slice::from_ref(ordinal),
                            )
                            .await?;
                        }
                        case.series(&mut arm, deterministic(), None, "forward", swapped, &[0, 1])
                            .await?;
                        case.series(&mut arm, deterministic(), None, "reverse", swapped, &[1, 0])
                            .await?;
                    }
                }
                "vector" => {
                    let replay = ReplayProvider::from_fixture_strict(&recording.vectors)
                        .map_err(anyhow::Error::msg)?;
                    case.series(
                        &mut arm,
                        Counted::new(replay, ReplayProvider::query_fallbacks),
                        Some(&recording.memory),
                        "paired",
                        false,
                        &turns,
                    )
                    .await?;
                }
                _ => {
                    case.series(&mut arm, deterministic(), None, "paired", false, &turns)
                        .await?
                }
            }
        }
        arm.summarize(arms.first(), arms.iter().find(|a| a.requested == selected))?;
        arms.push(arm);
    }
    let passed = arms.iter().any(|a| a.requested == selected && a.passed);
    Ok(ContrastReport {
        confirmation,
        fixture_sha256: source.1,
        golden_sha256: GOLDEN_HASH,
        recording_sha256: RECORDING_HASH,
        original_topics_sha256: (!confirmation).then_some(TOPICS_HASH),
        arms,
        passed,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn partitions_do_not_share_subjects_queries_or_memories() -> anyhow::Result<()> {
        let dev = cases(DEVELOPMENT)?;
        let confirmation = cases(CONFIRMATION)?;
        for a in &dev {
            for b in &confirmation {
                assert_ne!(a.subject, b.subject);
                for m in &a.memories {
                    assert!(!b
                        .memories
                        .iter()
                        .any(|n| n.id == m.id || n.content == m.content));
                }
                for q in &a.queries {
                    assert!(!b.queries.iter().any(|p| p.query == q.query));
                }
            }
        }
        assert!(cases((DEVELOPMENT.0, CONFIRMATION.1)).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn development_isolates_recordings_and_session_provenance() -> anyhow::Result<()> {
        let report = compare(false).await?;
        let baseline = &report.arms[0];
        let reject = report
            .arms
            .iter()
            .find(|a| a.requested == TrialStrategy::Qualification(Qualification::RejectUncertain))
            .unwrap();
        assert!(reject.facets["vector"]
            .uncertain_lost_vs_joint
            .is_some_and(|count| count > 0));
        assert!(reject
            .questions
            .iter()
            .any(|q| q.facet == "primary-paraphrase" && !q.assertion.missing_ids.is_empty()));
        let answer = baseline
            .questions
            .iter()
            .find(|q| q.facet == "primary-paraphrase")
            .unwrap();
        assert!(answer.assertion.passed);
        assert!(answer.hits[0].channels.vector && !answer.hits[0].channels.fts);
        let session = baseline
            .questions
            .iter()
            .find(|q| q.facet == "session-only")
            .unwrap();
        assert!(session.assertion.passed);
        assert!(session.trace.candidates[0]
            .session_multiplier
            .is_some_and(|x| x < 1.0));
        for swapped in [false, true] {
            let topics: Vec<_> = baseline
                .questions
                .iter()
                .filter(|q| q.subject == "session-topic-drift" && q.swapped == swapped)
                .collect();
            assert_eq!(topics.len(), 6);
            for turn in &topics {
                let isolated = topics
                    .iter()
                    .find(|q| q.order == "isolated" && q.ordinal == turn.ordinal)
                    .unwrap();
                assert_eq!(turn.assertion.returned_ids, isolated.assertion.returned_ids);
                let policy = turn
                    .trace
                    .candidates
                    .iter()
                    .find(|c| turn.assertion.expected_ids.contains(&c.id.to_string()))
                    .unwrap();
                assert_eq!(policy.session_multiplier.is_some_and(|x| x < 1.0), swapped);
            }
        }
        assert!(!baseline.passed);
        Ok(())
    }
}
