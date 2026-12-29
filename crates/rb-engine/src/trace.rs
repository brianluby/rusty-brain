//! Development replay only. Never retain notes, queries, vectors or unknown IDs.

use crate::qualification::Assessment;
use rb_types::MemoryId;
use serde::Serialize;
use std::collections::HashMap;

#[derive(Clone, Debug, Default, Serialize)]
pub struct RecallTrace {
    pub linear_executed: bool,
    pub limit: usize,
    pub candidate_limit: usize,
    pub graph_seed: Option<MemoryId>,
    pub requested_depth: Option<u8>,
    /// Independent union size before hydration and trace redaction.
    pub discovered_count: usize,
    /// Distinct retrieved IDs outside the development fixture allowlist.
    pub excluded_count: usize,
    /// Empty-channel reason probe; its hits are not retrieval candidates.
    pub filter_excluded_direct: bool,
    pub withheld: bool,
    /// Separate from the original channel union. Absent when no read ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expansion: Option<ExpansionTrace>,
    /// First-seen order. An absent fixture ID was not retrieved.
    pub candidates: Vec<CandidateTrace>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ExpansionTrace {
    pub examined: usize,
    pub vm_steps: usize,
    pub truncated: bool,
    /// Multiple independently supported endpoints; none can be admitted.
    pub ambiguous: bool,
    pub failed: bool,
    pub excluded_count: usize,
    pub candidates: Vec<ExpansionCandidate>,
}

/// Only graph-only, previously unseen endpoints can enter this trace.
#[derive(Clone, Debug, Serialize)]
pub struct ExpansionCandidate {
    pub id: MemoryId,
    pub score: f32,
    pub floor: f32,
    pub graph_hops: u8,
    /// Content support, before the ambiguity veto. Discovery and truncated
    /// windows do not evaluate support and report false.
    pub supported: bool,
    pub served: bool,
    pub credited: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    NotHydrated,
    OutOfScope,
    Filtered,
    Quarantined,
    LowConfidence,
    ContestedFilter,
    Unsupported,
    BelowFloor,
    SlotExhausted,
    Withheld,
    Served,
}

/// Ranks and slots are zero-based. None means that stage was not observed.
#[derive(Clone, Debug, Serialize)]
pub struct CandidateTrace {
    pub id: MemoryId,
    pub keyword_rank: Option<usize>,
    pub vector_rank: Option<usize>,
    pub vector_distance: Option<f32>,
    pub graph_hops: Option<u8>,
    pub score: Option<rb_search::LinearScore>,
    pub raw_rank: Option<usize>,
    pub session_multiplier: Option<f32>,
    pub trust_multiplier: Option<f32>,
    pub adjusted: Option<f32>,
    pub rank: Option<usize>,
    /// Linear trials assess the entire eligible pool, even beyond the last slot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assessment: Option<Assessment>,
    pub floor: Option<f32>,
    pub bar: Option<f32>,
    pub slot: Option<usize>,
    /// The backend accepted the access batch, not proof of durable persistence.
    pub credited: bool,
    pub disposition: Disposition,
}

/// Keep the index separate from the report so even Debug output cannot
/// disclose the requested-but-unobserved portion of the fixture.
pub(crate) struct Recorder<'a> {
    pub report: RecallTrace,
    index: HashMap<&'a MemoryId, Option<usize>>,
}

impl<'a> Recorder<'a> {
    pub fn new(allowed: &'a [MemoryId], limit: usize) -> Self {
        Self {
            report: RecallTrace {
                limit,
                ..Default::default()
            },
            index: allowed.iter().map(|id| (id, None)).collect(),
        }
    }

    pub fn graph_request(&mut self, seed: &MemoryId, depth: u8) {
        self.report.requested_depth = Some(depth);
        if self.index.contains_key(seed) {
            self.report.graph_seed = Some(seed.clone());
        }
    }

    pub fn expansion(&mut self, mut expansion: ExpansionTrace) {
        let count = expansion.candidates.len();
        expansion
            .candidates
            .retain(|c| self.index.contains_key(&c.id));
        expansion.excluded_count = count - expansion.candidates.len();
        self.report.expansion = Some(expansion);
    }

    pub fn candidate(&mut self, id: &MemoryId) -> Option<&mut CandidateTrace> {
        let i = (*self.index.get(id)?)?;
        self.report.candidates.get_mut(i)
    }

    pub fn discover(
        &mut self,
        order: &[MemoryId],
        keyword: &[MemoryId],
        vector: &[(MemoryId, f32)],
        graph: &[(MemoryId, u8)],
    ) {
        self.report.discovered_count = order.len();
        for id in order {
            let Some(index) = self.index.get_mut(id) else {
                self.report.excluded_count += 1;
                continue;
            };
            *index = Some(self.report.candidates.len());
            self.report.candidates.push(CandidateTrace {
                id: id.clone(),
                keyword_rank: None,
                vector_rank: None,
                vector_distance: None,
                graph_hops: None,
                score: None,
                raw_rank: None,
                session_multiplier: None,
                trust_multiplier: None,
                adjusted: None,
                rank: None,
                assessment: None,
                floor: None,
                bar: None,
                slot: None,
                credited: false,
                disposition: Disposition::NotHydrated,
            });
        }
        for (rank, id) in keyword.iter().enumerate() {
            if let Some(c) = self.candidate(id) {
                c.keyword_rank.get_or_insert(rank);
            }
        }
        for (rank, (id, distance)) in vector.iter().enumerate() {
            if let Some(c) = self.candidate(id) {
                c.vector_rank.get_or_insert(rank);
                c.vector_distance = Some(c.vector_distance.map_or(*distance, |d| d.min(*distance)));
            }
        }
        for (id, hops) in graph {
            if let Some(c) = self.candidate(id) {
                c.graph_hops = Some(c.graph_hops.map_or(*hops, |h| h.min(*hops)));
            }
        }
    }

    pub fn ranked(&mut self, ranked: &[(MemoryId, f32)]) {
        for (rank, (id, score)) in ranked.iter().enumerate() {
            if let Some(c) = self.candidate(id) {
                c.adjusted = Some(*score);
                c.rank = Some(rank);
                // Only examined or unsupported rows override this terminal state.
                c.disposition = Disposition::SlotExhausted;
            }
        }
    }
}
