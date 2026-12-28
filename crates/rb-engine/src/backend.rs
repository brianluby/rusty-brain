use rb_types::{MemoryId, MemoryNote, MemoryUpdates, Namespace, RecallFilter};

/// Async store-access abstraction the engine is generic over. The daemon
/// implements this on top of the synchronous `rb_store::Store` using a
/// dedicated writer thread plus `spawn_blocking` readers; tests implement it
/// over an in-memory map. The engine never touches a concrete store.
#[async_trait::async_trait]
pub trait MemoryBackend: Send + Sync {
    async fn write(&self, note: MemoryNote, embedding: Option<Vec<f32>>) -> rb_types::Result<()>;
    /// Insert a replacement and supersede its target in one store transaction.
    async fn write_superseding(
        &self,
        note: MemoryNote,
        embedding: Option<Vec<f32>>,
        old: MemoryId,
        allow_curated_supersede: bool,
    ) -> rb_types::Result<()>;
    /// [`MemoryBackend::write`] for a FRESH memory (Vikunja #102): the
    /// backend re-stamps `created_at`/`updated_at` at its write transaction,
    /// because the engine composed the note (and its times) before
    /// enrichment, embedding and the writer queue. Recording-time `as_of`
    /// must never show a memory before it was stored. `write` keeps the
    /// caller's times (fixtures, imports). The default delegates to `write`.
    async fn write_recorded_now(
        &self,
        note: MemoryNote,
        embedding: Option<Vec<f32>>,
    ) -> rb_types::Result<()> {
        self.write(note, embedding).await
    }
    /// [`MemoryBackend::write_superseding`] for a FRESH replacement: one
    /// in-transaction instant stamps the replacement's `created_at` and the
    /// old row's `archived_at`, so as of any second exactly one version is a
    /// member. The default delegates to `write_superseding`.
    async fn write_superseding_recorded_now(
        &self,
        note: MemoryNote,
        embedding: Option<Vec<f32>>,
        old: MemoryId,
        allow_curated_supersede: bool,
    ) -> rb_types::Result<()> {
        self.write_superseding(note, embedding, old, allow_curated_supersede)
            .await
    }
    async fn get(&self, ns: Namespace, id: MemoryId) -> rb_types::Result<Option<MemoryNote>>;
    /// Candidates must satisfy the COMPLETE filter (including contested),
    /// namespace, quarantine and recall-confidence eligibility BEFORE the
    /// channel cutoff. Archived rows are reachable through keyword only.
    async fn keyword(
        &self,
        ns: Namespace,
        query: String,
        limit: usize,
        filter: RecallFilter,
    ) -> rb_types::Result<Vec<MemoryId>>;
    async fn vector(
        &self,
        ns: Namespace,
        embedding: Vec<f32>,
        limit: usize,
        filter: RecallFilter,
    ) -> rb_types::Result<Vec<(MemoryId, f32)>>;
    /// Expand the link graph around `id` up to `depth` hops, returning each
    /// reachable id with its MINIMUM hop distance (1 = direct neighbor; the
    /// anchor is excluded), ordered by hops ascending (W1.5). The hop value
    /// feeds the graph ranking signal, so implementors must preserve it when
    /// filtering (namespace/active checks drop pairs, never renumber them).
    async fn graph(
        &self,
        ns: Namespace,
        id: MemoryId,
        depth: u8,
    ) -> rb_types::Result<Vec<(MemoryId, u8)>>;
    /// Optional bounded extension. Both edges, eligibility and annotations must
    /// be read together at the opening generation, never via two graph calls.
    async fn graph_paths(
        &self,
        _request: rb_types::GraphRequest,
    ) -> rb_types::Result<rb_types::GraphBatch> {
        Err(rb_types::Error::Storage(
            "bounded graph read unavailable".into(),
        ))
    }
    /// List up to `limit` memories matching `filter`, newest first: the
    /// metadata dimensions (the [`RecallFilter::matches`] semantics: types,
    /// tags, importance/confidence ranges, created-at window, sources,
    /// archived state) AND the contested tri-state. Contested must be
    /// resolved INSIDE the bounded query — post-filtering a fetch window
    /// silently drops matches past the window, under-filling `limit` — with
    /// the SAME semantics as [`MemoryBackend::active_contradicts`] (the store
    /// pins the two with a drift test; in-memory impls delegate to their own
    /// `active_contradicts`). An error resolving contested fails the list
    /// (fail-closed). `anchors` IS evaluated here too (all-of, the
    /// [`RecallFilter::matches`] semantics — the SQL store probes
    /// `memory_anchors`, in-memory impls rely on `matches` reading the
    /// note's own anchors).
    async fn list(
        &self,
        ns: Namespace,
        filter: RecallFilter,
        limit: usize,
    ) -> rb_types::Result<Vec<MemoryNote>>;
    /// Apply metadata-only updates. `MemoryEngine::update` rejects content edits
    /// so the vector index cannot drift from stored note content.
    async fn update(
        &self,
        ns: Namespace,
        id: MemoryId,
        updates: MemoryUpdates,
    ) -> rb_types::Result<()>;
    async fn archive(&self, ns: Namespace, id: MemoryId) -> rb_types::Result<()>;
    /// Persist a directed link (write path).
    async fn add_link(&self, link: rb_types::MemoryLink) -> rb_types::Result<()>;
    /// Linker output. Backends without origin metadata preserve it as evidence.
    async fn add_generated_link(&self, link: rb_types::MemoryLink) -> rb_types::Result<()> {
        self.add_link(link).await
    }
    /// Record a usefulness-feedback event for `id` and nudge its trust prior
    /// (W3.7): the explicit usefulness/correctness signal `access_count` is not
    /// (it counts "returned", not "useful"). `principal` is the giver (the
    /// connection's `origin_user`), recorded for the W5c per-author trust
    /// rollup. Returns `id`'s `confidence` after the bounded, clamped nudge. A
    /// missing or out-of-namespace id is `Error::NotFound`.
    async fn record_feedback(
        &self,
        ns: Namespace,
        id: MemoryId,
        kind: rb_types::FeedbackKind,
        principal: Option<String>,
    ) -> rb_types::Result<f32>;
    /// Bump access metadata for `id` (best-effort at call sites). W1.8:
    /// implementations MAY defer the bump — the daemon buffers it in memory
    /// and flushes batches off the read path, so recall/`get` issue zero
    /// writer-thread ops and access stats are eventually consistent.
    async fn record_access(&self, id: MemoryId) -> rb_types::Result<()>;
    /// Bump access metadata for all `ids` (best-effort at call sites; missing
    /// ids silently skipped, duplicates within one call bump once). W1.8: same
    /// deferral contract as [`MemoryBackend::record_access`] — the daemon
    /// buffers and batch-flushes, so this never costs recall a writer op.
    async fn record_accesses(&self, ids: Vec<MemoryId>) -> rb_types::Result<()>;
    /// Batch-fetch `ids` scoped to `ns`, in request order (read path).
    async fn get_many(
        &self,
        ns: Namespace,
        ids: Vec<MemoryId>,
    ) -> rb_types::Result<Vec<MemoryNote>>;
    /// Return the subset of `ids` that have at least one ACTIVE `contradicts`
    /// link (inbound OR outbound) whose far endpoint is active AND where both
    /// endpoints live in namespace `ns` (Feature C, spec §9). Scoping to `ns`
    /// preserves namespace isolation — `memory_links` carries no namespace, so an
    /// out-of-namespace edge must not flag a result `contested`. One batched read
    /// over `memory_links`. Used post-ranking to set `MemoryNote.contested`;
    /// callers treat errors as fail-open (unflagged).
    async fn active_contradicts(
        &self,
        ns: Namespace,
        ids: Vec<MemoryId>,
    ) -> rb_types::Result<std::collections::HashSet<MemoryId>>;
    /// Scan up to `limit` ACTIVE memories (across ALL namespaces) whose stamped
    /// `(embedding_model, embedding_input_version)` differs from the current
    /// `(model, input_version)` pair — the re-embed candidates (read path).
    /// Bounded; deterministic order. Used by the `reembed` batch.
    async fn memories_for_reembed(
        &self,
        model: String,
        input_version: String,
        limit: usize,
    ) -> rb_types::Result<Vec<MemoryNote>>;
    /// Replace `id`'s stored vector and stamp its row with the current
    /// `(model, input_version)` in one transaction (write path, single writer).
    /// `expected_input` must come from the candidate read BEFORE embedding.
    /// Reject changed input fields as `Error::StalePlan`, atomically leaving
    /// both vector and stamp untouched. Missing/archived rows are `NotFound`.
    /// This is the first vector-UPDATE path; `remember` only ever INSERTs.
    async fn update_vector(
        &self,
        id: MemoryId,
        embedding: Vec<f32>,
        model: String,
        input_version: String,
        expected_input: rb_types::EmbeddingInputFingerprint,
    ) -> rb_types::Result<()>;
    /// Optional opening token for ranked reads. Opt in only if every read
    /// uses a current committed view of the same store (no stale transaction
    /// or cached results) and the revision covers all persisted retrieval
    /// inputs, including shared ranking statistics. Unsupported by default.
    async fn recall_revision(&self) -> rb_types::Result<Option<u64>> {
        Ok(None)
    }

