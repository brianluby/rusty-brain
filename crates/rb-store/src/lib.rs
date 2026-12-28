//! `rb-store`: SQLite + sqlite-vec storage engine for rusty-brain.
//!
//! One database file holds memories, FTS index, vectors and links so that a
//! `remember` is a single transaction (no dual-DB desync). The embedding
//! dimension is a single configured value, enforced fail-closed at `open`.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod error;
mod migrations;
mod store;

pub use migrations::run_migrations;
pub use store::{
    read_meta_embedding_model, AccessBump, ConsolidationCandidate, DuplicateIntent,
    DuplicateSupersede, LinkRow, NamespaceRenameOutcome, OplogReplayPage, ProjectSnapshot,
    RecalRow, RetentionSweepEffects, ReviewQueueParams, ScrubOutcome, SqliteStore, Store,
    StoredObservation,
};
pub use store::{RecoverySnapshot, SnapshotReader};
