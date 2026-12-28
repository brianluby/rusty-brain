//! A `MemoryBackend` bridge over an in-memory `SqliteStore` for the harness.
//!
//! The production daemon bridges the synchronous `rb_store::Store` to the async
//! `MemoryBackend` with a dedicated writer thread + read pool. The eval harness
//! is single-threaded and offline, so it instead guards one `SqliteStore` behind
//! a `Mutex` and runs every store call inline. The *semantics* (namespace
//! scoping, active-only graph expansion) mirror the daemon's `StoreHandle`
//! exactly, so recall behaves as it does in production — only the concurrency
//! plumbing is simplified.
//!
//! This is the real FTS + sqlite-vec + graph path (not a mock map), so the
//! fixtures genuinely exercise keyword, vector, and graph retrieval.

use rb_engine::MemoryBackend;
use rb_store::{SqliteStore, Store};
use rb_types::{MemoryId, MemoryLink, MemoryNote, MemoryUpdates, Namespace};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// In-memory store wrapped for the engine. Single-threaded by construction.
pub struct SqliteBackend {
    store: Mutex<SqliteStore>,
    calls: AtomicUsize,
    credits: AtomicUsize,
}

impl SqliteBackend {
    /// Disposable on-disk eval store. Never use a production database here.
    pub fn on_disk(path: &std::path::Path, dim: usize, model: &str) -> rb_types::Result<Self> {
        Ok(Self {
            store: Mutex::new(SqliteStore::open_with_model(path, dim, model)?),
            calls: AtomicUsize::new(0),
            credits: AtomicUsize::new(0),
        })
    }

    /// Flush the seed database before closing and copying it per probe.
    pub fn checkpoint_for_eval(&self) -> rb_types::Result<()> {
        self.lock()?.checkpoint_truncate()
    }

    /// Build an ephemeral in-memory store with the given embedding dimension.
    pub fn in_memory(dim: usize) -> rb_types::Result<Self> {
        let store = SqliteStore::open_in_memory(dim)?;
        Ok(Self {
            store: Mutex::new(store),
            calls: AtomicUsize::new(0),
            credits: AtomicUsize::new(0),
        })
    }

    /// Logical main-database bytes, not RSS or an on-disk/WAL measurement.
    pub fn logical_size_bytes(&self) -> rb_types::Result<u64> {
        self.lock()?.logical_size_bytes()
    }

    // Each bridge operation acquires the store once. Count attempted operations
    // (including optional audit probes), not SQL statements inside an operation.
    pub(crate) fn operation_counts(&self) -> (usize, usize) {
        (
            self.calls.load(Ordering::Relaxed),
            self.credits.load(Ordering::Relaxed),
        )
    }

    fn lock(&self) -> rb_types::Result<std::sync::MutexGuard<'_, SqliteStore>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.store
            .lock()
            .map_err(|_| rb_types::Error::Storage("rb-eval store mutex poisoned".into()))
    }

    /// Test-harness helper: stamp a memory's `confidence` directly in the store.
    ///
    /// `engine.remember` does not expose a confidence input (it defaults to full
    /// trust), but the confidence DAMPENER is what Feature C's "poison" scenario
    /// exercises. This lets a fixture author a low-confidence wrong memory so the
    /// harness can prove it ranks below an equal-match high-confidence one. Only
    /// used by the offline harness; never on the shipped path.
    pub fn set_confidence(&self, id: &MemoryId, confidence: f32) -> rb_types::Result<()> {
        let store = self.lock()?;
        let namespace = store
            .get_memory(id)?
            .map(|note| note.namespace)
            .unwrap_or(Namespace::Global);
        store.set_confidence(&namespace, id, confidence).map(|_| ())
    }

    /// Prepare an archived fixture row through the store primitive production uses.
    pub fn archive_for_eval(&self, id: &MemoryId) -> rb_types::Result<()> {
        let store = self.lock()?;
        store.archive_memory(id)
    }

    /// Prepare a superseded fixture row atomically through the production store.
    pub fn supersede_for_eval(&self, old: &MemoryId, new: &MemoryId) -> rb_types::Result<()> {
        let store = self.lock()?;
        store.supersede(old, new)
    }

    /// Explicit read-only decision history, with the same production store primitive.
    pub fn history_for_eval(
        &self,
        ns: &Namespace,
        id: &MemoryId,
    ) -> rb_types::Result<rb_types::MemoryHistory> {
        self.lock()?.memory_history(ns, id, 10, 20, 20)
    }
}

