//! `rb_engine`: single-request memory orchestration (policy only).
//!
//! Generic over a [`MemoryBackend`] (store access) and an
//! [`rb_embed::EmbeddingProvider`]. Semantic link generation is handled by the
//! built-in `SimilarityLinker`. LLM enrichment is opt-in and OpenAI-compatible
//! (activated via `RB_ENRICH_BASE_URL` + `RB_ENRICH_MODEL` in `rb-enrich`).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod backend;
mod embed_input;
mod engine;
mod enrich;
mod enricher;
mod linker;
#[cfg(feature = "eval-trace")]
mod qualification;
mod repo_state;
#[cfg(test)]
mod test_support;
#[cfg(feature = "eval-trace")]
mod trace;

pub use backend::MemoryBackend;
pub use embed_input::{embedding_input, EMBEDDING_INPUT_VERSION};
#[cfg(feature = "eval-trace")]
pub use engine::{GraphTrial, RecallOutcome};
pub use engine::{MemoryEngine, Provenance, RememberInput};
pub use enricher::{Enricher, Enrichment};
pub use linker::{Linker, SimilarityLinker};
#[cfg(feature = "eval-trace")]
pub use qualification::{Assessment, Qualification, Support};
pub use repo_state::{FixedRepoState, RepoStateProvider};
#[cfg(feature = "eval-trace")]
pub use trace::{CandidateTrace, Disposition, ExpansionCandidate, ExpansionTrace, RecallTrace};
// Re-exported so the daemon can plumb the configured fusion strategy (W2.2)
// into `MemoryEngine::with_fusion_mode` without a direct rb-search dependency.
pub use rb_search::FusionMode;