    /// Sample the ranked revision and namespace metadata in one closing view.
    /// Missing, busy or failed samples leave the result usable but unverified.
    async fn recall_snapshot(
        &self,
        _ns: Namespace,
    ) -> rb_types::Result<Option<rb_types::CorpusSnapshot>> {
        Ok(None)
    }

    /// Independent namespace-scoped consistency probe for stable context.
    /// Context fails closed without it; this cannot certify ranked reads.
    async fn corpus_snapshot(
        &self,
        _ns: Namespace,
    ) -> rb_types::Result<Option<rb_types::CorpusSnapshot>> {
        Ok(None)
    }

    /// The latest stored observations of the hashed file anchors of `ids`
    /// in `ns`, keyed by memory (openspec `anchor-drift`). Recall uses them
    /// to decide staleness from verified file content. The default is a
    /// backend that stores none, which leaves the commit rule in charge.
    async fn anchor_observations(
        &self,
        _ns: Namespace,
        _ids: Vec<MemoryId>,
    ) -> rb_types::Result<std::collections::HashMap<MemoryId, Vec<rb_types::RecordedObservation>>>
    {
        Ok(std::collections::HashMap::new())
    }

    /// Which of `ids` in `ns` have an unresolved dependency review: they
    /// depend on a memory that was superseded, archived or marked wrong
    /// since they were last reviewed (openspec `dependency-review`). Recall
    /// and context mark them. The default is a backend that tracks none.
    async fn pending_dependency_reviews(
        &self,
        _ns: Namespace,
        _ids: Vec<MemoryId>,
    ) -> rb_types::Result<std::collections::HashSet<MemoryId>> {
        Ok(std::collections::HashSet::new())
    }