#[async_trait::async_trait]
impl MemoryBackend for SqliteBackend {
    async fn recall_revision(&self) -> rb_types::Result<Option<u64>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let Ok(store) = self.store.try_lock() else {
            return Ok(None);
        };
        store.recall_revision().map(Some)
    }

    async fn recall_snapshot(
        &self,
        ns: Namespace,
    ) -> rb_types::Result<Option<rb_types::CorpusSnapshot>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let Ok(store) = self.store.try_lock() else {
            return Ok(None);
        };
        store.recall_snapshot(&ns).map(Some)
    }

    async fn anchor_observations(
        &self,
        ns: Namespace,
        ids: Vec<MemoryId>,
    ) -> rb_types::Result<std::collections::HashMap<MemoryId, Vec<rb_types::RecordedObservation>>>
    {
        self.lock()?.anchor_observations_many(&ns, &ids)
    }

    async fn pending_dependency_reviews(
        &self,
        ns: Namespace,
        ids: Vec<MemoryId>,
    ) -> rb_types::Result<std::collections::HashSet<MemoryId>> {
        self.lock()?.pending_dependency_reviews(&ns, &ids)
    }

    async fn corpus_snapshot(
        &self,
        ns: Namespace,
    ) -> rb_types::Result<Option<rb_types::CorpusSnapshot>> {
        self.lock()?.corpus_snapshot(&ns).map(Some)
    }

    async fn write(&self, note: MemoryNote, embedding: Option<Vec<f32>>) -> rb_types::Result<()> {
        let store = self.lock()?;
        store.insert_memory(&note, embedding.as_deref())
    }

    async fn write_superseding(
        &self,
        note: MemoryNote,
        embedding: Option<Vec<f32>>,
        old: MemoryId,
        allow_curated_supersede: bool,
    ) -> rb_types::Result<()> {
        self.lock()?.insert_superseding_memory(
            &note,
            embedding.as_deref(),
            &old,
            allow_curated_supersede,
        )?;
        Ok(())
    }

    async fn get(&self, ns: Namespace, id: MemoryId) -> rb_types::Result<Option<MemoryNote>> {
        let store = self.lock()?;
        Ok(store.get_memory(&id)?.filter(|note| note.namespace == ns))
    }

    async fn keyword(
        &self,
        ns: Namespace,
        query: String,
        limit: usize,
        filter: rb_types::RecallFilter,
    ) -> rb_types::Result<Vec<MemoryId>> {
        let store = self.lock()?;
        store.keyword_search_filtered(&ns, &query, limit, &filter)
    }

    async fn vector(
        &self,
        ns: Namespace,
        embedding: Vec<f32>,
        limit: usize,
        filter: rb_types::RecallFilter,
    ) -> rb_types::Result<Vec<(MemoryId, f32)>> {
        let store = self.lock()?;
        store.vector_search_filtered(&ns, &embedding, limit, &filter)
    }

    async fn graph_paths(
        &self,
        request: rb_types::GraphRequest,
    ) -> rb_types::Result<rb_types::GraphBatch> {
        self.lock()?.graph_paths(&request)
    }

    async fn graph(
        &self,
        ns: Namespace,
        id: MemoryId,
        depth: u8,
    ) -> rb_types::Result<Vec<(MemoryId, u8)>> {
        let store = self.lock()?;
        // Mirror StoreHandle::graph: anchor must be active + in namespace; each
        // neighbor is re-checked for namespace + active status, preserving its
        // real minimum hop distance (W1.5) through the filter.
        let Some(anchor) = store.get_memory(&id)? else {
            return Ok(Vec::new());
        };
        if anchor.namespace != ns || anchor.archived_at.is_some() {
            return Ok(Vec::new());
        }
        let pairs = store.graph_neighbors(&id, depth)?;
        let mut filtered = Vec::with_capacity(pairs.len());
        for (graph_id, hops) in pairs {
            let Some(note) = store.get_memory(&graph_id)? else {
                continue;
            };
            if note.namespace == ns && note.archived_at.is_none() {
                filtered.push((graph_id, hops));
            }
        }
        Ok(filtered)
    }

    async fn list(
        &self,
        ns: Namespace,
        filter: rb_types::RecallFilter,
        limit: usize,
    ) -> rb_types::Result<Vec<MemoryNote>> {
        let store = self.lock()?;
        store.list_filtered(&ns, &filter, limit)
    }

    async fn update(
        &self,
        ns: Namespace,
        id: MemoryId,
        updates: MemoryUpdates,
    ) -> rb_types::Result<()> {
        let store = self.lock()?;
        // Namespace-scope the update like the daemon does.
        match store.get_memory(&id)? {
            Some(note) if note.namespace == ns => store.update_memory(&id, &updates),
            _ => Err(rb_types::Error::NotFound(id)),
        }
    }

    async fn archive(&self, ns: Namespace, id: MemoryId) -> rb_types::Result<()> {
        let store = self.lock()?;
        match store.get_memory(&id)? {
            Some(note) if note.namespace == ns => store.archive_memory(&id),
            _ => Err(rb_types::Error::NotFound(id)),
        }
    }

    async fn add_link(&self, link: MemoryLink) -> rb_types::Result<()> {
        let store = self.lock()?;
        store.add_link(&link)
    }

    async fn add_generated_link(&self, link: MemoryLink) -> rb_types::Result<()> {
        self.lock()?.add_generated_link(&link)
    }

    async fn record_access(&self, id: MemoryId) -> rb_types::Result<()> {
        let store = self.lock()?;
        store.record_access(&id)?;
        self.credits.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    async fn record_feedback(
        &self,
        ns: Namespace,
        id: MemoryId,
        kind: rb_types::FeedbackKind,
        principal: Option<String>,
    ) -> rb_types::Result<f32> {
        let store = self.lock()?;
        // Namespace-scope like the daemon does before delegating to the store.
        match store.get_memory(&id)? {
            Some(note) if note.namespace == ns => {
                store.record_feedback(&id, kind, principal.as_deref())
            }
            _ => Err(rb_types::Error::NotFound(id)),
        }
    }

    async fn record_accesses(&self, ids: Vec<MemoryId>) -> rb_types::Result<()> {
        let store = self.lock()?;
        store.record_accesses(&ids)?;
        self.credits.fetch_add(ids.len(), Ordering::Relaxed);
        Ok(())
    }

    async fn get_many(
        &self,
        ns: Namespace,
        ids: Vec<MemoryId>,
    ) -> rb_types::Result<Vec<MemoryNote>> {
        let store = self.lock()?;
        store.get_many(&ns, &ids)
    }

    async fn active_contradicts(
        &self,
        ns: Namespace,
        ids: Vec<MemoryId>,
    ) -> rb_types::Result<std::collections::HashSet<MemoryId>> {
        let store = self.lock()?;
        store.active_contradicts(&ns, &ids)
    }

    async fn memories_for_reembed(
        &self,
        model: String,
        input_version: String,
        limit: usize,
    ) -> rb_types::Result<Vec<MemoryNote>> {
        let store = self.lock()?;
        store.memories_for_reembed(&model, &input_version, limit)
    }

    async fn update_vector(
        &self,
        id: MemoryId,
        embedding: Vec<f32>,
        model: String,
        input_version: String,
        expected_input: rb_types::EmbeddingInputFingerprint,
    ) -> rb_types::Result<()> {
        let store = self.lock()?;
        store.update_vector(&id, &embedding, &model, &input_version, expected_input)
    }
}

