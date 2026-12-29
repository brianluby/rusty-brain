//! `rb-types` — pure domain vocabulary for rusty-brain.
//!
//! Leaf crate: no dependencies on other workspace crates. Defines the shared
//! types (`MemoryNote`, `MemoryId`, `Namespace`, `MemoryType`, `LinkType`,
//! `MemoryLink`, `SearchQuery`, `SearchResult`, `MemoryUpdates`, `Error`) used
//! across the engine, store, daemon, and binary.

mod abstention;
mod anchor;
mod anchor_observation;
mod as_of;
mod change;
mod decision;
mod embedding;
mod error;
mod feedback_kind;
mod graph;
mod history;
mod job;
mod link;
mod link_type;
mod memory;
mod memory_id;
mod memory_type;
mod namespace;
mod query;
mod request;
mod retention;
mod review;
mod staleness;
mod stats;
mod trust_class;
mod validate;
mod write_gate;

pub use abstention::{AbstainReason, CorpusSnapshot};
pub use anchor::{
    is_content_hash, kind_str as anchor_kind_str, normalize_anchor_value, parse_file_filter,
    parse_kind as parse_anchor_kind, MemoryAnchor,
};
pub use anchor_observation::{
    content_hash, range_text_hash, range_text_survives, AnchorObservation, AnchorStatus,
    HashedAnchor, ObservedRepoState, RecordedObservation, ANCHOR_HASH_MAX_BYTES,
    ANCHOR_OBSERVATION_BATCH_MAX, RANGE_SCAN_MAX_BYTES,
};
pub use as_of::{
    member_as_of, AsOfCursor, AsOfPage, MetadataBasis, TemporalBasis, TimePrecision, AS_OF_NOTES,
};
pub use change::{ChangeKind, MemoryChanged};
pub use decision::{
    Decision, DecisionCurrent, DecisionDependent, DecisionEvent, DecisionHolder, DecisionImpact,
    DecisionObservation, DecisionStatus, DecisionWrite, DECISION_DEFAULT_LIMIT, DECISION_MAX_LIMIT,
};
pub use embedding::EmbeddingInputFingerprint;
pub use error::{Error, Result};
pub use feedback_kind::FeedbackKind;
pub use graph::{GraphBatch, GraphRequest, GraphTarget};
pub use history::{HistoryEdge, HistoryEntry, HistoryEvidence, HistorySourceStatus, MemoryHistory};
pub use job::JobKind;
pub use link::{MemoryLink, SIMILARITY_LINK_MAX_COSINE_DISTANCE};
pub use link_type::LinkType;
pub use memory::{MemoryNote, RECALL_CONFIDENCE_FLOOR, RECALL_MIN_ELIGIBLE_CONFIDENCE};
pub use memory_id::MemoryId;
pub use memory_type::MemoryType;
pub use namespace::Namespace;
pub use query::{
    AnchorFilter, AnchorKind, ChannelHits, ChannelScores, ContextEntry, MemoryState, MemoryUpdates,
    ProjectContext, RecallFilter, SearchQuery, SearchResult,
};
pub use request::{
    derived_request_id, validate_request_id, KeyedWrite, RequestKey, RequestRecord,
    REQUEST_ID_MAX_LEN, REQUEST_ID_RETENTION_SECS,
};
pub use retention::{
    ForgetCandidate, ForgetMode, ForgetOutcome, ForgetPlan, ForgetRule, RetentionPolicy,
    WalCheckpointOutcome, DEFAULT_BATCH_LIMIT, DEFAULT_IMPORTANCE_FLOOR, MAX_BATCH_LIMIT,
};
pub use review::{
    review_item_key, DependencyEvent, DependencyEventKind, MemberConfidence, PlannedResolution,
    ReviewAction, ReviewItem, ReviewMember, ReviewOutcome, ReviewPlan, ReviewPolicy, ReviewReason,
    ReviewResolution, ReviewTotals, REVIEW_DEFAULT_LIMIT, REVIEW_DEFAULT_SNOOZE_DAYS,
    REVIEW_DEFAULT_THRESHOLD, REVIEW_DEMOTE_STEP, REVIEW_DEPENDENCY_SUMMARY_CHARS,
    REVIEW_KEEP_BUMP, REVIEW_LOW_CONFIDENCE_BOUND, REVIEW_MAX_DEPENDENCY_EVENTS, REVIEW_MAX_LIMIT,
    REVIEW_MAX_SNOOZE_DAYS, REVIEW_MEMBER_SUMMARY_CHARS, REVIEW_MIN_THRESHOLD, REVIEW_STALE_DAYS,
};
pub use staleness::{evaluate_staleness, staleness_reason, RepoSnapshot, StaleReason};
pub use stats::{
    FeedbackTotals, GrowthBucket, MemoryStats, ProjectCoverage, ProjectReadiness, TopRecalled,
};
pub use trust_class::{derive_trust_class, CaptureEvidence, TrustClass};
pub use validate::{normalize_choice_key, validate_confidence, validate_importance};

pub use write_gate::{
    validate_write, WriteChannel, WriteGateConfig, WriteGatePolicy, WriteRejection,
    DEFAULT_MAX_CONTENT_BYTES, DEFAULT_MAX_CONTEXT_BYTES,
};
