//! Offline only. Hold any extension until the original ranked read closes.
use super::SESSION_PROVENANCE_SCORE_MULTIPLIER;
use crate::qualification::terms;
use crate::trace::{ExpansionCandidate, ExpansionTrace, Recorder};
use rb_search::{Signals, Weights};
use rb_types::{GraphBatch, MemoryId, MemoryNote, RecallFilter, RepoSnapshot, SearchResult};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphTrial {
    Discover,
    Admit,
}

pub(super) struct Prefix<'a> {
    seed: &'a MemoryNote,
    pub bridges: Vec<&'a MemoryNote>,
    truncated: bool,
}

pub(super) struct Evaluation<'a> {
    pub trial: GraphTrial,
    pub query: &'a str,
    pub seen: &'a HashSet<MemoryId>,
    pub filter: &'a RecallFilter,
    pub weights: Weights,
    pub now: chrono::DateTime<chrono::Utc>,
    pub repo_snapshot: Option<&'a RepoSnapshot>,
}

impl<'a> Prefix<'a> {
    pub fn selected(
        id: &MemoryId,
        results: &'a [SearchResult],
        one_hop: impl Fn(&MemoryId) -> bool,
    ) -> Option<Self> {
        let seed = &results.iter().find(|r| r.memory.id == *id)?.memory;
        let mut eligible = results
            .iter()
            .map(|r| &r.memory)
            .filter(|n| n.id != *id && one_hop(&n.id));
        let bridges: Vec<_> = eligible.by_ref().take(4).collect();
        (!bridges.is_empty()).then(|| Self {
            seed,
            bridges,
            truncated: eligible.next().is_some(),
        })
    }

    pub fn evaluate(
        self,
        batch: GraphBatch,
        eval: Evaluation<'_>,
        floor: impl Fn(&MemoryNote) -> f32,
        trace: Option<&mut Recorder<'_>>,
    ) -> Option<SearchResult> {
        let truncated = self.truncated || batch.truncated;
        let mut report = ExpansionTrace {
            examined: batch.examined,
            vm_steps: batch.vm_steps,
            truncated,
            ..Default::default()
        };
        let mut targets = HashMap::new();
        for target in batch.targets {
            let note = &target.note;
            if self.bridges.iter().any(|b| target.bridges.contains(&b.id))
                && !eval.seen.contains(&note.id)
                && note.namespace == self.seed.namespace
                && eval.filter.matches(note)
                && eval
                    .filter
                    .contested
                    .is_none_or(|want| want == note.contested)
                && !note.is_quarantined()
                && !note.below_recall_confidence_floor()
            {
                targets.entry(note.id.clone()).or_insert(target);
            }
        }
        let signals = targets
            .values()
            .map(|t| Signals {
                id: t.note.id.clone(),
                keyword_rank: None,
                vector_distance: None,
                graph_hops: Some(2),
                importance: t.note.importance,
                created_at: t.note.created_at,
                confidence: t.note.confidence,
            })
            .collect();
        let mut ranked = rb_search::rank(signals, eval.weights, eval.now, targets.len());
        for (id, score) in &mut ranked {
            let note = &targets[id].note;
            if note.session_id.is_some() {
                *score *= SESSION_PROVENANCE_SCORE_MULTIPLIER;
            }
            *score *= note.trust_class.score_multiplier();
        }
        ranked.sort_unstable_by(|a, b| {
            b.1.total_cmp(&a.1)
                .then_with(|| a.0.as_uuid().cmp(&b.0.as_uuid()))
        });

        // Evaluate the entire eligible window before redaction; unseen alternatives
        // can veto admission. Scores and spare slots do not resolve ambiguity.
        let assess = eval.trial == GraphTrial::Admit
            && !truncated
            && !ranked.is_empty()
            && eval.query.len() <= 512
            && self.seed.content.len() <= 2048;
        let query = assess.then(|| eval.query.to_lowercase());
        let requested = query
            .as_deref()
            .map(|q| meaningful(q).collect::<Vec<_>>())
            .unwrap_or_default();
        let facet = requested.last().filter(|&&facet| {
            if !requested.iter().any(|w| *w != facet) {
                return false;
            }
            let seed = self.seed.content.to_lowercase();
            let words: Vec<_> = terms(&seed).collect();
            requested.iter().all(|term| words.contains(term))
        });
        let mut chosen = None;
        for (i, (id, score)) in ranked.iter().enumerate() {
            let target = &targets[id];
            let supported = facet.is_some_and(|word| {
                let bridges = self
                    .bridges
                    .iter()
                    .filter(|b| target.bridges.contains(&b.id))
                    .map(|b| b.content.as_str());
                supports(&requested, word, bridges, &target.note.content)
            });
            if supported && chosen.replace(i).is_some() {
                report.ambiguous = true;
            }
            if trace.is_some() {
                report.candidates.push(ExpansionCandidate {
                    id: id.clone(),
                    score: *score,
                    floor: floor(&target.note),
                    graph_hops: 2,
                    supported,
                    served: false,
                    credited: false,
                });
            }
        }
        let selected = chosen.filter(|_| !report.ambiguous);
        if let Some(recorder) = trace {
            if let Some(i) = selected {
                report.candidates[i].served = true;
            }
            recorder.expansion(report);
        }
        let (id, score) = &ranked[selected?];
        let target = targets.remove(id)?;
        let stale_reason = rb_types::staleness_reason(
            &target.note.anchors,
            &target.observations,
            eval.repo_snapshot,
        );
        Some(SearchResult {
            memory: target.note,
            score: *score,
            channels: rb_types::ChannelHits {
                graph: true,
                ..Default::default()
            },
            channel_scores: Some(rb_types::ChannelScores {
                graph: Some(0.5),
                ..Default::default()
            }),
            stale: stale_reason.is_some(),
            stale_reason,
            dependency_review: target.dependency_review,
        })
    }
}

// Supplement the qualification tokenizer: shared prepositions and auxiliaries
// are not independent topics, even if long enough to look like one.
fn meaningful(text: &str) -> impl Iterator<Item = &str> {
    terms(text).filter(|word| {
        !matches!(
            *word,
            "with"
                | "from"
                | "into"
                | "than"
                | "that"
                | "this"
                | "these"
                | "those"
                | "there"
                | "their"
                | "they"
                | "have"
                | "been"
                | "will"
                | "would"
                | "should"
                | "could"
                | "must"
                | "about"
                | "after"
                | "before"
                | "while"
                | "then"
                | "also"
                | "your"
                | "some"
                | "more"
                | "only"
        ) && word.chars().filter(|c| c.is_alphabetic()).nth(3).is_some()
    })
}

// Narrow noun-phrase rule: the final content term is the requested facet.
// Neither the subject nor another query term can substitute for a bridge anchor.
fn supports<'a>(
    requested: &[&str],
    facet: &str,
    mut bridges: impl Iterator<Item = &'a str>,
    target: &str,
) -> bool {
    if target.len() > 2048 {
        return false;
    }
    let target = target.to_lowercase();
    let target: Vec<_> = terms(&target).collect();
    if !target.contains(&facet) {
        return false;
    }
    bridges.any(|bridge| {
        bridge.len() <= 2048
            && meaningful(&bridge.to_lowercase())
                .any(|word| !requested.contains(&word) && target.contains(&word))
    })
}