/// The memory type used by all eval fixtures' namespace and the dim used by the
/// deterministic provider. Centralized so the runner and tests agree.
pub const EVAL_DIM: usize = 32;

/// Stable namespace for the whole eval corpus (single project scope).
pub fn eval_namespace() -> Namespace {
    Namespace::Project("rb-eval".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn graph_trials_never_attribute_a_broken_path_to_a_direct_or_hidden_hit(
    ) -> anyhow::Result<()> {
        use rb_engine::{GraphTrial, MemoryEngine};
        use rb_types::{LinkType, MemoryType};
        let now = "2026-01-01T00:00:00Z".parse()?;
        for edge in 0..2 {
            for fault in [
                "missing",
                "reversed",
                "generated",
                "legacy",
                "provenance",
                "supersedes",
            ] {
                let engine = MemoryEngine::new(
                    SqliteBackend::in_memory(EVAL_DIM)?,
                    rb_embed::DeterministicProvider::new(EVAL_DIM),
                    eval_namespace(),
                )
                .with_graph_trial(GraphTrial::Admit)
                .with_fixed_now(now);
                let db = engine.backend();
                let mut ids = Vec::new();
                for text in [
                    "Cache eviction cache eviction",
                    "Incident triage",
                    "Incident resolution",
                    "Cache eviction response",
                ] {
                    let mut note =
                        MemoryNote::new(eval_namespace(), text.into(), MemoryType::Insight, 7);
                    note.created_at = now;
                    ids.push(note.id.clone());
                    db.write(note, None).await?;
                }
                for (i, target) in [(0, 1), (1, 2), (1, 3)] {
                    let change = if edge == i { fault } else { "intact" };
                    if change == "missing" {
                        continue;
                    }
                    let (from, to) = if change == "reversed" {
                        (target, i)
                    } else {
                        (i, target)
                    };
                    let link = MemoryLink {
                        source_id: ids[from].clone(),
                        target_id: ids[to].clone(),
                        strength: 1.0,
                        created_at: now,
                        link_type: match change {
                            "provenance" => LinkType::DerivedFrom,
                            "supersedes" => LinkType::Supersedes,
                            _ => LinkType::References,
                        },
                        reason: if matches!(change, "generated" | "legacy") {
                            "similar"
                        } else {
                            "investigation"
                        }
                        .into(),
                    };
                    if change == "generated" {
                        db.add_generated_link(link).await?;
                    } else {
                        db.add_link(link).await?;
                    }
                }
                let (out, trace) = engine
                    .recall_traced("cache eviction", 5, &Default::default(), &ids)
                    .await?;
                assert_eq!(trace.graph_seed.as_ref(), Some(&ids[0]));
                assert!(out.snapshot.is_some());
                assert!(
                    trace
                        .expansion
                        .is_none_or(|e| !e.failed && e.candidates.is_empty()),
                    "edge {edge}: {fault}"
                );
                assert!(out
                    .results
                    .iter()
                    .any(|r| r.memory.id == ids[3] && r.channels.fts && !r.channels.graph));
                assert!(!out.results.iter().any(|r| r.memory.id == ids[2]));
                assert_eq!(
                    db.get(eval_namespace(), ids[2].clone())
                        .await?
                        .unwrap()
                        .access_count,
                    0
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn recall_audit_omits_busy_samples_and_recovers_after_release() {
        let backend = std::sync::Arc::new(SqliteBackend::in_memory(EVAL_DIM).unwrap());
        let revision = backend.recall_revision().await.unwrap().unwrap();
        let writer = backend.clone();
        let (locked, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let task = tokio::task::spawn_blocking(move || {
            let _guard = writer.lock().unwrap();
            locked.send(()).unwrap();
            wait.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        });
        ready.await.unwrap();
        assert!(backend.recall_revision().await.unwrap().is_none());
        assert!(backend
            .recall_snapshot(eval_namespace())
            .await
            .unwrap()
            .is_none());
        release.send(()).unwrap();
        task.await.unwrap();
        let snapshot = backend
            .recall_snapshot(eval_namespace())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.generation, revision);
    }
}