    /// The ledger record for an idempotent-write request id (openspec
    /// `idempotent-writes`), if the backend remembers it. The default is a
    /// backend without a ledger: nothing is ever remembered.
    async fn request_record(
        &self,
        _ns: Namespace,
        _request_id: String,
    ) -> rb_types::Result<Option<rb_types::RequestRecord>> {
        Ok(None)
    }

    /// Settle the receipt and compare a decision's expected holder atomically.
    /// Generic supersession cannot enforce this contract on a stale target.
    async fn write_decision(
        &self,
        _note: MemoryNote,
        _embedding: Option<Vec<f32>>,
        _supersedes: Option<MemoryId>,
        _key: rb_types::RequestKey,
    ) -> rb_types::Result<rb_types::KeyedWrite> {
        Err(rb_types::Error::InvalidArgument(
            "this backend does not support guarded decision writes".into(),
        ))
    }

    /// Atomically settle a hook capture or a keyed remember, returning the actual
    /// survivor. Backends without a ledger cannot honor request IDs. Backends
    /// without automatic collapse preserve each unkeyed capture separately.
    async fn write_with_receipt(
        &self,
        note: MemoryNote,
        embedding: Option<Vec<f32>>,
        supersedes: Option<(MemoryId, bool)>,
        key: Option<rb_types::RequestKey>,
    ) -> rb_types::Result<rb_types::KeyedWrite> {
        if key.is_some() {
            return Err(rb_types::Error::InvalidArgument(
                "this backend does not support request ids".to_string(),
            ));
        }
        if let Some((old, allow)) = supersedes {
            self.write_superseding_recorded_now(note, embedding, old, allow)
                .await?;
        } else {
            self.write_recorded_now(note, embedding).await?;
        }
        Ok(rb_types::KeyedWrite::Stored)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use rb_types::{MemoryId, MemoryNote, MemoryType, MemoryUpdates, Namespace};
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// Minimal in-memory backend used to unit-test the engine in isolation.
    /// NOT backed by rb-store; just a HashMap behind a Mutex.
    #[derive(Default)]
    struct MockBackend {
        notes: Mutex<HashMap<MemoryId, MemoryNote>>,
        embeddings: Mutex<HashMap<MemoryId, Vec<f32>>>,
    }

    #[async_trait::async_trait]
    impl MemoryBackend for MockBackend {
        async fn write(
            &self,
            note: MemoryNote,
            embedding: Option<Vec<f32>>,
        ) -> rb_types::Result<()> {
            if let Some(emb) = embedding {
                self.embeddings.lock().unwrap().insert(note.id.clone(), emb);
            }
            self.notes.lock().unwrap().insert(note.id.clone(), note);
            Ok(())
        }
        async fn write_superseding(
            &self,
            note: MemoryNote,
            embedding: Option<Vec<f32>>,
            old: MemoryId,
            allow_curated_supersede: bool,
        ) -> rb_types::Result<()> {
            let mut notes = self.notes.lock().unwrap();
            let old_note = notes
                .get_mut(&old)
                .filter(|old_note| old_note.namespace == note.namespace)
                .ok_or_else(|| rb_types::Error::NotFound(old.clone()))?;
            if old_note.human_curated && !allow_curated_supersede {
                return Err(rb_types::Error::StalePlan(
                    "curated memory requires explicit supersede intent".into(),
                ));
            }
            old_note.archived_at = Some(chrono::Utc::now());
            old_note.updated_at = chrono::Utc::now();
            old_note.superseded_by = Some(note.id.clone());
            if let Some(emb) = embedding {
                self.embeddings.lock().unwrap().insert(note.id.clone(), emb);
            }
            notes.insert(note.id.clone(), note);
            Ok(())
        }
        async fn get(&self, ns: Namespace, id: MemoryId) -> rb_types::Result<Option<MemoryNote>> {
            Ok(self
                .notes
                .lock()
                .unwrap()
                .get(&id)
                .filter(|note| note.namespace == ns)
                .cloned())
        }
        async fn keyword(
            &self,
            ns: Namespace,
            _query: String,
            limit: usize,
            filter: RecallFilter,
        ) -> rb_types::Result<Vec<MemoryId>> {
            // Deterministic order (created_at desc) so keyword_rank is reproducible.
            let mut notes: Vec<MemoryNote> = self
                .notes
                .lock()
                .unwrap()
                .values()
                .filter(|n| n.namespace == ns && filter.matches(n))
                .filter(|n| !n.is_quarantined() && !n.below_recall_confidence_floor())
                .cloned()
                .collect();
            notes.sort_by_key(|n| std::cmp::Reverse(n.created_at));
            if let Some(want) = filter.contested {
                let ids = notes.iter().map(|n| n.id.clone()).collect();
                let contested = self.active_contradicts(ns, ids).await?;
                notes.retain(|n| contested.contains(&n.id) == want);
            }
            Ok(notes.into_iter().take(limit).map(|n| n.id).collect())
        }
        async fn vector(
            &self,
            ns: Namespace,
            _embedding: Vec<f32>,
            limit: usize,
            filter: RecallFilter,
        ) -> rb_types::Result<Vec<(MemoryId, f32)>> {
            let mut pairs: Vec<(MemoryId, MemoryNote)> = self
                .embeddings
                .lock()
                .unwrap()
                .keys()
                .filter_map(|id| {
                    self.notes
                        .lock()
                        .unwrap()
                        .get(id)
                        .cloned()
                        .map(|n| (id.clone(), n))
                })
                .collect();
            pairs.retain(|(_, n)| {
                n.namespace == ns
                    && n.archived_at.is_none()
                    && filter.matches(n)
                    && !n.is_quarantined()
                    && !n.below_recall_confidence_floor()
            });
            if let Some(want) = filter.contested {
                let ids = pairs.iter().map(|(id, _)| id.clone()).collect();
                let contested = self.active_contradicts(ns, ids).await?;
                pairs.retain(|(id, _)| contested.contains(id) == want);
            }
            pairs.sort_by_key(|(_, note)| std::cmp::Reverse(note.created_at));
            Ok(pairs
                .into_iter()
                .take(limit)
                .map(|(id, _)| (id, 0.0))
                .collect())
        }
        async fn graph(
            &self,
            _ns: Namespace,
            _id: MemoryId,
            _depth: u8,
        ) -> rb_types::Result<Vec<(MemoryId, u8)>> {
            Ok(Vec::new())
        }
        async fn list(
            &self,
            ns: Namespace,
            filter: RecallFilter,
            limit: usize,
        ) -> rb_types::Result<Vec<MemoryNote>> {
            let mut v: Vec<MemoryNote> = self
                .notes
                .lock()
                .unwrap()
                .values()
                .filter(|n| filter.matches(n))
                .cloned()
                .collect();
            // Trait contract: contested resolves BEFORE the limit, via this
            // backend's own active_contradicts (single source per backend).
            if let Some(want) = filter.contested {
                let ids: Vec<MemoryId> = v.iter().map(|n| n.id.clone()).collect();
                let contested = self.active_contradicts(ns, ids).await?;
                v.retain(|n| contested.contains(&n.id) == want);
            }
            v.sort_by_key(|n| std::cmp::Reverse(n.created_at));
            v.truncate(limit);
            Ok(v)
        }
        async fn update(
            &self,
            ns: Namespace,
            id: MemoryId,
            updates: MemoryUpdates,
        ) -> rb_types::Result<()> {
            let mut guard = self.notes.lock().unwrap();
            let note = guard
                .get_mut(&id)
                .filter(|note| note.namespace == ns)
                .ok_or_else(|| rb_types::Error::NotFound(id.clone()))?;
            if let Some(c) = updates.content {
                note.content = c;
            }
            if let Some(s) = updates.summary {
                note.summary = s;
            }
            Ok(())
        }
        async fn archive(&self, ns: Namespace, id: MemoryId) -> rb_types::Result<()> {
            let mut guard = self.notes.lock().unwrap();
            let note = guard
                .get_mut(&id)
                .filter(|note| note.namespace == ns)
                .ok_or_else(|| rb_types::Error::NotFound(id.clone()))?;
            note.archived_at = Some(chrono::Utc::now());
            Ok(())
        }
        async fn add_link(&self, link: rb_types::MemoryLink) -> rb_types::Result<()> {
            let mut guard = self.notes.lock().unwrap();
            let note = guard
                .get_mut(&link.source_id)
                .ok_or_else(|| rb_types::Error::NotFound(link.source_id.clone()))?;
            note.links.push(link);
            Ok(())
        }
        async fn record_feedback(
            &self,
            ns: Namespace,
            id: MemoryId,
            kind: rb_types::FeedbackKind,
            _principal: Option<String>,
        ) -> rb_types::Result<f32> {
            let mut guard = self.notes.lock().unwrap();
            let note = guard
                .get_mut(&id)
                .filter(|note| note.namespace == ns)
                .ok_or_else(|| rb_types::Error::NotFound(id.clone()))?;
            note.confidence = (note.confidence + kind.confidence_delta()).clamp(0.0, 1.0);
            Ok(note.confidence)
        }
        async fn record_access(&self, id: MemoryId) -> rb_types::Result<()> {
            let mut guard = self.notes.lock().unwrap();
            if let Some(note) = guard.get_mut(&id) {
                note.access_count += 1;
                note.last_accessed_at = Some(chrono::Utc::now());
            }
            Ok(())
        }
        async fn record_accesses(&self, ids: Vec<MemoryId>) -> rb_types::Result<()> {
            let mut guard = self.notes.lock().unwrap();
            // Trait contract: duplicates within one call bump once (mirrors
            // StoreHandle::buffer_accesses and the store's SQL IN-list dedup).
            let mut seen = std::collections::HashSet::with_capacity(ids.len());
            for id in ids {
                if !seen.insert(id.clone()) {
                    continue;
                }
                if let Some(note) = guard.get_mut(&id) {
                    note.access_count += 1;
                    note.last_accessed_at = Some(chrono::Utc::now());
                }
            }
            Ok(())
        }
        async fn get_many(
            &self,
            ns: Namespace,
            ids: Vec<MemoryId>,
        ) -> rb_types::Result<Vec<MemoryNote>> {
            let guard = self.notes.lock().unwrap();
            Ok(ids
                .iter()
                .filter_map(|id| guard.get(id).filter(|n| n.namespace == ns).cloned())
                .collect())
        }
        async fn active_contradicts(
            &self,
            _ns: Namespace,
            _ids: Vec<MemoryId>,
        ) -> rb_types::Result<std::collections::HashSet<MemoryId>> {
            Ok(std::collections::HashSet::new())
        }
        async fn memories_for_reembed(
            &self,
            model: String,
            input_version: String,
            limit: usize,
        ) -> rb_types::Result<Vec<MemoryNote>> {
            let mut v: Vec<MemoryNote> = self
                .notes
                .lock()
                .unwrap()
                .values()
                .filter(|n| n.archived_at.is_none())
                .filter(|n| {
                    n.embedding_model != model || n.embedding_input_version != input_version
                })
                .cloned()
                .collect();
            v.sort_by_key(|n| std::cmp::Reverse(n.created_at));
            v.truncate(limit);
            Ok(v)
        }
        async fn update_vector(
            &self,
            id: MemoryId,
            embedding: Vec<f32>,
            model: String,
            input_version: String,
            expected_input: rb_types::EmbeddingInputFingerprint,
        ) -> rb_types::Result<()> {
            // Fail closed on a missing id, like SqliteStore::update_vector.
            let mut notes = self.notes.lock().unwrap();
            let note = notes
                .get_mut(&id)
                .filter(|note| note.archived_at.is_none())
                .ok_or_else(|| rb_types::Error::NotFound(id.clone()))?;
            if rb_types::EmbeddingInputFingerprint::from(&*note) != expected_input {
                return Err(rb_types::Error::StalePlan(
                    "embedding inputs changed; retry reembed".into(),
                ));
            }
            self.embeddings
                .lock()
                .unwrap()
                .insert(id.clone(), embedding);
            note.embedding_model = model;
            note.embedding_input_version = input_version;
            Ok(())
        }
    }

    /// A backend that does not override `anchor_observations` stores none:
    /// recall then decides staleness by the commit rule alone.
    #[tokio::test]
    async fn a_backend_without_observation_storage_reports_none() {
        let backend = MockBackend::default();
        let observations = backend
            .anchor_observations(Namespace::Project("p".into()), vec![MemoryId::new()])
            .await
            .unwrap();
        assert!(observations.is_empty());
    }

    /// A backend that does not override `pending_dependency_reviews` tracks
    /// none: recall and context then mark nothing.
    #[tokio::test]
    async fn a_backend_without_dependency_tracking_reports_none() {
        let backend = MockBackend::default();
        let pending = backend
            .pending_dependency_reviews(Namespace::Project("p".into()), vec![MemoryId::new()])
            .await
            .unwrap();
        assert!(pending.is_empty());
    }

    /// Vikunja #102: the default `*_recorded_now` methods forward to `write`
    /// / `write_superseding` unchanged, so a backend without a transaction
    /// clock (in-memory test doubles) keeps the composed note as given.
    #[tokio::test]
    async fn recorded_now_defaults_forward_to_the_plain_writes() {
        let backend = MockBackend::default();
        let mut old = MemoryNote::new(Namespace::Global, "old".into(), MemoryType::Insight, 5);
        old.created_at = chrono::DateTime::from_timestamp(1_782_864_000, 0).unwrap();
        let old_id = old.id.clone();
        backend
            .write_recorded_now(old.clone(), Some(vec![0.1]))
            .await
            .unwrap();
        let stored = backend
            .get(Namespace::Global, old_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.created_at, old.created_at, "forwarded unchanged");
        assert_eq!(backend.embeddings.lock().unwrap()[&old_id], vec![0.1]);

        let new = MemoryNote::new(Namespace::Global, "new".into(), MemoryType::Insight, 5);
        let new_id = new.id.clone();
        backend
            .write_superseding_recorded_now(new, None, old_id.clone(), false)
            .await
            .unwrap();
        let old_now = backend
            .get(Namespace::Global, old_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            old_now.superseded_by,
            Some(new_id.clone()),
            "supersede forwarded"
        );
        assert!(backend
            .get(Namespace::Global, new_id)
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn unkeyed_receipts_preserve_curated_supersession_guards() {
        let backend = MockBackend::default();
        let mut old = MemoryNote::new(Namespace::Global, "original".into(), MemoryType::Insight, 5);
        old.human_curated = true;
        let id = old.id.clone();
        assert_eq!(
            backend
                .write_with_receipt(old, None, None, None)
                .await
                .unwrap(),
            rb_types::KeyedWrite::Stored
        );
        let new = MemoryNote::new(
            Namespace::Global,
            "replacement".into(),
            MemoryType::Insight,
            5,
        );
        let replacement = new.id.clone();
        assert!(matches!(
            backend
                .write_with_receipt(new.clone(), None, Some((id.clone(), false)), None)
                .await,
            Err(rb_types::Error::StalePlan(_))
        ));
        assert!(backend
            .get(Namespace::Global, replacement.clone())
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            backend
                .write_with_receipt(new, None, Some((id.clone(), true)), None)
                .await
                .unwrap(),
            rb_types::KeyedWrite::Stored
        );
        assert_eq!(
            backend
                .get(Namespace::Global, id)
                .await
                .unwrap()
                .unwrap()
                .superseded_by,
            Some(replacement)
        );
    }

    #[tokio::test]
    async fn mock_backend_round_trips_write_and_get() {
        let backend = MockBackend::default();
        let note = MemoryNote::new(
            Namespace::Global,
            "hello world".to_string(),
            MemoryType::Insight,
            5,
        );
        let id = note.id.clone();
        backend
            .write(note.clone(), Some(vec![0.1, 0.2, 0.3]))
            .await
            .unwrap();
        let got = backend.get(Namespace::Global, id).await.unwrap().unwrap();
        assert_eq!(got.content, "hello world");
    }

    #[tokio::test]
    async fn mock_backend_archive_sets_archived_at() {
        let backend = MockBackend::default();
        let note = MemoryNote::new(Namespace::Global, "x".to_string(), MemoryType::Reference, 3);
        let id = note.id.clone();
        backend.write(note, None).await.unwrap();
        backend
            .archive(Namespace::Global, id.clone())
            .await
            .unwrap();
        assert!(backend
            .get(Namespace::Global, id)
            .await
            .unwrap()
            .unwrap()
            .archived_at
            .is_some());
    }

    #[tokio::test]
    async fn mock_backend_supports_links_access_and_batch_fetch() {
        let backend = MockBackend::default();
        let ns = Namespace::Global;
        let a = MemoryNote::new(ns.clone(), "a".to_string(), MemoryType::Insight, 5);
        let b = MemoryNote::new(ns.clone(), "b".to_string(), MemoryType::Insight, 5);
        let (aid, bid) = (a.id.clone(), b.id.clone());
        backend.write(a, None).await.unwrap();
        backend.write(b, None).await.unwrap();

        // add_link is accepted (stored on the source note).
        backend
            .add_link(rb_types::MemoryLink {
                source_id: aid.clone(),
                target_id: bid.clone(),
                link_type: rb_types::LinkType::References,
                strength: 0.7,
                reason: "similar".to_string(),
                created_at: chrono::Utc::now(),
            })
            .await
            .unwrap();

        // record_access bumps the count.
        backend.record_access(aid.clone()).await.unwrap();
        let got = backend.get(ns.clone(), aid.clone()).await.unwrap().unwrap();
        assert_eq!(got.access_count, 1);
        assert_eq!(got.links.len(), 1);

        // get_many returns ns-scoped notes in request order.
        let many = backend
            .get_many(ns, vec![bid.clone(), aid.clone()])
            .await
            .unwrap();
        let ids: Vec<rb_types::MemoryId> = many.iter().map(|n| n.id.clone()).collect();
        assert_eq!(ids, vec![bid, aid]);
    }

    #[tokio::test]
    async fn mock_backend_record_accesses_duplicate_ids_bump_once() {
        // Trait contract (`record_accesses` doc): duplicates within one call
        // bump once. Mirrors store.rs's record_accesses_duplicate_ids_bump_once.
        let backend = MockBackend::default();
        let note = MemoryNote::new(Namespace::Global, "dup".to_string(), MemoryType::Insight, 5);
        let id = note.id.clone();
        backend.write(note, None).await.unwrap();
        backend
            .record_accesses(vec![id.clone(), id.clone()])
            .await
            .unwrap();
        let got = backend.get(Namespace::Global, id).await.unwrap().unwrap();
        assert_eq!(
            got.access_count, 1,
            "duplicate ids in one call must not double-bump"
        );
    }
}
