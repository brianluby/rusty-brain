//! In-process only. No wire or persistence representation.
use crate::{MemoryId, MemoryNote, Namespace, RecallFilter, RecordedObservation};

#[derive(Debug, Clone)]
pub struct GraphRequest {
    pub namespace: Namespace,
    /// Must match the revision in the read transaction containing both edges.
    pub generation: u64,
    pub seed: MemoryId,
    /// In served order, not link insertion order.
    pub bridges: Vec<MemoryId>,
    /// Includes unserved channel candidates: no second chance at a shorter path.
    pub seen: Vec<MemoryId>,
    pub filter: RecallFilter,
}

#[derive(Debug, Default, Clone)]
pub struct GraphBatch {
    pub targets: Vec<GraphTarget>,
    /// References inside the ranking windows, not total SQLite work.
    pub examined: usize,
    /// SQLite VM instructions for the edge windows only, not a row count.
    pub vm_steps: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct GraphTarget {
    /// All eligible routes to this endpoint, in served bridge order.
    pub bridges: Vec<MemoryId>,
    /// Scoped and contested-annotated, without outgoing edges.
    pub note: MemoryNote,
    pub observations: Vec<RecordedObservation>,
    pub dependency_review: bool,
}
