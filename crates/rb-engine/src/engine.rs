use crate::backend::MemoryBackend;
use crate::enrich::{default_summary, derive_keywords};
use crate::enricher::Enricher;
use crate::linker::{Linker, SimilarityLinker};
#[cfg(feature = "eval-trace")]
use crate::qualification::{assess, Assessment, Qualification};
#[cfg(feature = "eval-trace")]
use crate::trace::{Disposition, RecallTrace, Recorder};
use rb_embed::{EmbedKind, EmbeddingProvider};
use rb_search::{FusionMode, RrfConfig, Weights};
use rb_types::{MemoryId, MemoryNote, MemoryType, Namespace};
use std::sync::Arc;

#[cfg(feature = "eval-trace")]
mod graph;
#[cfg(feature = "eval-trace")]
pub use graph::GraphTrial;

/// Transcript/session provenance is weaker evidence than a durable memory.
///
/// This is a source-quality ranking prior, not an admission filter: relevant
/// session matches remain eligible, but incidental session chatter does not
/// consume a fixed prompt-time recall budget ahead of durable facts.
const SESSION_PROVENANCE_SCORE_MULTIPLIER: f32 = 0.4;

/// A durable FTS hit has retrieval evidence even when its rank-derived score is
/// below the default general floor. The lower floor is the prior-only ceiling;
/// vector-only, graph-only, and session-derived candidates keep the general
/// relevance floor (scaled with the session ranking prior where applicable).
const DURABLE_KEYWORD_SCORE_FLOOR: f32 = 0.15;

enum ReceiptIntent {
    Remember(Option<(MemoryId, bool)>, Option<rb_types::RequestKey>),
    Decision(Option<MemoryId>, rb_types::RequestKey),
}

/// Input to `remember`. Mirrors the proto `Request::Remember` payload, plus
/// the connection-scoped provenance the daemon resolves at handshake (W0.5).
pub struct RememberInput {
    pub content: String,
    pub choice_key: Option<String>,
    pub context: Option<String>,
    pub memory_type: MemoryType,
    pub importance: u8,
    pub keywords: Vec<String>,
    pub tags: Vec<String>,
    pub related_files: Vec<String>,
    /// Explicit user curation marker; never inferred from provenance or
    /// enrichment.
    pub human_curated: bool,
    /// Restore-only historical classification; true can only restrict recall.
    pub legacy_unknown: bool,
    /// Explicit trust prior in `0.0..=1.0` (validated fail-closed), or `None`
    /// when the caller expressed no prior. `None` keeps the full-trust 1.0
    /// baseline AND lets an enricher fill it; `Some(x)` is an explicit prior an
    /// enricher must not override (fix #4). Hook captures send `Some(0.7)`.
    pub confidence: Option<f32>,
    pub provenance: Provenance,
    /// Typed code anchors (PRD 2026-07-02): structured file/commit/symbol
    /// links stored with the memory. Validated fail-closed; empty is the
    /// pre-anchor behavior (anchors are never required).
    pub anchors: Vec<rb_types::MemoryAnchor>,
    /// Pre-derived trust class (Vikunja #63 trust ladder). `None` keeps the
    /// conservative context-only default for the channel
    /// ([`rb_types::TrustClass::context_default`]). The DAEMON passes `Some`
    /// only after validating capture evidence server-side
    /// (`rb_types::derive_trust_class`) — the no-self-promotion rule. This is
    /// an in-process API, not a wire field: untrusted callers can never state
    /// a class, only evidence, and only the daemon maps one to the other.
    /// Daemon-internal continuity paths (the review merge) carry the strongest
    /// member's already-derived class rather than re-deriving from nothing.
    pub trust_class: Option<rb_types::TrustClass>,
}

/// What `recall_with_status` returns (W1.6d + Vikunja #62): the ranked
/// results, whether retrieval DEGRADED to keyword + graph because the
/// embedder errored, whether recall ABSTAINED (and why), and optional
/// evidence that persisted inputs stayed stable throughout this read.
#[derive(Debug, Clone)]
pub struct RecallOutcome {
    /// Execution receipt from rank dispatch, even without a candidate trace.
    #[cfg(feature = "eval-trace")]
    pub executed_fusion: FusionMode,
    /// The actual Linear trial, including dispatch on an empty eligible pool.
    #[cfg(feature = "eval-trace")]
    pub executed_qualification: Option<Qualification>,
    /// Linear trial dispatch, independent of whether a path prefix qualified.
    #[cfg(feature = "eval-trace")]
    pub executed_graph: Option<GraphTrial>,
    pub results: Vec<rb_types::SearchResult>,
    pub degraded: bool,
    /// `Some(reason)` when recall ABSTAINED (Vikunja #62): no results are
    /// returned and the machine-readable code says why — `no_candidates`,
    /// `filter_excluded`, `degraded_backend`, or `below_threshold` (rejected
    /// by the floor, support trial or top gate). `None` on a served recall.
    pub abstained: Option<rb_types::AbstainReason>,
    /// Ranked store-wide revision plus namespace count and latest update.
    /// None means unverified, never a reason to repeat or reject retrieval.
    pub snapshot: Option<rb_types::CorpusSnapshot>,
}

/// Who/where/what produced a write (W0.5): the connection's handshake identity
/// after the daemon's whoami fallback for user/host. `Default` (all `None`)
/// matches pre-W0.5 behavior and is what direct engine callers (tests, eval)
/// use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Provenance {
    pub origin_user: Option<String>,
    pub origin_host: Option<String>,
    pub origin_agent: Option<String>,
    /// Producer surface: `hook` | `mcp` | `cli` | `job` (client-declared,
    /// advisory provenance only).
    pub origin_source: Option<String>,
    /// Daemon-stamped write channel (Vikunja #69): `None` for direct engine
    /// callers (tests/eval); the daemon sets it from the connection's
    /// handshake identity (the loopback listener for HTTP) and it flows into
    /// the row's `origin_channel` column. Kept beside the advisory fields
    /// for plumbing only; it is never read from a per-REQUEST payload. The
    /// handshake surface itself is the honest client's self-report over the
    /// kernel-verified same-uid UDS peer (see `MemoryNote::origin_channel`).
    pub channel: Option<rb_types::WriteChannel>,
    pub session_id: Option<String>,
}

/// Policy layer: orchestrates heuristic enrichment + embedding + ranking over a
/// `MemoryBackend`. Generic so it is unit-tested without a DB or network.
pub struct MemoryEngine<B: MemoryBackend, P: EmbeddingProvider> {
    backend: B,
    embedder: P,
    weights: Weights,
    fusion_mode: FusionMode,
    #[cfg(feature = "eval-trace")]
    qualification: Option<Qualification>,
    #[cfg(feature = "eval-trace")]
    graph_trial: Option<GraphTrial>,
    rrf_config: RrfConfig,
    namespace: Namespace,
    linker: Box<dyn Linker>,
    enricher: Option<Arc<dyn Enricher>>,
    /// Minimum `Linear` recall score a result must reach to be returned (W1.3).
    /// Below-floor results are dropped, so recall may return fewer than `limit`
    /// — or nothing. Applies to `Linear` only: `Rrf` scores live on a different
    /// scale and stay unfloored until RRF is reachable and calibrated
    /// (W2.2/W4.1). See `rb_search::SCORE_FLOOR` for the derivation.
    score_floor: f32,
    /// Pre-insert write gate (Vikunja #69): per-namespace policy enforced in
    /// `compose_note` — the single seam every durable write composes through
    /// (`remember`, review merge). The permissive default keeps direct engine
    /// callers (tests, eval) working; the daemon sets the resolved policy.
    write_gate: rb_types::WriteGateConfig,
    /// Recall ABSTENTION threshold (Vikunja #62): when the BEST final
    /// `Linear` blend score of a query's candidates falls below this, recall
    /// returns NO results plus `AbstainReason::BelowThreshold` instead of the
    /// nearest weak match. `None` disables the gate. See
    /// `rb_search::ABSTAIN_THRESHOLD` for the derivation; comparison is
    /// source-aware (session-scored tops scale the bar, the W1.3
    /// candidate-floor precedent). Applies to `Linear` only — `Rrf` scores
    /// live on a different, uncalibrated scale.
    abstain_threshold: Option<f32>,
    /// Determinism hook for eval/tests: when set, `remember` stamps
    /// created/updated at this instant and ranking computes recency against
    /// it, so (now - created_at) deltas are reproducible across runs instead
    /// of riding the wall clock. `None` (production) uses `Utc::now()`.
    fixed_now: Option<chrono::DateTime<chrono::Utc>>,
    /// Repository-state provider for state-bound staleness (Vikunja #63):
    /// when set, recall compares each result's commit anchors against the
    /// provider's snapshot and annotates `SearchResult.stale`. `None` (the
    /// default for engine-only callers) disables staleness claims entirely.
    repo_state: Option<Arc<dyn crate::repo_state::RepoStateProvider>>,
}

impl<B: MemoryBackend, P: EmbeddingProvider> MemoryEngine<B, P> {
    /// Construct an engine bound to a single namespace (set server-side from the
    /// client handshake; clients cannot widen it).
    pub fn new(backend: B, embedder: P, namespace: Namespace) -> Self {
        Self {
            backend,
            embedder,
            weights: Weights::default(),
            // Default `Linear` preserves current recall behavior byte-for-byte;
            // `Rrf` is opt-in via `with_fusion_mode` (spec §7, eval-gated flip).
            fusion_mode: FusionMode::default(),
            #[cfg(feature = "eval-trace")]
            qualification: None,
            #[cfg(feature = "eval-trace")]
            graph_trial: None,
            rrf_config: RrfConfig::default(),
            namespace,
            linker: Box::new(SimilarityLinker::default()),
            enricher: None,
            write_gate: rb_types::WriteGateConfig::default(),
            score_floor: rb_search::SCORE_FLOOR,
            abstain_threshold: Some(rb_search::ABSTAIN_THRESHOLD),
            fixed_now: None,
            repo_state: None,
        }
    }

    /// Wire a repository-state provider for state-bound staleness (Vikunja
    /// #63). See the `repo_state` field docs.
    pub fn with_repo_state_provider(
        mut self,
        provider: Arc<dyn crate::repo_state::RepoStateProvider>,
    ) -> Self {
        self.repo_state = Some(provider);
        self
    }

    /// Pin the engine's clock (eval/test determinism): `remember` stamps
    /// created/updated at `now` and ranking computes recency against it, so
    /// `(now - created_at)` deltas reproduce bit-for-bit across runs instead
    /// of drifting with insert/query wall-clock timing. Never set in the
    /// daemon.
    pub fn with_fixed_now(mut self, now: chrono::DateTime<chrono::Utc>) -> Self {
        self.fixed_now = Some(now);
        self
    }

    /// The instant "now" for write stamps and recency ranking: the pinned
    /// eval/test clock when set, else the wall clock.
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        self.fixed_now.unwrap_or_else(chrono::Utc::now)
    }

    /// Borrow the backend (used by daemon/tests for introspection).
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Borrow the embedding provider.
    pub fn embedder(&self) -> &P {
        &self.embedder
    }

    /// Borrow the ranking weights (used by `recall`).
    pub fn weights(&self) -> Weights {
        self.weights
    }

    /// The fusion mode `recall` dispatches on (`Linear` default, `Rrf` opt-in).
    pub fn fusion_mode(&self) -> FusionMode {
        self.fusion_mode
    }

    /// Select the fusion strategy for `recall`. `Linear` (default) is the
    /// existing weighted-sum ranking; `Rrf` is the two-stage hybrid (spec §7).
    /// Opt-in only — the default stays `Linear` so behavior is unchanged unless
    /// a caller flips it through the config plumbing.
    pub fn with_fusion_mode(mut self, mode: FusionMode) -> Self {
        self.fusion_mode = mode;
        self
    }

    /// Opt into a development-only support trial. RRF never runs this policy.
    #[cfg(feature = "eval-trace")]
    pub fn with_qualification(mut self, arm: Qualification) -> Self {
        self.qualification = Some(arm);
        self
    }

    /// Opt into bounded graph discovery or admission for offline Linear evaluation.
    #[cfg(feature = "eval-trace")]
    pub fn with_graph_trial(mut self, trial: GraphTrial) -> Self {
        self.graph_trial = Some(trial);
        self
    }

    /// Install the pre-insert write gate policy (Vikunja #69). The daemon
    /// passes the resolved `[write_gate]` config; direct engine callers keep
    /// the permissive default.
    pub fn with_write_gate(mut self, gate: rb_types::WriteGateConfig) -> Self {
        self.write_gate = gate;
        self
    }

    /// Override the `Rrf` tuning (k + prior weights). No effect under `Linear`.
    pub fn with_rrf_config(mut self, config: RrfConfig) -> Self {
        self.rrf_config = config;
        self
    }

    /// Enable opt-in enrichment. When set, `remember` asks the enricher to fill
    /// fields the caller left empty; on enricher error it falls back to the
    /// heuristic path (enrichment never fails a remember).
    pub fn with_enricher(mut self, enricher: Arc<dyn Enricher>) -> Self {
        self.enricher = Some(enricher);
        self
    }

    /// The recall score floor applied under `Linear` fusion (W1.3).
    pub fn score_floor(&self) -> f32 {
        self.score_floor
    }

    /// Override the recall score floor (tests and eval recalibration only —
    /// production keeps the derived `rb_search::SCORE_FLOOR` default). A
    /// non-finite floor is sanitized to 0.0 (floor disabled, fail-open).
    pub fn with_score_floor(mut self, floor: f32) -> Self {
        self.score_floor = if floor.is_finite() { floor } else { 0.0 };
        self
    }

    /// The recall abstention threshold applied under `Linear` fusion
    /// (Vikunja #62); `None` means the gate is disabled.
    pub fn abstain_threshold(&self) -> Option<f32> {
        self.abstain_threshold
    }

    /// Override the recall abstention threshold (Vikunja #62). `None`
    /// disables only the best-survivor gate, not the floor or a support trial;
    /// a non-finite value is sanitized to `None` the same way. Production
    /// keeps the derived `rb_search::ABSTAIN_THRESHOLD` default unless the
    /// `[search] abstain_threshold` config knob overrides it.
    pub fn with_abstain_threshold(mut self, threshold: Option<f32>) -> Self {
        self.abstain_threshold = threshold.filter(|t| t.is_finite());
        self
    }

    fn in_namespace(&self, note: &MemoryNote) -> bool {
        note.namespace == self.namespace
    }

    fn active_in_namespace(&self, note: &MemoryNote) -> bool {
        self.in_namespace(note) && note.archived_at.is_none()
    }

    /// Fail-fast filter gate shared by `recall` and `list`: range/bound
    /// validation, including anchor-filter values (empty-after-normalization
    /// values are a caller mistake, rejected before any query runs).
    fn ensure_filter_supported(filter: &rb_types::RecallFilter) -> rb_types::Result<()> {
        filter.validate()
    }

    async fn get_scoped(&self, id: MemoryId) -> rb_types::Result<Option<MemoryNote>> {
        Ok(self
            .backend
            .get(self.namespace.clone(), id)
            .await?
            .filter(|note| self.in_namespace(note)))
    }

    /// Store a new memory: heuristic-enrich, embed the content, then write.
    pub async fn remember(&self, input: RememberInput) -> rb_types::Result<MemoryId> {
        self.remember_inner(input, None).await
    }

    /// Store a user-authored replacement and supersede its prior row atomically.
    pub async fn remember_superseding(
        &self,
        input: RememberInput,
        old: MemoryId,
        allow_curated_supersede: bool,
    ) -> rb_types::Result<MemoryId> {
        self.remember_inner(input, Some((old, allow_curated_supersede)))
            .await
    }

    /// Idempotent remember (openspec `idempotent-writes`): store `input`
    /// under `key`, optionally superseding `supersedes`. A repeat of the same
    /// id with identical arguments returns the first memory's id with
    /// `replay = true` and writes nothing; a repeat with different arguments
    /// is `Error::RequestIdReused`. A rejected or failed write leaves the id
    /// unused.
    pub async fn remember_keyed(
        &self,
        input: RememberInput,
        supersedes: Option<(MemoryId, bool)>,
        key: rb_types::RequestKey,
    ) -> rb_types::Result<(MemoryId, bool)> {
        self.remember_with_receipt(input, ReceiptIntent::Remember(supersedes, Some(key)))
            .await
    }

    /// Store a daemon-validated decision only if the key's current holder matches.
    /// A replay identifies the original result, not necessarily today's holder.
    pub async fn remember_decision(
        &self,
        input: RememberInput,
        supersedes: Option<MemoryId>,
        key: rb_types::RequestKey,
    ) -> rb_types::Result<(MemoryId, bool)> {
        self.remember_with_receipt(input, ReceiptIntent::Decision(supersedes, key))
            .await
    }

    async fn remember_with_receipt(
        &self,
        input: RememberInput,
        intent: ReceiptIntent,
    ) -> rb_types::Result<(MemoryId, bool)> {
        // Avoid enrichment and embedding on known replays. The writer checks
        // again under lock in case two first uses arrived together.
        if let ReceiptIntent::Remember(_, Some(key)) | ReceiptIntent::Decision(_, key) = &intent {
            if let Some(record) = self
                .backend
                .request_record(self.namespace.clone(), key.id.clone())
                .await?
            {
                return Ok((record.replay(key)?, true));
            }
        }
        let (note, embedding) = self.compose_note(input).await?;
        let id = note.id.clone();
        let embedding_for_links = embedding.clone();
        let outcome = match intent {
            ReceiptIntent::Remember(supersedes, key) => {
                self.backend
                    .write_with_receipt(note, embedding, supersedes, key)
                    .await?
            }
            ReceiptIntent::Decision(supersedes, key) => {
                self.backend
                    .write_decision(note, embedding, supersedes, key)
                    .await?
            }
        };
        match outcome {
            rb_types::KeyedWrite::Replay(original) => Ok((original, true)),
            rb_types::KeyedWrite::Collapsed(survivor) => Ok((survivor, false)),
            rb_types::KeyedWrite::Stored => {
                if let Some(emb) = embedding_for_links {
                    if let Err(e) = self.generate_links(&id, emb).await {
                        tracing::warn!(error = %e, memory_id = %id, "link generation failed; continuing");
                    }
                }
                Ok((id, false))
            }
        }
    }

    async fn remember_inner(
        &self,
        input: RememberInput,
        supersedes: Option<(MemoryId, bool)>,
    ) -> rb_types::Result<MemoryId> {
        if self.fixed_now.is_none() && input.provenance.origin_source.as_deref() == Some("hook") {
            return self
                .remember_with_receipt(input, ReceiptIntent::Remember(supersedes, None))
                .await
                .map(|(id, _)| id);
        }
        let (note, embedding) = self.compose_note(input).await?;
        let id = note.id.clone();
        let embedding_for_links = embedding.clone();
        // Recording time (Vikunja #102): a fresh write is stamped at the
        // backend's write transaction, not at compose time. A pinned clock
        // (eval determinism) keeps the composed, pinned stamps.
        match (supersedes, self.fixed_now.is_some()) {
            (Some((old, allow)), false) => {
                self.backend
                    .write_superseding_recorded_now(note, embedding, old, allow)
                    .await?;
            }
            (Some((old, allow)), true) => {
                self.backend
                    .write_superseding(note, embedding, old, allow)
                    .await?;
            }
            (None, false) => self.backend.write_recorded_now(note, embedding).await?,
            (None, true) => self.backend.write(note, embedding).await?,
        }

        // Best-effort link generation: never fails the remember.
        if let Some(emb) = embedding_for_links {
            if let Err(e) = self.generate_links(&id, emb).await {
                tracing::warn!(error = %e, memory_id = %id, "link generation failed; continuing");
            }
        }
        Ok(id)
    }

    /// Compose a fully-stamped memory (validation, enrichment, summary /
    /// keyword derivation, provenance, embedding-model stamps, and the
    /// composite-document embedding) WITHOUT writing it. `remember` is
    /// compose + write + link generation; the review merge composes here and
    /// hands the note to the store's single atomic merge transaction
    /// (PRD 2026-07-02 review) — the two paths cannot drift on how a memory
    /// is built.
    pub async fn compose_note(
        &self,
        input: RememberInput,
    ) -> rb_types::Result<(MemoryNote, Option<Vec<f32>>)> {
        // Vikunja #69 pre-insert write gate: NOTHING composes — let alone
        // reaches the store — without passing the per-namespace policy. First
        // checked so a rejected write costs no enrichment or embedding work.
        // The structured rejection carries its machine-readable code
        // (`[write-gate:<code>]`) through `InvalidArgument`.
        self.validate_note_write(
            input.provenance.channel,
            &input.memory_type,
            &input.content,
            input.context.as_deref(),
            input.anchors.len(),
        )?;
        rb_types::validate_importance(input.importance)?;
        // Fail-closed confidence range check on an EXPLICIT caller prior
        // (mirrors the storage CHECK, but surfaces as a clean validation error
        // rather than a Storage one). `None` carries no prior — valid.
        if let Some(c) = input.confidence {
            rb_types::validate_confidence(c)?;
        }
        // Anchor validation is fail-closed at the engine boundary (the store
        // re-validates; the SQL CHECKs are the last backstop).
        for anchor in &input.anchors {
            anchor.validate()?;
        }

        // Derive the trust class BEFORE any field of `input` is moved into
        // the note: the daemon's pre-derived class when present, else the
        // channel's context-only default (Vikunja #63).
        let trust_class = input.trust_class.unwrap_or_else(|| {
            rb_types::TrustClass::context_default(input.provenance.origin_source.as_deref())
        });
        let mut note = MemoryNote::new(
            self.namespace.clone(),
            input.content,
            input.memory_type,
            input.importance,
        );
        note.choice_key = input
            .choice_key
            .as_deref()
            .map(rb_types::normalize_choice_key)
            .transpose()?;
        note.human_curated = input.human_curated;
        // Determinism hook: under a pinned clock the write stamps are the
        // pinned instant, keeping recency deltas reproducible (eval only).
        if let Some(now) = self.fixed_now {
            note.created_at = now;
            note.updated_at = now;
        }
        // `MemoryNote::new` defaults confidence to the full-trust 1.0 baseline;
        // an explicit caller prior overrides it (an enricher will not — below).
        if let Some(c) = input.confidence {
            note.confidence = c;
        }
        note.origin_user = input.provenance.origin_user;
        note.origin_host = input.provenance.origin_host;
        note.origin_agent = input.provenance.origin_agent;
        note.origin_source = input.provenance.origin_source;
        // Vikunja #69: the daemon-stamped channel lands in its own column.
        // The value comes ONLY from the daemon-side stamp on `Provenance` —
        // compose starts from `MemoryNote::new`, so a client-supplied note
        // field can never reach this assignment.
        note.origin_channel = input.provenance.channel;
        note.legacy_unknown = input.legacy_unknown;
        note.session_id = input.provenance.session_id;
        // Enrichment: opt-in LLM, else heuristic. The enricher only fills fields
        // the caller left empty; an enricher error degrades to the heuristic.
        let enrichment = match &self.enricher {
            Some(e) => match e.enrich(&note.content, input.context.as_deref()).await {
                Ok(en) => Some(en),
                Err(err) => {
                    tracing::warn!(error = %err, "enricher failed; using heuristic enrichment");
                    None
                }
            },
            None => None,
        };

        note.summary = match enrichment.as_ref().and_then(|e| e.summary.clone()) {
            Some(s) => s,
            None => default_summary(&note.content),
        };
        // Trust-class ladder (Vikunja #63): the class is pre-derived by the
        // daemon's evidence validation when the write came through one;
        // engine-direct callers keep the conservative context-only default
        // for their channel (an in-process caller cannot submit evidence).
        note.trust_class = trust_class;
        note.keywords = if !input.keywords.is_empty() {
            input.keywords
        } else if let Some(en) = enrichment.as_ref().filter(|e| !e.keywords.is_empty()) {
            en.keywords.clone()
        } else {
            derive_keywords(&note.content)
        };
        note.tags = if !input.tags.is_empty() {
            input.tags
        } else {
            enrichment
                .as_ref()
                .map(|e| e.tags.clone())
                .unwrap_or_default()
        };
        note.related_files = input.related_files;
        note.anchors = input.anchors;
        if let Some(ctx) = input.context {
            note.context = ctx;
        }
        // Enricher-declared confidence (W2.2: the enrichment trust producer).
        // Applied only when the caller expressed NO prior (`input.confidence`
        // is None) — an explicit caller prior always wins, even an explicit
        // 1.0 (fix #4: a bare-f32 sentinel could not distinguish an explicit
        // 1.0 from the default and would wrongly downgrade it). An out-of-range
        // enricher value is ignored, not an error: enrichment is advisory and
        // never fails a remember.
        if input.confidence.is_none() {
            if let Some(conf) = enrichment.as_ref().and_then(|e| e.confidence) {
                if rb_types::validate_confidence(conf).is_ok() {
                    note.confidence = conf;
                } else {
                    tracing::warn!(
                        confidence = conf,
                        "enricher returned out-of-range confidence; ignoring"
                    );
                }
            }
        }
        self.embed_note(note).await
    }

    fn validate_note_write(
        &self,
        channel: Option<rb_types::WriteChannel>,
        memory_type: &rb_types::MemoryType,
        content: &str,
        context: Option<&str>,
        anchors: usize,
    ) -> rb_types::Result<()> {
        rb_types::validate_write(
            self.write_gate.policy_for(&self.namespace),
            &self.namespace,
            channel,
            memory_type,
            content,
            context,
            anchors,
        )
        .map_err(|rejection| rb_types::Error::InvalidArgument(rejection.to_string()))
    }

    /// Re-embed the common evidence without enriching it or attributing it to the reviewer.
    pub async fn compose_policy_merge(
        &self,
        source: &MemoryNote,
        importance: u8,
        actor: Option<rb_types::WriteChannel>,
    ) -> rb_types::Result<(MemoryNote, Option<Vec<f32>>)> {
        self.validate_note_write(
            actor,
            &source.memory_type,
            &source.content,
            Some(&source.context),
            source.anchors.len(),
        )?;
        rb_types::validate_importance(importance)?;
        let now = self.fixed_now.unwrap_or_else(chrono::Utc::now);
        let note = MemoryNote {
            id: MemoryId::new(),
            created_at: now,
            updated_at: now,
            importance,
            access_count: 0,
            last_accessed_at: None,
            links: Vec::new(),
            contested: false,
            archived_at: None,
            superseded_by: None,
            human_curated: false,
            choice_key: None,
            ..source.clone()
        };
        self.embed_note(note).await
    }

    async fn embed_note(
        &self,
        mut note: MemoryNote,
    ) -> rb_types::Result<(MemoryNote, Option<Vec<f32>>)> {
        note.embedding_model = self.embedder.model_id().to_string();
        // Stamp the composition version alongside the model so the `reembed`
        // batch can detect rows built from an older representation (Feature A).
        note.embedding_input_version = crate::embed_input::EMBEDDING_INPUT_VERSION.to_string();

        // Embed the COMPOSITE document representation (content + keywords + tags
        // + context), not raw content (spec §8). The query stays embedded raw.
        // Write path => EmbedKind::Document (W1.4).
        let input = crate::embed_input::embedding_input(&note);
        let mut embeddings = self.embedder.embed(&[input], EmbedKind::Document).await?;
        let embedding = embeddings.pop();
        Ok((note, embedding))
    }

    /// Vector-search for candidates similar to the just-written memory, fetch
    /// their notes, run the linker, and persist the produced links. Best-effort:
    /// callers ignore the error. `add_link` failures are logged and skipped so a
    /// single bad link never aborts the rest.
    async fn generate_links(&self, new_id: &MemoryId, embedding: Vec<f32>) -> rb_types::Result<()> {
        const CANDIDATE_LIMIT: usize = 8;
        let pairs = self
            .backend
            .vector(
                self.namespace.clone(),
                embedding,
                CANDIDATE_LIMIT,
                rb_types::RecallFilter::default(),
            )
            .await?;
        // Candidate ids exclude the new note itself.
        let candidate_ids: Vec<MemoryId> = pairs
            .iter()
            .filter(|(id, _)| id != new_id)
            .map(|(id, _)| id.clone())
            .collect();
        if candidate_ids.is_empty() {
            return Ok(());
        }
        let dist: std::collections::HashMap<MemoryId, f32> = pairs.into_iter().collect();
        let notes = self
            .backend
            .get_many(self.namespace.clone(), candidate_ids)
            .await?;
        let new_note = match self
            .backend
            .get(self.namespace.clone(), new_id.clone())
            .await?
        {
            Some(n) => n,
            None => return Ok(()),
        };
        let candidates: Vec<(MemoryNote, f32)> = notes
            .into_iter()
            .map(|n| {
                let d = dist.get(&n.id).copied().unwrap_or(f32::MAX);
                (n, d)
            })
            .collect();
        for link in self.linker.link(&new_note, &candidates) {
            if let Err(e) = self.backend.add_generated_link(link).await {
                tracing::warn!(error = %e, "add_link failed; skipping one link");
            }
        }
        Ok(())
    }

    /// Hybrid recall: embed the query, gather keyword + vector (+ 1-hop graph)
    /// candidates scoped to the engine namespace, rank with `rb_search`, then
    /// return ranked `SearchResult`s after applying the unified
    /// [`rb_types::RecallFilter`] (PRD 2026-07-02 search-filter parity).
    ///
    /// Thin wrapper over [`MemoryEngine::recall_with_status`] that drops the
    /// degraded flag; callers that surface degradation (the daemon's Recall
    /// dispatch) use the `_with_status` form.
    pub async fn recall(
        &self,
        query: &str,
        limit: usize,
        filter: &rb_types::RecallFilter,
    ) -> rb_types::Result<Vec<rb_types::SearchResult>> {
        Ok(self.recall_with_status(query, limit, filter).await?.results)
    }

    /// [`MemoryEngine::recall`] plus a degradation flag (W1.6d / F19): when the
    /// embedder errors, recall DEGRADES to the keyword + graph channels instead
    /// of failing outright — an embedding-API outage must not take retrieval
    /// down with it — and `degraded` is set so the response can carry a
    /// warning. The vector channel is skipped entirely in that case; ranking
    /// proceeds on the surviving signals.
    ///
    /// Full eligibility is applied by each direct channel BEFORE its cutoff.
    /// Metadata and contested checks below remain defense-in-depth for graph
    /// candidates and concurrent mutations. Archived-only recall has no vectors.
    pub async fn recall_with_status(
        &self,
        query: &str,
        limit: usize,
        filter: &rb_types::RecallFilter,
    ) -> rb_types::Result<RecallOutcome> {
        self.recall_inner(
            query,
            limit,
            filter,
            #[cfg(feature = "eval-trace")]
            None,
        )
        .await
    }

    /// Development fixtures only. The caller verifies the input source and
    /// supplies its scoped fixture IDs; other candidates are counted only.
    #[cfg(feature = "eval-trace")]
    pub async fn recall_traced(
        &self,
        query: &str,
        limit: usize,
        filter: &rb_types::RecallFilter,
        allowed: &[MemoryId],
    ) -> rb_types::Result<(RecallOutcome, RecallTrace)> {
        let mut trace = Recorder::new(allowed, limit);
        let outcome = self
            .recall_inner(query, limit, filter, Some(&mut trace))
            .await?;
        Ok((outcome, trace.report))
    }

    async fn recall_inner(
        &self,
        query: &str,
        limit: usize,
        filter: &rb_types::RecallFilter,
        #[cfg(feature = "eval-trace")] mut trace: Option<&mut Recorder<'_>>,
    ) -> rb_types::Result<RecallOutcome> {
        use std::collections::HashMap;

        Self::ensure_filter_supported(filter)?;
        if filter.as_of.is_some() {
            // Vikunja #102: as_of is a list-only view. Archived rows have no
            // vectors, so a ranked as-of recall would silently lose its
            // vector channel; a filtered list is the honest surface.
            return Err(rb_types::Error::InvalidArgument(
                "as_of applies to list only, not ranked recall (archived rows have no \
                 vectors); use list --as-of"
                    .to_string(),
            ));
        }

        // Retain ranking headroom among eligible candidates, not post-filter headroom.
        let candidate_limit = limit.saturating_mul(4).max(limit);

        // Recall path => EmbedKind::Query (W1.4): asymmetric providers (Voyage
        // input_type) condition the query vector for retrieval.
        let (embedding, degraded) = match self
            .embedder
            .embed(&[query.to_string()], EmbedKind::Query)
            .await
        {
            Ok(mut query_emb) => (query_emb.pop().unwrap_or_default(), false),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "query embedding failed; recall degrades to keyword+graph"
                );
                (Vec::new(), true)
            }
        };

        // External provider work is outside the audited interval.
        let mut opening = self.backend.recall_revision().await.ok().flatten();
        let keyword = self
            .backend
            .keyword(
                self.namespace.clone(),
                query.to_string(),
                candidate_limit,
                filter.clone(),
            )
            .await?;
        // Only explicit filters may need the empty-result reason probe below;
        // never copy an embedding or issue an extra query on the default path.
        let probe_embedding = if !filter.is_empty()
            && keyword.is_empty()
            && !degraded
            && filter.state != rb_types::MemoryState::Archived
        {
            Some(embedding.clone())
        } else {
            None
        };
        // Archived rows have no vector (pruned on archive: the live-only vec0
        // partition invariant), so an archived-only recall skips the channel.
        let vector = if degraded || filter.state == rb_types::MemoryState::Archived {
            Vec::new()
        } else {
            self.backend
                .vector(
                    self.namespace.clone(),
                    embedding,
                    candidate_limit,
                    filter.clone(),
                )
                .await?
        };
        let mut filter_excluded_direct = false;
        if limit > 0 && !filter.is_empty() && keyword.is_empty() && vector.is_empty() && !degraded {
            let scope_only = rb_types::RecallFilter {
                state: filter.state,
                ..Default::default()
            };
            filter_excluded_direct = !self
                .backend
                .keyword(
                    self.namespace.clone(),
                    query.to_string(),
                    1,
                    scope_only.clone(),
                )
                .await?
                .is_empty();
            if !filter_excluded_direct {
                if let Some(embedding) = probe_embedding {
                    filter_excluded_direct = !self
                        .backend
                        .vector(self.namespace.clone(), embedding, 1, scope_only)
                        .await?
                        .is_empty();
                }
            }
        }

        // Bounded 1-hop graph expansion of the top recall-eligible keyword hit
        // only: a quarantined or confidence-exhausted hit is dropped below, so
        // it must not spend the single seed either.
        let seed_contested = if filter.contested.is_some() {
            Some(
                self.backend
                    .active_contradicts(self.namespace.clone(), keyword.clone())
                    .await?,
            )
        } else {
            None
        };
        let mut graph_seed = None;
        for id in &keyword {
            if self
                .get_scoped(id.clone())
                .await?
                .as_ref()
                .is_some_and(|note| {
                    filter.matches(note)
                        && filter.contested.is_none_or(|want| {
                            seed_contested.as_ref().is_some_and(|ids| ids.contains(id)) == want
                        })
                        && !note.is_quarantined()
                        && !note.below_recall_confidence_floor()
                })
            {
                graph_seed = Some(id);
                break;
            }
        }
        // `(id, hops)` pairs with REAL minimum hop distances (W1.5); hops feed
        // the graph ranking signal through `build_signals`.
        let graph = match graph_seed {
            Some(top) => {
                let depth = 1;
                #[cfg(feature = "eval-trace")]
                if let Some(t) = &mut trace {
                    t.graph_request(top, depth);
                }
                self.backend
                    .graph(self.namespace.clone(), top.clone(), depth)
                    .await?
            }
            None => Vec::new(),
        };

        // Collect the unique candidate id set across all three sources.
        let mut order: Vec<MemoryId> = Vec::new();
        let mut seen: std::collections::HashSet<MemoryId> = std::collections::HashSet::new();
        for id in keyword
            .iter()
            .chain(vector.iter().map(|(id, _)| id))
            .chain(graph.iter().map(|(id, _)| id))
        {
            if seen.insert(id.clone()) {
                order.push(id.clone());
            }
        }

        #[cfg(feature = "eval-trace")]
        if let Some(t) = &mut trace {
            t.report.candidate_limit = candidate_limit;
            t.report.filter_excluded_direct = filter_excluded_direct;
            t.discover(&order, &keyword, &vector, &graph);
        }

        // ONE batch fetch (fixes the N+1). get_many is ns-scoped and order-preserving.
        let fetched = self
            .backend
            .get_many(self.namespace.clone(), order.clone())
            .await?;
        let mut notes: HashMap<MemoryId, MemoryNote> = HashMap::new();
        let mut meta: HashMap<MemoryId, (u8, f32, chrono::DateTime<chrono::Utc>)> = HashMap::new();
        // Distinguish "the user's filter excluded every candidate"
        // (`FilterExcluded`) from quarantine/namespace drops, which are not
        // filter decisions (PR #89 review).
        let mut filter_dropped_any = filter_excluded_direct;
        for note in fetched {
            // `get_many` is already namespace-scoped; `filter.matches` covers
            // every metadata dimension including the archived-state scope
            // (default: active-only, the historical behavior).
            //
            // Vikunja #69 quarantine: untrusted-origin rows (stamped HTTP
            // channel) are EXCLUDED from recall entirely — not rank-demoted.
            // Recall feeds every injection channel, so a poisoned row must
            // never ride into a prompt; visibility stays on list/get.
            let filter_dropped = !filter.matches(&note);
            let out_of_scope = !self.in_namespace(&note);
            let quarantined = !out_of_scope && !filter_dropped && note.is_quarantined();
            if out_of_scope || filter_dropped || quarantined || note.below_recall_confidence_floor()
            {
                #[cfg(feature = "eval-trace")]
                if let Some(c) = trace.as_mut().and_then(|t| t.candidate(&note.id)) {
                    c.disposition = if out_of_scope {
                        Disposition::OutOfScope
                    } else if filter_dropped {
                        Disposition::Filtered
                    } else if quarantined {
                        Disposition::Quarantined
                    } else {
                        Disposition::LowConfidence
                    };
                }
                filter_dropped_any |= filter_dropped;
                continue;
            }
            // Carry confidence into ranking (Feature C): low-confidence memories
            // are dampened post-score so a wrong, high-matching note cannot
            // dominate recall (the context-poisoning mitigation).
            meta.insert(
                note.id.clone(),
                (note.importance, note.confidence, note.created_at),
            );
            notes.insert(note.id.clone(), note);
        }

        // Contested filter (tri-state): resolve via ONE batched lookup over the
        // metadata-surviving candidates and retain the requested side. FAILS
        // CLOSED — an error here fails the recall rather than silently
        // returning unfiltered results (the fail-open path below is only the
        // best-effort annotation). The resolved set also stamps the returned
        // notes' `contested` flag, so filter and flag can never disagree.
        let mut contested_for_annotation: Option<std::collections::HashSet<MemoryId>> = None;
        if let Some(want_contested) = filter.contested {
            let ids: Vec<MemoryId> = notes.keys().cloned().collect();
            let contested = self
                .backend
                .active_contradicts(self.namespace.clone(), ids)
                .await?;
            let before = notes.len();
            notes.retain(|id, _| {
                let keep = contested.contains(id) == want_contested;
                #[cfg(feature = "eval-trace")]
                if !keep {
                    if let Some(c) = trace.as_mut().and_then(|t| t.candidate(id)) {
                        c.disposition = Disposition::ContestedFilter;
                    }
                }
                keep
            });
            // The contested tri-state IS a filter decision: drops here count
            // toward `FilterExcluded` too (PR #89 review).
            filter_dropped_any |= notes.len() < before;
            meta.retain(|id, _| notes.contains_key(id));
            contested_for_annotation = Some(contested);
        }

        let filtered_keyword: Vec<MemoryId> = keyword
            .iter()
            .filter(|id| notes.contains_key(*id))
            .cloned()
            .collect();
        let filtered_vector: Vec<(MemoryId, f32)> = vector
            .iter()
            .filter(|(id, _)| notes.contains_key(id))
            .cloned()
            .collect();
        let filtered_graph: Vec<(MemoryId, u8)> = graph
            .iter()
            .filter(|(id, _)| notes.contains_key(id))
            .cloned()
            .collect();

        let signals =
            rb_search::build_signals(&filtered_keyword, &filtered_vector, &filtered_graph, &meta);
        // Per-channel hit attribution (W1.0): which channels surfaced each
        // candidate, read off the merged signals BEFORE ranking consumes them.
        // A `Some` signal field means that channel's candidate set contained
        // the id, so the flags record contribution, not rank.
        let channel_map: HashMap<_, _> = signals
            .iter()
            .map(|s| {
                (
                    s.id.clone(),
                    (s.keyword_rank, s.vector_distance, s.graph_hops),
                )
            })
            .collect();
        // Dispatch on the configured fusion mode. `Linear` is the default and
        // preserves prior behavior byte-for-byte; `Rrf` is the opt-in two-stage
        // hybrid (spec §7).
        let now = self.now();
        // Retrieval limits apply per channel, not to their merged candidate set.
        // Keep every candidate until the source prior has adjusted its score.
        let merged_limit = signals.len();
        let (mut ranked, executed_fusion) = match self.fusion_mode {
            FusionMode::Linear => {
                #[cfg(feature = "eval-trace")]
                let ranked = if let Some(t) = &mut trace {
                    rb_search::rank_observed(
                        signals,
                        self.weights,
                        now,
                        merged_limit,
                        |id, score| {
                            if let Some(c) = t.candidate(id) {
                                c.score = Some(score);
                            }
                        },
                    )
                } else {
                    rb_search::rank(signals, self.weights, now, merged_limit)
                };
                #[cfg(not(feature = "eval-trace"))]
                let ranked = rb_search::rank(signals, self.weights, now, merged_limit);
                (ranked, FusionMode::Linear)
            }
            FusionMode::Rrf => (
                rb_search::rank_rrf(signals, self.rrf_config, now, merged_limit),
                FusionMode::Rrf,
            ),
        };
        #[cfg(feature = "eval-trace")]
        if let Some(t) = &mut trace {
            t.report.linear_executed = executed_fusion == FusionMode::Linear;
            for (rank, (id, _)) in ranked.iter().enumerate() {
                if let Some(c) = t.candidate(id) {
                    c.raw_rank = Some(rank);
                    c.session_multiplier = Some(1.0);
                }
            }
        }
        for (id, score) in &mut ranked {
            if notes.get(id).is_some_and(|note| note.session_id.is_some()) {
                *score *= SESSION_PROVENANCE_SCORE_MULTIPLIER;
                #[cfg(feature = "eval-trace")]
                if let Some(c) = trace.as_mut().and_then(|t| t.candidate(id)) {
                    c.session_multiplier = Some(SESSION_PROVENANCE_SCORE_MULTIPLIER);
                }
            }
        }
        // Trust-class ladder (Vikunja #63): the class is a multiplicative
        // prior like the session-provenance one — measured/human-confirmed
        // evidence outranks otherwise-identical agent-attested rows, and the
        // admission floor below scales by the same factor so the prior
        // reorders but never raises the bar (the session-multiplier
        // precedent; see `TrustClass::score_multiplier`).
        for (id, score) in &mut ranked {
            if let Some(note) = notes.get(id) {
                let trust = note.trust_class.score_multiplier();
                *score *= trust;
                #[cfg(feature = "eval-trace")]
                if let Some(c) = trace.as_mut().and_then(|t| t.candidate(id)) {
                    c.trust_multiplier = Some(trust);
                }
            }
        }
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        #[cfg(feature = "eval-trace")]
        if let Some(t) = &mut trace {
            t.ranked(&ranked);
        }

        let floor = match executed_fusion {
            FusionMode::Linear => self.score_floor,
            FusionMode::Rrf => f32::NEG_INFINITY,
        };
        let admission_floor = |note: &MemoryNote, has_keyword: bool| {
            let source_floor = if note.session_id.is_some() {
                // The source prior changes ordering, not retrieval relevance.
                floor * SESSION_PROVENANCE_SCORE_MULTIPLIER
            } else if has_keyword {
                floor.min(DURABLE_KEYWORD_SCORE_FLOOR)
            } else {
                floor
            };
            source_floor * note.trust_class.score_multiplier()
        };

        #[cfg(feature = "eval-trace")]
        let executed_graph = self
            .graph_trial
            .filter(|_| executed_fusion == FusionMode::Linear);

        // Assess the eligible pool in final score order, independently of trace
        // redaction and slot count. Only graph-only rows depend on the seed.
        #[cfg(feature = "eval-trace")]
        let (executed_qualification, mut assessments) = match (executed_fusion, self.qualification)
        {
            (FusionMode::Linear, Some(arm)) => {
                let inputs: Vec<_> = ranked
                    .iter()
                    .map(|(id, _)| {
                        let (keyword, distance, _) = channel_map[id];
                        (
                            notes[id].content.as_str(),
                            distance.map(|d| 1.0 - d),
                            keyword.is_some(),
                        )
                    })
                    .collect();
                let mut decisions = assess(query, &inputs, arm);
                if !filtered_graph.is_empty() {
                    // The seed may no longer be eligible after batch hydration.
                    let mut path = ranked
                        .iter()
                        .position(|(id, _)| Some(id) == graph_seed)
                        .map_or_else(Assessment::denied_path, |i| {
                            let (id, score) = &ranked[i];
                            let mut seed = decisions[i];
                            seed.accepted &= *score >= admission_floor(&notes[id], true);
                            seed
                        });
                    path.inherited = true;
                    for ((_, distance, keyword), decision) in inputs.iter().zip(&mut decisions) {
                        if distance.is_none() && !keyword {
                            *decision = path;
                        }
                    }
                }
                (Some(arm), decisions.into_iter())
            }
            _ => (None, Vec::new().into_iter()),
        };

        // Assemble source-adjusted results in ranked order, truncating to
        // `limit`. Under `Linear`, the default W1.3 floor drops weak
        // candidates; durable FTS evidence uses the bounded source-aware floor
        // above. `Rrf` scores live on a different scale and stay unfloored
        // until calibrated (W2.2/W4.1).
        let mut results: Vec<rb_types::SearchResult> = Vec::new();
        // One repo-state read per recall (Vikunja #63): implementations may
        // shell out to git; never per-result.
        let repo_snapshot = self.current_repo_snapshot().await;
        let repo_snapshot = repo_snapshot.as_ref();
        // Verified file content decides staleness where it exists (openspec
        // `anchor-drift`). Fail open: without the observations the commit
        // rule decides, exactly as before they existed.
        let observations = match self.observations_for(notes.values(), repo_snapshot).await {
            Ok(observations) => observations,
            Err(_) => {
                opening = None;
                tracing::warn!("anchor observations unavailable for recall staleness");
                Default::default()
            }
        };
        let mut gated = false;
        #[cfg(feature = "eval-trace")]
        if !assessments.as_slice().is_empty() && assessments.as_slice().iter().all(|a| !a.accepted)
        {
            gated = true;
        }
        for (id, score) in ranked {
            let Some(note) = notes.get_mut(&id) else {
                continue;
            };
            let (keyword_rank, vector_distance, graph_hops) =
                channel_map.get(&id).copied().unwrap_or_default();
            let candidate_floor = admission_floor(note, keyword_rank.is_some());
            #[cfg(feature = "eval-trace")]
            if let Some(assessment) = assessments.next() {
                if let Some(c) = trace.as_mut().and_then(|t| t.candidate(&id)) {
                    c.assessment = Some(assessment);
                    if !assessment.accepted {
                        c.floor = Some(candidate_floor);
                        c.disposition = Disposition::Unsupported;
                    }
                }
                if !assessment.accepted || results.len() == limit {
                    continue;
                }
            }
            let below_floor = score < candidate_floor;
            #[cfg(feature = "eval-trace")]
            if let Some(c) = trace.as_mut().and_then(|t| t.candidate(&id)) {
                c.floor = candidate_floor.is_finite().then_some(candidate_floor);
                if below_floor {
                    c.disposition = Disposition::BelowFloor;
                } else {
                    c.slot = Some(results.len());
                    c.disposition = Disposition::Served;
                }
            }
            if below_floor {
                // Source-aware candidate floors mean a lower-ranked durable
                // keyword hit may still qualify; do not stop at this row.
                continue;
            }
            // State-bound staleness (Vikunja #63): a commit-anchored memory
            // whose evidence no longer matches HEAD/worktree reports STALE
            // on the result — never silently injected as current. With no
            // provider (direct engine callers) staleness stays `false`.
            let stale_reason = rb_types::staleness_reason(
                &note.anchors,
                observations.get(&id).map_or(&[], Vec::as_slice),
                repo_snapshot,
            );
            let stale = stale_reason.is_some();
            // A hydrated prefix can link to excluded or unverified endpoints.
            #[cfg(feature = "eval-trace")]
            if executed_graph.is_some() {
                note.links.clear();
            }
            results.push(rb_types::SearchResult {
                memory: note.clone(),
                score,
                channels: rb_types::ChannelHits {
                    fts: keyword_rank.is_some(),
                    vector: vector_distance.is_some(),
                    graph: graph_hops.is_some(),
                },
                channel_scores: (self.fusion_mode == FusionMode::Linear).then(|| {
                    rb_types::ChannelScores {
                        fts: keyword_rank.map(|r| 1.0 / (1.0 + r as f32)),
                        vector: vector_distance.map(|d| {
                            if d.is_finite() {
                                (1.0 - d).clamp(0.0, 1.0)
                            } else {
                                0.0
                            }
                        }),
                        graph: graph_hops.map(|h| 1.0 / h.max(1) as f32),
                    }
                }),
                stale,
                stale_reason,
                dependency_review: false,
            });
            if results.len() == limit {
                #[cfg(feature = "eval-trace")]
                if trace.is_some() && executed_qualification.is_some() {
                    // The trial receipt includes candidates beyond the last slot.
                    continue;
                }
                break;
            }
        }

        // Dependency-review disclosure (openspec `dependency-review`): mark
        // results that rest on a retired or disputed memory. Applied after
        // ranking and selection, so it can never move or remove a result.
        // Fail open: without the answer the results go out unmarked.
        if !results.is_empty() {
            let ids = results.iter().map(|r| r.memory.id.clone()).collect();
            match self
                .backend
                .pending_dependency_reviews(self.namespace.clone(), ids)
                .await
            {
                Ok(pending) => {
                    for result in &mut results {
                        result.dependency_review = pending.contains(&result.memory.id);
                    }
                }
                Err(_) => {
                    opening = None;
                    tracing::warn!("dependency reviews unavailable for recall");
                }
            }
        }

        // ABSTENTION gate (Vikunja #62): a weak nearest match is not an
        // answer. When the BEST surviving result falls below the calibrated
        // threshold, recall returns NO results plus
        // `AbstainReason::BelowThreshold` instead of the 5th-best memory with
        // the 1st's framing. Source-aware like the W1.3 candidate floors: a
        // session-scoped top is compared against the bar scaled by
        // SESSION_PROVENANCE_SCORE_MULTIPLIER, and the bar is scaled by the
        // TOP's `score_multiplier()` — the trust prior rescales the whole
        // score, so an unscaled bar would silently raise the effective bar
        // 1.25x for a default-class (`agent_attested`, 0.80) corpus and
        // abstain on calibrated hits (the derivation's weakest golden scores
        // 0.2724 → 0.218 at 0.80, under the 0.22 bar; PR #89 review).
        // `Linear` only: `Rrf` scores live on a different, uncalibrated scale
        // (the SCORE_FLOOR precedent).
        if self.fusion_mode == FusionMode::Linear {
            if let (Some(threshold), Some(top)) = (self.abstain_threshold, results.first()) {
                let bar = if top.memory.session_id.is_some() {
                    threshold * SESSION_PROVENANCE_SCORE_MULTIPLIER
                } else {
                    threshold
                } * top.memory.trust_class.score_multiplier();
                #[cfg(feature = "eval-trace")]
                if let Some(c) = trace.as_mut().and_then(|t| t.candidate(&top.memory.id)) {
                    c.bar = Some(bar);
                }
                if top.score < bar {
                    tracing::debug!(
                        top_score = top.score,
                        bar,
                        "recall abstains: best candidate below the calibrated threshold"
                    );
                    gated = true;
                    #[cfg(feature = "eval-trace")]
                    if let Some(t) = &mut trace {
                        t.report.withheld = true;
                        for result in &results {
                            if let Some(c) = t.candidate(&result.memory.id) {
                                c.disposition = Disposition::Withheld;
                            }
                        }
                    }
                    // Withhold everything: partial results below an
                    // under-bar top would still be unsupported-memory
                    // injection.
                    results.clear();
                }
            }
        }
        // Every empty outcome still carries a machine-readable reason so
        // surfaces can tell "responsibly declined" apart from a plain empty
        // set. Precedence (PR #89 review, most conservative first): the
        // backend was DEGRADED → warn/retry before concluding anything about
        // the corpus (a down channel hid hits; "no candidates" is not
        // established); a healthy gate refusal means an eligible candidate
        // survived filtering. Only then distinguish excluded candidates,
        // lack of eligible candidates, and rejection by the score floor.
        // Quarantine/namespace/confidence drops are never filter decisions.
        let abstained = results.is_empty().then_some({
            if degraded {
                rb_types::AbstainReason::DegradedBackend
            } else if gated {
                rb_types::AbstainReason::BelowThreshold
            } else if filter_dropped_any {
                rb_types::AbstainReason::FilterExcluded
            } else if order.is_empty() || notes.is_empty() {
                rb_types::AbstainReason::NoCandidates
            } else {
                rb_types::AbstainReason::BelowThreshold
            }
        });

        let returned_ids: Vec<MemoryId> = results.iter().map(|r| r.memory.id.clone()).collect();

        // Contradiction surfacing (Feature C): for the returned (post-ranking,
        // truncated) set only, batch-load active contradicts links and flag each
        // contested memory. FAIL-OPEN: a lookup error leaves results unflagged
        // rather than failing recall. When a contested FILTER already resolved
        // the set (fail-closed above), reuse it instead of a second lookup.
        let contested = match contested_for_annotation {
            Some(set) => Some(set),
            None => self.contested_set(&returned_ids).await,
        };
        for r in &mut results {
            r.memory.contested = contested
                .as_ref()
                .is_some_and(|set| set.contains(&r.memory.id));
        }

        #[cfg(feature = "eval-trace")]
        let pending = if let (Some(trial), Some(generation), Some(seed)) = (
            executed_graph,
            opening.filter(|_| {
                contested.is_some()
                    && !degraded
                    && filter.state.is_active()
                    && results.len() < limit
            }),
            graph_seed,
        ) {
            let path = graph::Prefix::selected(seed, &results, |id| channel_map[id].2 == Some(1));
            if let Some(prefix) = path {
                let request = rb_types::GraphRequest {
                    namespace: self.namespace.clone(),
                    generation,
                    seed: seed.clone(),
                    bridges: prefix.bridges.iter().map(|n| n.id.clone()).collect(),
                    seen: order,
                    filter: filter.clone(),
                };
                match self.backend.graph_paths(request).await {
                    Ok(batch) => prefix.evaluate(
                        batch,
                        graph::Evaluation {
                            trial,
                            query,
                            seen: &seen,
                            filter,
                            weights: self.weights,
                            now,
                            repo_snapshot,
                        },
                        |note| admission_floor(note, false),
                        trace.as_deref_mut(),
                    ),
                    Err(_) => {
                        opening = None;
                        if let Some(t) = &mut trace {
                            t.report.expansion = Some(crate::ExpansionTrace {
                                failed: true,
                                ..Default::default()
                            });
                        }
                        tracing::warn!("bounded graph evidence unavailable");
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        // Close after the last disclosure, including an honestly empty result.
        let snapshot = if let Some(before) = opening.filter(|_| contested.is_some()) {
            self.backend
                .recall_snapshot(self.namespace.clone())
                .await
                .ok()
                .flatten()
                .filter(|after| after.generation == before)
        } else {
            None
        };

        #[cfg(feature = "eval-trace")]
        let returned_ids = {
            let mut ids = returned_ids;
            if snapshot.is_none() {
                if let Some(e) = trace.as_mut().and_then(|t| t.report.expansion.as_mut()) {
                    e.failed = true;
                    e.ambiguous = false;
                    e.candidates.clear();
                    e.excluded_count = 0;
                }
            } else if let Some(extra) = pending {
                ids.push(extra.memory.id.clone());
                results.push(extra);
            }
            ids
        };

        // Best-effort batch access tracking. W1.8: the daemon backend BUFFERS
        // these bumps and flushes them off the recall path, so this call costs
        // recall zero writer-thread ops (and, under migration 006, the eventual
        // flush costs zero FTS writes).
        if !returned_ids.is_empty() {
            if let Err(e) = self.backend.record_accesses(returned_ids).await {
                tracing::debug!(error = %e, "record_accesses failed; ignoring");
            } else {
                #[cfg(feature = "eval-trace")]
                if let Some(t) = &mut trace {
                    for result in &results {
                        if let Some(c) = t.candidate(&result.memory.id) {
                            c.credited = true;
                        }
                    }
                    if let Some(e) = &mut t.report.expansion {
                        for candidate in &mut e.candidates {
                            candidate.credited = candidate.served;
                        }
                    }
                }
            }
        }
        Ok(RecallOutcome {
            #[cfg(feature = "eval-trace")]
            executed_fusion,
            #[cfg(feature = "eval-trace")]
            executed_qualification,
            #[cfg(feature = "eval-trace")]
            executed_graph,
            results,
            degraded,
            abstained,
            snapshot,
        })
    }

    /// Batch-load the subset of `ids` that have an active `contradicts` link
    /// None distinguishes unavailable evidence from verified absence.
    async fn contested_set(&self, ids: &[MemoryId]) -> Option<std::collections::HashSet<MemoryId>> {
        if ids.is_empty() {
            return Some(std::collections::HashSet::new());
        }
        match self
            .backend
            .active_contradicts(self.namespace.clone(), ids.to_vec())
            .await
        {
            Ok(set) => Some(set),
            Err(_) => {
                tracing::debug!("contradiction lookup failed; returning unflagged");
                None
            }
        }
    }

    /// Annotate each note's `contested` flag from one batched contradiction
    /// lookup over the slice (fail-open). Mirrors `recall`'s post-ranking step for
    /// the `get`/`list`/`context` surfaces.
    async fn annotate_contested(&self, notes: &mut [MemoryNote]) {
        if notes.is_empty() {
            return;
        }
        let ids: Vec<MemoryId> = notes.iter().map(|n| n.id.clone()).collect();
        let contested = self.contested_set(&ids).await.unwrap_or_default();
        for n in notes.iter_mut() {
            n.contested = contested.contains(&n.id);
        }
    }

    /// Re-embed up to `limit` ACTIVE memories whose stored
    /// `(embedding_model, embedding_input_version)` stamp is stale relative to
    /// the current embedder + composition version (Feature A, spec §8).
    ///
    /// Cross-namespace maintenance (like the evolution jobs): the engine's bound
    /// namespace does NOT restrict the scan, so a single `reembed` converges the
    /// whole corpus. For each candidate it recomputes the composite
    /// [`crate::embed_input::embedding_input`], embeds it, and replaces the
    /// vector + stamp through the single writer. A fingerprint captured before
    /// embedding must still match the live row inside that write transaction;
    /// an interleaved input edit is skipped without erasing its stale marker.
    ///
    /// Bounded and idempotent: candidates are exactly the rows whose stamp
    /// differs from current, so a row already at `(model, version)` is never
    /// scanned, and a second run over unchanged data writes nothing (returns
    /// `changed == 0`). Fail-safe per row: an embedding or write failure is
    /// logged and counted as `skipped` (retried on the next run), never fatal.
    /// Returns `(scanned, changed, skipped)`.
    ///
    /// Scope: `reembed` converges *vectors* only. Similarity-derived graph links
    /// created at `remember` time are NOT regenerated here, so the graph leg of
    /// `recall` may still reflect pre-reembed neighborhoods until links are rebuilt.
    /// Link evolution on re-embed (A-MEM's "evolve-and-re-embed neighbors") is
    /// deferred to P6; the graph term is a minor 0.10-weight signal and links decay
    /// independently, so vector convergence is sufficient for P5's transition.
    pub async fn reembed(&self, limit: usize) -> rb_types::Result<(u64, u64, u64)> {
        let model = self.embedder.model_id().to_string();
        let input_version = crate::embed_input::EMBEDDING_INPUT_VERSION.to_string();

        let candidates = self
            .backend
            .memories_for_reembed(model.clone(), input_version.clone(), limit)
            .await?;

        let mut scanned: u64 = 0;
        let mut changed: u64 = 0;
        let mut skipped: u64 = 0;

        for note in candidates {
            scanned += 1;
            // Reembed converges stored vectors => EmbedKind::Document (W1.4).
            let expected_input = rb_types::EmbeddingInputFingerprint::from(&note);
            let input = crate::embed_input::embedding_input(&note);
            let embedding = match self.embedder.embed(&[input], EmbedKind::Document).await {
                Ok(mut v) => match v.pop() {
                    Some(emb) => emb,
                    None => {
                        tracing::warn!(memory_id = %note.id, "reembed: embedder returned no vector; skipping");
                        skipped += 1;
                        continue;
                    }
                },
                Err(e) => {
                    tracing::warn!(error = %e, memory_id = %note.id, "reembed: embed failed; will retry next run");
                    skipped += 1;
                    continue;
                }
            };
            match self
                .backend
                .update_vector(
                    note.id.clone(),
                    embedding,
                    model.clone(),
                    input_version.clone(),
                    expected_input,
                )
                .await
            {
                Ok(()) => changed += 1,
                Err(e) => {
                    tracing::warn!(error = %e, memory_id = %note.id, "reembed: vector update failed; will retry next run");
                    skipped += 1;
                }
            }
        }

        Ok((scanned, changed, skipped))
    }

    /// Fetch a single memory by id in the engine namespace.
    pub async fn get(&self, id: MemoryId) -> rb_types::Result<Option<MemoryNote>> {
        let mut found = self.get_scoped(id.clone()).await?;
        if let Some(note) = found.as_mut() {
            // Surface the contested flag on the get payload (Feature C, fail-open).
            let contested = self.contested_set(std::slice::from_ref(&id)).await;
            note.contested = contested.is_some_and(|set| set.contains(&id));
            if let Err(e) = self.backend.record_access(id.clone()).await {
                tracing::debug!(error = %e, memory_id = %id, "record_access failed; ignoring");
            }
        }
        Ok(found)
    }

    /// Namespace-scoped read that does NOT record an access, unlike [`get`](Self::get).
    /// Used by internal maintenance (W3.1 write-time near-dup suppression) that
    /// must inspect a memory's provenance without polluting its access /
    /// usefulness signal — `access_count` is the "returned by recall" signal
    /// (W3.7), so an automatic scan must never inflate it.
    pub async fn peek(&self, id: MemoryId) -> rb_types::Result<Option<MemoryNote>> {
        self.get_scoped(id).await
    }

    /// List memories in the engine namespace, most-recent first, filtered by
    /// the unified [`rb_types::RecallFilter`] (PRD 2026-07-02 search-filter
    /// parity). EVERY dimension — metadata, anchors, AND the contested
    /// tri-state — is honored by the backend's bounded query (SQL on the real
    /// store), so `limit` fills with actual matches no matter how deep they
    /// sit; a backend error under a contested filter fails the list
    /// (fail-closed — never silently unfiltered results).
    pub async fn list(
        &self,
        filter: &rb_types::RecallFilter,
        limit: usize,
    ) -> rb_types::Result<Vec<MemoryNote>> {
        Self::ensure_filter_supported(filter)?;
        if filter.as_of.is_some_and(|at| at > self.now()) {
            return Err(rb_types::Error::InvalidArgument(
                "as_of cannot be in the future".to_string(),
            ));
        }
        let mut notes = self
            .backend
            .list(self.namespace.clone(), filter.clone(), limit)
            .await?;
        if let Some(want_contested) = filter.contested {
            // The backend already guaranteed every returned row satisfies the
            // contested filter; stamp the flag from that same guarantee so
            // filter and flag can never disagree.
            for n in &mut notes {
                n.contested = want_contested;
            }
            return Ok(notes);
        }
        // Annotate the contested flag on list result rows (Feature C, fail-open).
        self.annotate_contested(&mut notes).await;
        Ok(notes)
    }

    /// One page of a recording-time point-in-time list (Vikunja #102):
    /// the rows whose membership predicate holds at `filter.as_of`, ordered
    /// by `(created_at, memory_id)` ascending, after `filter.as_of_after`
    /// when set. Fetches one row past `limit` so the returned [`AsOfPage`]
    /// can say `truncated` honestly and carry the `next_after` cursor — an
    /// audit must never look complete when it is not.
    ///
    /// [`AsOfPage`]: rb_types::AsOfPage
    pub async fn list_as_of(
        &self,
        filter: &rb_types::RecallFilter,
        limit: usize,
    ) -> rb_types::Result<(Vec<MemoryNote>, rb_types::AsOfPage)> {
        let Some(as_of) = filter.as_of else {
            return Err(rb_types::Error::InvalidArgument(
                "list_as_of requires filter.as_of".to_string(),
            ));
        };
        if limit == 0 {
            return Err(rb_types::Error::InvalidArgument(
                "an as_of list needs a limit of at least 1 so its cursor can advance".to_string(),
            ));
        }
        let mut notes = self.list(filter, limit.saturating_add(1)).await?;
        let next_after = if notes.len() > limit {
            notes.truncate(limit);
            notes.last().map(|last| rb_types::AsOfCursor {
                created_at: last.created_at,
                memory_id: last.id.clone(),
            })
        } else {
            None
        };
        Ok((notes, rb_types::AsOfPage::recorded(as_of, next_after)))
    }

    /// Expand the graph around `id` to `depth` hops and fetch the connected notes.
    pub async fn graph(&self, id: MemoryId, depth: u8) -> rb_types::Result<Vec<MemoryNote>> {
        let Some(anchor) = self.get_scoped(id.clone()).await? else {
            return Ok(Vec::new());
        };
        if !self.active_in_namespace(&anchor) {
            return Ok(Vec::new());
        }
        let ids = self
            .backend
            .graph(self.namespace.clone(), id, depth)
            .await?;
        let mut notes = Vec::with_capacity(ids.len());
        for (nid, _hops) in ids {
            if let Some(note) = self.get_scoped(nid).await? {
                if !self.active_in_namespace(&note) {
                    continue;
                }
                notes.push(note);
            }
        }
        Ok(notes)
    }

    /// Apply a partial update to an existing memory.
    pub async fn update(
        &self,
        id: MemoryId,
        mut updates: rb_types::MemoryUpdates,
    ) -> rb_types::Result<()> {
        if let Some(Some(key)) = &mut updates.choice_key {
            *key = rb_types::normalize_choice_key(key)?;
        }
        if updates.content.is_some() {
            // Validation-class error: error_map forwards the message verbatim so
            // MCP clients see actionable guidance instead of "internal error".
            return Err(rb_types::Error::InvalidArgument(
                "content updates are not supported; create a new memory so embeddings stay consistent"
                    .to_string(),
            ));
        }
        if let Some(importance) = updates.importance {
            rb_types::validate_importance(importance)?;
        }
        if let Some(confidence) = updates.confidence {
            rb_types::validate_confidence(confidence)?;
        }
        if self.get_scoped(id.clone()).await?.is_none() {
            return Err(rb_types::Error::NotFound(id));
        }
        self.backend
            .update(self.namespace.clone(), id, updates)
            .await
    }

    /// Create an explicit link between two memories in this namespace (W2.2:
    /// the user-facing producer for `contradicts` — the read side already
    /// surfaces `contested` from active contradicts edges). Fail-closed
    /// validation: self-links and duplicate `(from, to, type)` edges are
    /// validation-class errors; both endpoints must exist in the caller's
    /// namespace. A user-asserted link carries full strength (1.0).
    pub async fn link(
        &self,
        from: MemoryId,
        to: MemoryId,
        link_type: rb_types::LinkType,
        reason: Option<String>,
    ) -> rb_types::Result<()> {
        if from == to {
            return Err(rb_types::Error::InvalidArgument(
                "cannot link a memory to itself".to_string(),
            ));
        }
        if link_type == rb_types::LinkType::Supersedes {
            // A bare supersedes edge would bypass the atomic supersede
            // machinery (which also stamps `superseded_by` on the old row).
            return Err(rb_types::Error::InvalidArgument(
                "supersedes links are created by storing a replacement memory, \
                 not by linking; use a new memory that supersedes the old one"
                    .to_string(),
            ));
        }
        let source = self
            .get_scoped(from.clone())
            .await?
            .ok_or_else(|| rb_types::Error::NotFound(from.clone()))?;
        let Some(target) = self.get_scoped(to.clone()).await? else {
            return Err(rb_types::Error::NotFound(to));
        };
        // Provenance points at what was actually read. A memory that is
        // already archived is not something a new memory was derived from in
        // any way review can act on: its retirement predates the link, so
        // dependency review would never list the dependent for it.
        if link_type == rb_types::LinkType::DerivedFrom && target.archived_at.is_some() {
            return Err(rb_types::Error::InvalidArgument(format!(
                "cannot record derived_from to {to}: it is archived"
            )));
        }
        if source
            .links
            .iter()
            .any(|l| l.target_id == to && l.link_type == link_type)
        {
            return Err(rb_types::Error::InvalidArgument(
                link_type.duplicate_message(&from, &to),
            ));
        }
        self.backend
            .add_link(rb_types::MemoryLink {
                source_id: from,
                target_id: to,
                link_type,
                strength: 1.0,
                reason: reason.unwrap_or_else(|| "user-asserted".to_string()),
                created_at: chrono::Utc::now(),
            })
            .await
    }

    /// Record a usefulness-feedback event for a memory in this namespace (W3.7
    /// / F37): the explicit usefulness/correctness signal `access_count` is not
    /// (it counts "returned", not "useful"). Verifies `id` lives in the engine's
    /// namespace (fail-closed `NotFound`), then records the event and nudges the
    /// trust prior through the backend. `provenance` supplies the giver
    /// (`origin_user`) for the W5c per-author trust rollup. Returns the memory's
    /// `confidence` after the bounded nudge.
    pub async fn feedback(
        &self,
        id: MemoryId,
        kind: rb_types::FeedbackKind,
        provenance: &Provenance,
    ) -> rb_types::Result<f32> {
        // Feedback targets a LIVE, recallable memory: recall never returns
        // archived rows, so an archived target is a caller error. Reject it
        // (NotFound) via the `active_in_namespace` check `graph` uses — distinct
        // from `update`/`link`, whose metadata edits remain valid on archived
        // rows. This also avoids a pointless confidence nudge + `Updated` event
        // on a soft-deleted memory.
        let active = self
            .get_scoped(id.clone())
            .await?
            .as_ref()
            .is_some_and(|note| self.active_in_namespace(note));
        if !active {
            return Err(rb_types::Error::NotFound(id));
        }
        self.backend
            .record_feedback(
                self.namespace.clone(),
                id,
                kind,
                provenance.origin_user.clone(),
            )
            .await
    }

    /// Soft-delete (archive) a memory. Spec §12: delete == soft archive.
    pub async fn delete(&self, id: MemoryId) -> rb_types::Result<()> {
        if self.get_scoped(id.clone()).await?.is_none() {
            return Err(rb_types::Error::NotFound(id));
        }
        self.backend.archive(self.namespace.clone(), id).await
    }

    /// Read bounded repository state off the async runtime; persistent clients
    /// must not keep the repository state from their initial handshake.
    async fn current_repo_snapshot(&self) -> Option<rb_types::RepoSnapshot> {
        let provider = self.repo_state.as_ref()?.clone();
        tokio::task::spawn_blocking(move || provider.snapshot())
            .await
            .ok()
            .flatten()
    }

    /// Stored anchor observations for those of `notes` that carry a hashed
    /// file anchor. Skipped (empty) when the repository state cannot make an
    /// observation trustworthy anyway: unresolved HEAD or a dirty worktree.
    async fn observations_for<'a>(
        &self,
        notes: impl Iterator<Item = &'a MemoryNote>,
        snapshot: Option<&rb_types::RepoSnapshot>,
    ) -> rb_types::Result<std::collections::HashMap<MemoryId, Vec<rb_types::RecordedObservation>>>
    {
        if !snapshot.is_some_and(|s| s.head.is_some() && s.clean_worktree) {
            return Ok(Default::default());
        }
        let ids: Vec<MemoryId> = notes
            .filter(|note| note.anchors.iter().any(rb_types::MemoryAnchor::is_hashed))
            .map(|note| note.id.clone())
            .collect();
        if ids.is_empty() {
            return Ok(Default::default());
        }
        self.backend
            .anchor_observations(self.namespace.clone(), ids)
            .await
    }

    /// Current eligible decisions, constraints and preferences, never activity.
    /// Validate both generation and repository state around every constituent
    /// read; an observed fingerprint after a read alone is not consistency.
    pub async fn context(&self) -> rb_types::Result<rb_types::ProjectContext> {
        for _ in 0..3 {
            let before = self
                .backend
                .corpus_snapshot(self.namespace.clone())
                .await?
                .ok_or_else(|| rb_types::Error::Storage("context freshness unavailable".into()))?;
            let repo_before = self.current_repo_snapshot().await;
            let mut memories = self
                .backend
                .list(
                    self.namespace.clone(),
                    rb_types::RecallFilter {
                        types: vec![
                            rb_types::MemoryType::Constraint,
                            rb_types::MemoryType::ArchitectureDecision,
                            rb_types::MemoryType::Preference,
                        ],
                        recall_eligible: true,
                        ..Default::default()
                    },
                    50,
                )
                .await?;
            let ids = memories.iter().map(|m| m.id.clone()).collect();
            // Context must not silently lose a dispute warning on lookup error.
            let contested = self
                .backend
                .active_contradicts(self.namespace.clone(), ids)
                .await?;
            for memory in &mut memories {
                memory.contested = contested.contains(&memory.id);
            }
            // Load the observations BEFORE the closing repository read, so a
            // HEAD that moves while they load fails the comparison below and
            // retries; the verdicts are then never tied to a state older
            // than the one reported.
            let observations = self
                .observations_for(memories.iter(), repo_before.as_ref())
                .await?;
            let dependency_reviews = self
                .backend
                .pending_dependency_reviews(
                    self.namespace.clone(),
                    memories.iter().map(|m| m.id.clone()).collect(),
                )
                .await?;
            let repo_after = self.current_repo_snapshot().await;
            let after = self.backend.corpus_snapshot(self.namespace.clone()).await?;
            if after != Some(before) || repo_before != repo_after {
                continue;
            }
            return Ok(rb_types::ProjectContext {
                stable: memories
                    .into_iter()
                    .map(|memory| {
                        let stale = rb_types::staleness_reason(
                            &memory.anchors,
                            observations.get(&memory.id).map_or(&[], Vec::as_slice),
                            repo_after.as_ref(),
                        )
                        .is_some();
                        let pending = dependency_reviews.contains(&memory.id);
                        let entry =
                            rb_types::ContextEntry::from_memory(memory, stale, repo_after.as_ref());
                        if pending {
                            entry.with_dependency_review()
                        } else {
                            entry
                        }
                    })
                    .collect(),
                snapshot: Some(before),
                repo_state: repo_after,
            });
        }
        Err(rb_types::Error::StalePlan(
            "project context changed while reading; refresh again".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::test_support::MockBackend;
    use rb_embed::DeterministicProvider;
    use rb_types::{MemoryType, Namespace};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn engine() -> MemoryEngine<MockBackend, DeterministicProvider> {
        MemoryEngine::new(
            MockBackend::default(),
            DeterministicProvider::new(16),
            Namespace::Project("rb".into()),
        )
    }

    fn input(content: &str, importance: u8) -> RememberInput {
        RememberInput {
            legacy_unknown: false,
            content: content.to_string(),
            context: None,
            memory_type: MemoryType::Insight,
            importance,
            keywords: Vec::new(),
            tags: Vec::new(),
            related_files: Vec::new(),
            human_curated: false,
            // No explicit prior: the engine applies the 1.0 baseline and an
            // enricher (when present) may fill it.
            confidence: None,
            provenance: Provenance::default(),
            anchors: Vec::new(),
            // Direct engine caller: no daemon-derivation, the compose seam
            // applies the channel's context default (agent_attested).
            trust_class: None,
            choice_key: None,
        }
    }

    #[tokio::test]
    async fn choice_key_rejects_invalid_writes_and_update_preserves_sets_or_clears() {
        let eng = engine();
        let mut invalid = input("bad key", 5);
        invalid.choice_key = Some("x".repeat(90));
        assert!(matches!(
            eng.remember(invalid).await,
            Err(rb_types::Error::InvalidArgument(_))
        ));
        assert_eq!(eng.backend.count(), 0);

        let id = eng.remember(input("use reqwest", 5)).await.unwrap();
        let update = |choice_key| rb_types::MemoryUpdates {
            choice_key,
            ..Default::default()
        };
        eng.update(id.clone(), update(Some(Some(" HTTP Client ".into()))))
            .await
            .unwrap();
        eng.update(id.clone(), update(None)).await.unwrap();
        assert!(matches!(
            eng.update(id.clone(), update(Some(Some("bad!".into()))))
                .await,
            Err(rb_types::Error::InvalidArgument(_))
        ));
        let filter = rb_types::RecallFilter {
            choice_key: Some("HTTP_Client".into()),
            ..Default::default()
        };
        let notes = eng.list(&filter, 1).await.unwrap();
        assert_eq!(notes[0].choice_key.as_deref(), Some("http-client"));
        eng.update(id, update(Some(None))).await.unwrap();
        assert!(eng.list(&filter, 1).await.unwrap().is_empty());
    }

    /// Vikunja #102 (#88 test 13, engine half): `list_as_of` fetches one row
    /// past the limit, so a full page says `truncated` with a cursor at its
    /// last row, the final page does not, and every member is seen once.
    #[tokio::test]
    async fn list_as_of_reports_truncation_and_pages_with_its_cursor() {
        let eng = engine();
        let base = 1_782_864_000;
        let ids = seed_notes(&eng, 25, |i, note| {
            note.created_at = chrono::DateTime::from_timestamp(base + (i as i64 % 4), 0).unwrap();
            // Archived after T: still a member as of T.
            if i == 3 {
                note.archived_at = chrono::DateTime::from_timestamp(base + 100, 0);
            }
        })
        .await;
        let mut filter = rb_types::RecallFilter {
            as_of: chrono::DateTime::from_timestamp(base + 50, 0),
            ..Default::default()
        };
        let mut seen = Vec::new();
        let mut truncated_pages = 0;
        loop {
            let (rows, page) = eng.list_as_of(&filter, 10).await.unwrap();
            assert_eq!(page.temporal_basis, rb_types::TemporalBasis::Recorded);
            seen.extend(rows.iter().map(|n| n.id.clone()));
            let Some(cursor) = page.next_after else {
                assert!(!page.truncated);
                break;
            };
            truncated_pages += 1;
            assert!(page.truncated);
            assert_eq!(rows.len(), 10);
            assert_eq!(cursor.memory_id, rows.last().unwrap().id);
            filter.as_of_after = Some(cursor);
        }
        assert_eq!(truncated_pages, 2);
        // The MockBackend mirrors the store's keyset order exactly: pages
        // concatenate to one ascending (created_at, id) sequence.
        let order: Vec<_> = seen
            .iter()
            .map(|id| {
                let note = eng.backend().notes.lock().unwrap()[id].clone();
                (note.created_at.timestamp(), id.to_string())
            })
            .collect();
        let mut sorted = order.clone();
        sorted.sort();
        assert_eq!(order, sorted, "ascending (created_at, memory_id)");
        let mut want = ids;
        want.sort_by_key(ToString::to_string);
        let mut got = seen.clone();
        got.sort_by_key(ToString::to_string);
        got.dedup();
        assert_eq!(got.len(), seen.len(), "no duplicates");
        assert_eq!(got, want, "every member exactly once");

        // An exactly-full last page is not truncated (the +1 probe is empty).
        let exact = rb_types::RecallFilter {
            as_of: chrono::DateTime::from_timestamp(base + 50, 0),
            ..Default::default()
        };
        let (_, page) = eng.list_as_of(&exact, 25).await.unwrap();
        assert!(!page.truncated && page.next_after.is_none());
        assert!(eng.list_as_of(&exact, 0).await.is_err());
        assert!(eng
            .list_as_of(&rb_types::RecallFilter::default(), 5)
            .await
            .is_err());
    }

    /// Vikunja #102 (PR #109 review): an unpinned `remember` and
    /// `remember_superseding` route through the backend's `*_recorded_now`
    /// writes, so the backend stamps recording time at its transaction.
    #[tokio::test]
    async fn remember_routes_fresh_writes_through_recorded_now() {
        let eng = engine();
        let old = eng.remember(input("the decision is RRF", 6)).await.unwrap();
        eng.remember_superseding(input("the decision is Linear", 6), old, false)
            .await
            .unwrap();
        assert_eq!(
            eng.backend().recorded_now_writes.load(Ordering::SeqCst),
            2,
            "both fresh writes take the recorded-now path"
        );
    }

    /// A pinned clock (eval determinism) keeps the composed, pinned stamps:
    /// the plain writes, never the recorded-now ones.
    #[tokio::test]
    async fn pinned_clock_remember_keeps_the_pinned_stamps() {
        let pinned = chrono::DateTime::from_timestamp(1_782_864_000, 0).unwrap();
        let eng = engine().with_fixed_now(pinned);
        let old = eng.remember(input("the decision is RRF", 6)).await.unwrap();
        let new = eng
            .remember_superseding(input("the decision is Linear", 6), old.clone(), false)
            .await
            .unwrap();
        assert_eq!(eng.backend().recorded_now_writes.load(Ordering::SeqCst), 0);
        for id in [&old, &new] {
            assert_eq!(eng.backend().note_of(id).unwrap().created_at, pinned);
        }
        // The supersede itself bumps the OLD row's updated_at; the new row
        // keeps both pinned write stamps.
        assert_eq!(eng.backend().note_of(&new).unwrap().updated_at, pinned);
    }

    /// #88 test 8, engine half: ranked recall refuses `as_of` (archived rows
    /// have no vectors) rather than silently dropping a channel.
    #[tokio::test]
    async fn recall_rejects_as_of() {
        let eng = engine();
        let filter = rb_types::RecallFilter {
            as_of: chrono::DateTime::from_timestamp(1_782_864_000, 0),
            ..Default::default()
        };
        let err = eng.recall_with_status("q", 5, &filter).await.unwrap_err();
        assert!(
            matches!(&err, rb_types::Error::InvalidArgument(m) if m.contains("list only")),
            "{err:?}"
        );
    }

    /// Store `n` notes shaped by `shape(i, note)` through the backend directly
    /// (bypassing `remember` so tests control confidence/provenance/timestamps).
    async fn seed_notes(
        eng: &MemoryEngine<MockBackend, DeterministicProvider>,
        n: usize,
        shape: impl Fn(usize, &mut rb_types::MemoryNote),
    ) -> Vec<MemoryId> {
        let mut ids = Vec::new();
        for i in 0..n {
            let mut note = rb_types::MemoryNote::new(
                Namespace::Project("rb".into()),
                format!("seeded searchable content {i}"),
                MemoryType::Insight,
                5,
            );
            shape(i, &mut note);
            ids.push(note.id.clone());
            eng.backend().insert_note(note);
        }
        ids
    }

    fn only(filter: rb_types::RecallFilter) -> rb_types::RecallFilter {
        filter
    }

    #[tokio::test]
    async fn recall_filters_by_confidence_range() {
        let eng = engine();
        let ids = seed_notes(&eng, 3, |i, note| {
            note.confidence = [0.2f32, 0.6, 0.95][i];
        })
        .await;
        let results = eng
            .recall(
                "seeded",
                10,
                &only(rb_types::RecallFilter {
                    min_confidence: Some(0.5),
                    max_confidence: Some(0.8),
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let got: Vec<MemoryId> = results.iter().map(|r| r.memory.id.clone()).collect();
        assert_eq!(got, vec![ids[1].clone()]);
    }

    #[tokio::test]
    async fn recall_filters_by_created_at_window() {
        let eng = engine();
        let t0 = chrono::Utc::now();
        let ids = seed_notes(&eng, 3, |i, note| {
            note.created_at = t0 - chrono::Duration::days([10, 3, 0][i]);
        })
        .await;
        let results = eng
            .recall(
                "seeded",
                10,
                &only(rb_types::RecallFilter {
                    since: Some(t0 - chrono::Duration::days(5)),
                    until: Some(t0 - chrono::Duration::days(1)),
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let got: Vec<MemoryId> = results.iter().map(|r| r.memory.id.clone()).collect();
        assert_eq!(got, vec![ids[1].clone()]);
    }

    #[tokio::test]
    async fn recall_filters_by_source() {
        let eng = engine();
        let ids = seed_notes(&eng, 3, |i, note| {
            note.origin_source =
                [Some("hook".to_string()), Some("cli".to_string()), None][i].clone();
        })
        .await;
        let results = eng
            .recall(
                "seeded",
                10,
                &only(rb_types::RecallFilter {
                    sources: vec!["hook".to_string(), "mcp".to_string()],
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let got: Vec<MemoryId> = results.iter().map(|r| r.memory.id.clone()).collect();
        assert_eq!(got, vec![ids[0].clone()]);
    }

    #[tokio::test]
    async fn recall_filters_by_importance_range() {
        let eng = engine();
        let ids = seed_notes(&eng, 3, |i, note| {
            note.importance = [2, 5, 9][i];
        })
        .await;
        let results = eng
            .recall(
                "seeded",
                10,
                &only(rb_types::RecallFilter {
                    min_importance: Some(4),
                    max_importance: Some(6),
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let got: Vec<MemoryId> = results.iter().map(|r| r.memory.id.clone()).collect();
        assert_eq!(got, vec![ids[1].clone()]);
    }

    #[tokio::test]
    async fn recall_contested_filter_selects_by_contested_state() {
        let eng = engine();
        let ids = seed_notes(&eng, 3, |_, _| {}).await;
        // ids[0] <-> ids[1] contradict each other; ids[2] is uncontested.
        eng.backend().link_contradicts(&ids[0], &ids[1]);

        let contested_only = eng
            .recall(
                "seeded",
                10,
                &only(rb_types::RecallFilter {
                    contested: Some(true),
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let mut got: Vec<MemoryId> = contested_only.iter().map(|r| r.memory.id.clone()).collect();
        got.sort_by_key(std::string::ToString::to_string);
        let mut expected = vec![ids[0].clone(), ids[1].clone()];
        expected.sort_by_key(std::string::ToString::to_string);
        assert_eq!(got, expected);
        assert!(
            contested_only.iter().all(|r| r.memory.contested),
            "filtered-to-contested results must carry the contested flag"
        );

        let uncontested_only = eng
            .recall(
                "seeded",
                10,
                &only(rb_types::RecallFilter {
                    contested: Some(false),
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let got: Vec<MemoryId> = uncontested_only
            .iter()
            .map(|r| r.memory.id.clone())
            .collect();
        assert_eq!(got, vec![ids[2].clone()]);
        assert!(uncontested_only.iter().all(|r| !r.memory.contested));
        // Per query: two filtered channels, graph seed, hydrated candidates.
        // Final annotations must reuse the mandatory candidate answer.
        assert_eq!(eng.backend().dispute_reads.load(Ordering::SeqCst), 8);
    }

    #[tokio::test]
    async fn recall_contested_filter_fails_closed_on_lookup_error() {
        // The contested ANNOTATION is fail-open (best-effort enrichment), but a
        // contested FILTER must fail closed: silently returning unfiltered
        // results would violate the query.
        let eng = engine();
        seed_notes(&eng, 1, |_, _| {}).await;
        eng.backend().set_fail_contradicts(true);
        let err = eng
            .recall(
                "seeded",
                10,
                &only(rb_types::RecallFilter {
                    contested: Some(true),
                    ..Default::default()
                }),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, rb_types::Error::Storage(_)));
    }

    #[tokio::test]
    async fn recall_state_filter_reaches_archived_memories() {
        let eng = engine();
        let t0 = chrono::Utc::now();
        let ids = seed_notes(&eng, 2, |i, note| {
            if i == 1 {
                note.archived_at = Some(t0);
            }
        })
        .await;

        // Default scope stays active-only.
        let active = eng
            .recall("seeded", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        let got: Vec<MemoryId> = active.iter().map(|r| r.memory.id.clone()).collect();
        assert_eq!(got, vec![ids[0].clone()]);

        // state=archived surfaces ONLY the archived memory (keyword channel).
        let archived = eng
            .recall(
                "seeded",
                10,
                &only(rb_types::RecallFilter {
                    state: rb_types::MemoryState::Archived,
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let got: Vec<MemoryId> = archived.iter().map(|r| r.memory.id.clone()).collect();
        assert_eq!(got, vec![ids[1].clone()]);

        // state=all surfaces both.
        let all = eng
            .recall(
                "seeded",
                10,
                &only(rb_types::RecallFilter {
                    state: rb_types::MemoryState::All,
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        assert_eq!(all.len(), 2);
    }

    fn file_anchor_filter(path: &str) -> rb_types::RecallFilter {
        rb_types::RecallFilter {
            anchors: vec![rb_types::AnchorFilter {
                kind: rb_types::AnchorKind::File,
                value: path.to_string(),
            }],
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn remember_persists_anchors_and_recall_filters_by_them() {
        // The PRD acceptance criterion end-to-end at the engine layer: a
        // memory stored with a file anchor is returned by recall filtered to
        // that file, and absent when filtered to a different file.
        let eng = engine();
        let mut anchored_input = input("anchored decision about the server", 7);
        anchored_input.anchors = vec![
            rb_types::MemoryAnchor::parse_file_spec("src/server.rs:10-40").unwrap(),
            rb_types::MemoryAnchor::new(rb_types::AnchorKind::Symbol, "Server::run").unwrap(),
        ];
        let anchored_id = eng.remember(anchored_input).await.unwrap();
        let _plain_id = eng
            .remember(input("plain decision about the server", 7))
            .await
            .unwrap();

        let stored = eng.get(anchored_id.clone()).await.unwrap().unwrap();
        assert_eq!(stored.anchors.len(), 2, "anchors persist through remember");

        let hits = eng
            .recall("server", 10, &file_anchor_filter("src/server.rs"))
            .await
            .unwrap();
        assert_eq!(
            hits.iter().map(|r| r.memory.id.clone()).collect::<Vec<_>>(),
            vec![anchored_id.clone()],
            "recall scoped to the anchored file returns ONLY the anchored memory"
        );
        let misses = eng
            .recall("server", 10, &file_anchor_filter("src/other.rs"))
            .await
            .unwrap();
        assert!(misses.is_empty(), "a different file matches nothing");
    }

    #[tokio::test]
    async fn recall_composes_anchor_and_metadata_filters() {
        let eng = engine();
        let anchor = rb_types::MemoryAnchor::parse_file_spec("src/a.rs").unwrap();
        let ids = seed_notes(&eng, 3, |i, note| {
            if i < 2 {
                note.anchors = vec![anchor.clone()];
            }
            note.importance = if i == 0 { 8 } else { 3 };
        })
        .await;
        let mut filter = file_anchor_filter("./src/a.rs"); // normalization applies
        filter.min_importance = Some(7);
        let results = eng.recall("seeded", 10, &filter).await.unwrap();
        assert_eq!(
            results
                .iter()
                .map(|r| r.memory.id.clone())
                .collect::<Vec<_>>(),
            vec![ids[0].clone()],
            "anchor + min-importance must compose (only note 0 satisfies both)"
        );
    }

    #[tokio::test]
    async fn unsupported_decision_backend_never_falls_back_to_an_ordinary_write() {
        let eng = engine();
        let mut decision = input("Use Postgres", 5);
        decision.choice_key = Some("database/production".into());
        decision.memory_type = MemoryType::ArchitectureDecision;
        decision.context = Some("Requires transactions".into());
        let mut file = rb_types::MemoryAnchor::parse_file_spec("src/db.rs").unwrap();
        file.file_hash = Some("a".repeat(64));
        decision.anchors.push(file);
        let key = rb_types::RequestKey::new("create".into(), b"decision").unwrap();
        assert!(matches!(eng.remember_decision(decision, None, key).await,
            Err(rb_types::Error::InvalidArgument(m)) if m.contains("decision")));
        assert!(eng
            .list(&rb_types::RecallFilter::default(), 10)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn a_backend_without_a_request_ledger_refuses_keyed_writes() {
        // The mock backend keeps the trait defaults: no ledger. A keyed
        // write must be refused, not stored as if it were idempotent.
        let eng = engine();
        let key = rb_types::RequestKey::new("r1".into(), b"args").unwrap();
        let err = eng
            .remember_keyed(input("keyed", 5), None, key)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, rb_types::Error::InvalidArgument(m) if m.contains("request ids")),
            "expected the unsupported-backend refusal, got {err:?}"
        );
        assert!(eng
            .list(&rb_types::RecallFilter::default(), 10)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn remember_rejects_invalid_anchors_fail_closed() {
        let eng = engine();
        let mut bad = input("bad anchor", 5);
        bad.anchors = vec![rb_types::MemoryAnchor {
            file_hash: None,
            range_hash: None,
            kind: rb_types::AnchorKind::Commit,
            value: "abc".into(),
            start_line: Some(3), // lines are file-only
            end_line: None,
        }];
        let err = eng.remember(bad).await.unwrap_err();
        assert!(
            matches!(err, rb_types::Error::InvalidArgument(_)),
            "expected InvalidArgument, got {err:?}"
        );
        assert_eq!(eng.backend().count(), 0, "nothing may be stored");
    }

    #[tokio::test]
    async fn recall_rejects_empty_anchor_filter_values() {
        let eng = engine();
        let err = eng
            .recall("q", 10, &file_anchor_filter("   "))
            .await
            .unwrap_err();
        assert!(
            matches!(err, rb_types::Error::InvalidArgument(_)),
            "expected InvalidArgument, got {err:?}"
        );
    }

    #[tokio::test]
    async fn recall_rejects_invalid_filter_bounds() {
        let eng = engine();
        let err = eng
            .recall(
                "q",
                10,
                &only(rb_types::RecallFilter {
                    min_confidence: Some(0.9),
                    max_confidence: Some(0.1),
                    ..Default::default()
                }),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, rb_types::Error::InvalidArgument(_)));
    }

    #[tokio::test]
    async fn recall_filters_compose_across_dimensions() {
        let eng = engine();
        let t0 = chrono::Utc::now();
        let ids = seed_notes(&eng, 4, |i, note| {
            // Only note 0 satisfies ALL three legs.
            note.origin_source = Some(if i == 2 { "cli" } else { "hook" }.to_string());
            note.importance = if i == 3 { 3 } else { 8 };
            note.created_at = if i == 1 {
                t0 - chrono::Duration::days(30)
            } else {
                t0
            };
        })
        .await;
        let results = eng
            .recall(
                "seeded",
                10,
                &only(rb_types::RecallFilter {
                    sources: vec!["hook".to_string()],
                    min_importance: Some(7),
                    since: Some(t0 - chrono::Duration::days(7)),
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let got: Vec<MemoryId> = results.iter().map(|r| r.memory.id.clone()).collect();
        assert_eq!(got, vec![ids[0].clone()]);
    }

    #[tokio::test]
    async fn list_honors_the_unified_filter() {
        let eng = engine();
        let ids = seed_notes(&eng, 3, |i, note| {
            note.origin_source = Some(if i == 0 { "hook" } else { "cli" }.to_string());
            note.confidence = [0.9f32, 0.9, 0.2][i];
        })
        .await;
        let listed = eng
            .list(
                &only(rb_types::RecallFilter {
                    sources: vec!["hook".to_string()],
                    min_confidence: Some(0.5),
                    ..Default::default()
                }),
                10,
            )
            .await
            .unwrap();
        let got: Vec<MemoryId> = listed.iter().map(|n| n.id.clone()).collect();
        assert_eq!(got, vec![ids[0].clone()]);
    }

    #[tokio::test]
    async fn list_contested_filter_selects_by_contested_state() {
        let eng = engine();
        let ids = seed_notes(&eng, 3, |_, _| {}).await;
        eng.backend().link_contradicts(&ids[0], &ids[1]);

        let contested = eng
            .list(
                &only(rb_types::RecallFilter {
                    contested: Some(true),
                    ..Default::default()
                }),
                10,
            )
            .await
            .unwrap();
        let mut got: Vec<MemoryId> = contested.iter().map(|n| n.id.clone()).collect();
        got.sort_by_key(std::string::ToString::to_string);
        let mut expected = vec![ids[0].clone(), ids[1].clone()];
        expected.sort_by_key(std::string::ToString::to_string);
        assert_eq!(got, expected);
        assert!(contested.iter().all(|n| n.contested));

        let uncontested = eng
            .list(
                &only(rb_types::RecallFilter {
                    contested: Some(false),
                    ..Default::default()
                }),
                10,
            )
            .await
            .unwrap();
        let got: Vec<MemoryId> = uncontested.iter().map(|n| n.id.clone()).collect();
        assert_eq!(got, vec![ids[2].clone()]);
    }

    #[tokio::test]
    async fn list_contested_filter_fills_limit_beyond_any_bounded_window() {
        // Regression (PR #58 review): 20 uncontested rows are NEWER than the 2
        // contested ones, so an "over-fetch 4x limit then retain" scheme would
        // return nothing for limit=2. Contested filtering belongs to the
        // backend's bounded query; the engine must not re-window it.
        let eng = engine();
        let t0 = chrono::Utc::now();
        let _noise = seed_notes(&eng, 20, |i, note| {
            note.created_at = t0 - chrono::Duration::seconds(i as i64);
        })
        .await;
        let old = seed_notes(&eng, 2, |i, note| {
            note.created_at = t0 - chrono::Duration::seconds(100 + i as i64);
        })
        .await;
        eng.backend().link_contradicts(&old[0], &old[1]);

        let listed = eng
            .list(
                &only(rb_types::RecallFilter {
                    contested: Some(true),
                    ..Default::default()
                }),
                2,
            )
            .await
            .unwrap();
        let got: Vec<MemoryId> = listed.iter().map(|n| n.id.clone()).collect();
        assert_eq!(
            got,
            vec![old[0].clone(), old[1].clone()],
            "limit must fill with contested matches even past a 4x window"
        );
        assert!(listed.iter().all(|n| n.contested));
    }

    #[tokio::test]
    async fn list_honors_anchor_filters() {
        let eng = engine();
        let symbol =
            rb_types::MemoryAnchor::new(rb_types::AnchorKind::Symbol, "Engine::recall").unwrap();
        let ids = seed_notes(&eng, 2, |i, note| {
            if i == 0 {
                note.anchors = vec![symbol.clone()];
            }
        })
        .await;
        let listed = eng
            .list(
                &only(rb_types::RecallFilter {
                    anchors: vec![rb_types::AnchorFilter {
                        kind: rb_types::AnchorKind::Symbol,
                        value: "Engine::recall".into(),
                    }],
                    ..Default::default()
                }),
                10,
            )
            .await
            .unwrap();
        assert_eq!(
            listed.iter().map(|n| n.id.clone()).collect::<Vec<_>>(),
            vec![ids[0].clone()]
        );
    }

    #[tokio::test]
    async fn list_rejects_invalid_bounds() {
        let eng = engine();
        let err = eng
            .list(
                &only(rb_types::RecallFilter {
                    min_importance: Some(9),
                    max_importance: Some(2),
                    ..Default::default()
                }),
                10,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, rb_types::Error::InvalidArgument(_)));
    }

    #[tokio::test]
    async fn remember_stores_note_and_embedding() {
        let eng = engine();
        let id = eng
            .remember(input("single writer over sqlite wal", 7))
            .await
            .unwrap();
        // exactly one note written, with an embedding of provider dim.
        assert_eq!(eng.backend().count(), 1);
        let emb = eng.backend().embedding_of(&id).unwrap();
        assert_eq!(emb.len(), 16);
    }

    #[tokio::test]
    async fn remember_stores_confidence_and_provenance() {
        let eng = engine();
        let mut inp = input("hook capture with provenance", 5);
        inp.confidence = Some(0.7);
        inp.provenance = Provenance {
            origin_user: Some("alice".into()),
            origin_host: Some("devbox".into()),
            origin_agent: Some("claude-code".into()),
            origin_source: Some("hook".into()),
            channel: Some(rb_types::WriteChannel::Hook),
            session_id: Some("s-1".into()),
        };
        let id = eng.remember(inp).await.unwrap();
        let note = eng.get(id).await.unwrap().unwrap();
        assert!((note.confidence - 0.7).abs() < f32::EPSILON);
        assert_eq!(note.origin_user.as_deref(), Some("alice"));
        assert_eq!(note.origin_host.as_deref(), Some("devbox"));
        assert_eq!(note.origin_agent.as_deref(), Some("claude-code"));
        assert_eq!(note.origin_source.as_deref(), Some("hook"));
        assert_eq!(note.session_id.as_deref(), Some("s-1"));
    }

    #[tokio::test]
    async fn remember_rejects_out_of_range_confidence() {
        let eng = engine();
        for bad in [-0.1f32, 1.1, f32::NAN, f32::INFINITY] {
            let mut inp = input("bad confidence", 5);
            inp.confidence = Some(bad);
            let err = eng.remember(inp).await.unwrap_err();
            assert!(
                matches!(err, rb_types::Error::InvalidArgument(_)),
                "confidence {bad} must be InvalidArgument, got {err:?}"
            );
        }
        assert_eq!(eng.backend().count(), 0, "nothing may be written");
    }

    #[tokio::test]
    async fn remember_applies_heuristic_summary_and_keywords() {
        let eng = engine();
        let content = "concurrent readers never block the single dedicated writer thread";
        let id = eng.remember(input(content, 6)).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        // summary defaults to the (trimmed) content since it's < 150 chars.
        assert_eq!(note.summary, content);
        // keywords derived (empty input) — non-empty, lowercased, capped at 5.
        assert!(!note.keywords.is_empty());
        assert!(note.keywords.len() <= 5);
        assert!(note.keywords.iter().all(|k| k == &k.to_lowercase()));
    }

    #[tokio::test]
    async fn remember_preserves_explicit_keywords_and_namespace() {
        let eng = engine();
        let mut inp = input("body text here", 5);
        inp.keywords = vec!["explicit".to_string()];
        inp.tags = vec!["t1".to_string()];
        inp.context = Some("ctx".to_string());
        let id = eng.remember(inp).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        assert_eq!(note.keywords, vec!["explicit".to_string()]);
        assert_eq!(note.tags, vec!["t1".to_string()]);
        assert_eq!(note.context, "ctx");
        // engine enforces its own namespace.
        assert_eq!(note.namespace, Namespace::Project("rb".into()));
    }

    #[tokio::test]
    async fn remember_sets_embedding_model_from_provider() {
        let eng = engine();
        let id = eng.remember(input("model id check", 5)).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        assert_eq!(note.embedding_model, eng.embedder().model_id());
    }

    #[tokio::test]
    async fn remember_stamps_current_embedding_input_version() {
        let eng = engine();
        let id = eng
            .remember(input("composite input stamp", 5))
            .await
            .unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        assert_eq!(
            note.embedding_input_version,
            crate::embed_input::EMBEDDING_INPUT_VERSION
        );
    }

    #[tokio::test]
    async fn remember_embeds_composite_not_raw_content() {
        // The composite (content + keywords + tags + context) differs from raw
        // content, so the stored vector must equal the composite's embedding.
        let eng = engine();
        let mut inp = input("body of the note", 5);
        inp.keywords = vec!["alpha".to_string()];
        inp.tags = vec!["beta".to_string()];
        inp.context = Some("gamma".to_string());
        let id = eng.remember(inp).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        let stored = eng.backend().embedding_of(&id).unwrap();

        let composite = crate::embed_input::embedding_input(&note);
        let expected = DeterministicProvider::new(16)
            .embed(&[composite], EmbedKind::Document)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            stored, expected,
            "stored vector must be the composite embedding"
        );

        // And it must NOT equal the raw-content embedding (composite added signal).
        let raw = DeterministicProvider::new(16)
            .embed(std::slice::from_ref(&note.content), EmbedKind::Document)
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_ne!(stored, raw, "composite differs from raw-content embedding");
    }

    #[tokio::test]
    async fn reembed_on_fresh_corpus_is_a_no_op() {
        // Every note remembered through this engine is already at current stamps,
        // so a reembed scans nothing and writes nothing.
        let eng = engine();
        eng.remember(input("already current one", 5)).await.unwrap();
        eng.remember(input("already current two", 5)).await.unwrap();
        let (scanned, changed, skipped) = eng.reembed(100).await.unwrap();
        assert_eq!((scanned, changed, skipped), (0, 0, 0));
        assert_eq!(eng.backend().update_vector_count(), 0);
    }

    #[tokio::test]
    async fn reembed_updates_stale_rows_then_second_run_is_idempotent() {
        let eng = engine();
        // A stale row: stamped with an old model/version (as if written pre-P5).
        let mut stale = note(
            Namespace::Project("rb".into()),
            "stale content needing reembed",
            MemoryType::Insight,
            5,
            &[],
        );
        stale.embedding_model = "old-model".to_string();
        stale.embedding_input_version = "v1-content-only".to_string();
        let id = stale.id.clone();
        eng.backend().insert_note(stale);

        // First run re-embeds the one stale row.
        let (scanned, changed, skipped) = eng.reembed(100).await.unwrap();
        assert_eq!((scanned, changed, skipped), (1, 1, 0));
        let after = eng.backend().note_of(&id).unwrap();
        assert_eq!(after.embedding_model, eng.embedder().model_id());
        assert_eq!(
            after.embedding_input_version,
            crate::embed_input::EMBEDDING_INPUT_VERSION
        );
        // The vector now exists for the row.
        assert!(eng.backend().embedding_of(&id).is_some());

        // Second run over unchanged data writes nothing (idempotent).
        let (scanned2, changed2, skipped2) = eng.reembed(100).await.unwrap();
        assert_eq!((scanned2, changed2, skipped2), (0, 0, 0));
    }

    #[tokio::test]
    async fn reembed_skips_archived_rows() {
        let eng = engine();
        let mut archived = note(
            Namespace::Project("rb".into()),
            "archived stale row",
            MemoryType::Insight,
            5,
            &[],
        );
        archived.embedding_model = "old-model".to_string();
        archived.embedding_input_version = "v1-content-only".to_string();
        archived.archived_at = Some(chrono::Utc::now());
        eng.backend().insert_note(archived);

        let (scanned, changed, skipped) = eng.reembed(100).await.unwrap();
        assert_eq!((scanned, changed, skipped), (0, 0, 0));
    }

    #[tokio::test]
    async fn reembed_is_fail_safe_per_row_on_write_error() {
        let eng = engine();
        let mut stale = note(
            Namespace::Project("rb".into()),
            "row whose vector update fails",
            MemoryType::Insight,
            5,
            &[],
        );
        stale.embedding_model = "old-model".to_string();
        stale.embedding_input_version = "v1-content-only".to_string();
        eng.backend().insert_note(stale);

        eng.backend().set_fail_update_vector(true);
        // The write error is caught per row: scanned 1, changed 0, skipped 1,
        // and the call still succeeds (never fatal).
        let (scanned, changed, skipped) = eng.reembed(100).await.unwrap();
        assert_eq!((scanned, changed, skipped), (1, 0, 1));
    }

    #[tokio::test]
    async fn reembed_respects_limit() {
        let eng = engine();
        for i in 0..5 {
            let mut stale = note(
                Namespace::Project("rb".into()),
                &format!("stale row {i}"),
                MemoryType::Insight,
                5,
                &[],
            );
            stale.embedding_model = "old-model".to_string();
            stale.embedding_input_version = "v1-content-only".to_string();
            eng.backend().insert_note(stale);
        }
        let (scanned, changed, skipped) = eng.reembed(2).await.unwrap();
        assert_eq!((scanned, changed, skipped), (2, 2, 0));
    }

    #[tokio::test]
    async fn remember_is_deterministic_same_content_same_embedding() {
        let eng = engine();
        let id1 = eng.remember(input("identical content", 5)).await.unwrap();
        let id2 = eng.remember(input("identical content", 5)).await.unwrap();
        assert_ne!(id1, id2); // distinct notes
        assert_eq!(
            eng.backend().embedding_of(&id1),
            eng.backend().embedding_of(&id2)
        ); // deterministic provider => same vector
    }

    struct CountingProvider {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl EmbeddingProvider for CountingProvider {
        fn model_id(&self) -> &str {
            "counting"
        }

        fn dim(&self) -> usize {
            16
        }

        // Counts calls only; the kind is irrelevant to this stub.
        async fn embed(
            &self,
            texts: &[String],
            _kind: EmbedKind,
        ) -> rb_types::Result<Vec<Vec<f32>>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![vec![0.0; 16]; texts.len()])
        }
    }

    /// Records every kind passed to `embed`, in call order, behind an `Arc`
    /// handle so the engine can own the provider while the test reads the log.
    struct KindLoggingProvider {
        kinds: Arc<std::sync::Mutex<Vec<EmbedKind>>>,
    }

    #[async_trait::async_trait]
    impl EmbeddingProvider for KindLoggingProvider {
        fn model_id(&self) -> &str {
            "kind-logging"
        }

        fn dim(&self) -> usize {
            16
        }

        async fn embed(
            &self,
            texts: &[String],
            kind: EmbedKind,
        ) -> rb_types::Result<Vec<Vec<f32>>> {
            self.kinds
                .lock()
                .map_err(|_| rb_types::Error::Embedding("kind log poisoned".to_string()))?
                .push(kind);
            // Distinct unit vectors keep the vector leg functional.
            Ok(vec![vec![1.0; 16]; texts.len()])
        }
    }

    #[tokio::test]
    async fn recall_embeds_as_query_and_write_paths_embed_as_document() {
        // W1.4 kind routing: remember and reembed are write paths (Document);
        // recall embeds the user query (Query).
        let kinds = Arc::new(std::sync::Mutex::new(Vec::new()));
        let eng = MemoryEngine::new(
            MockBackend::default(),
            KindLoggingProvider {
                kinds: Arc::clone(&kinds),
            },
            Namespace::Project("rb".into()),
        );

        eng.remember(input("kind routing note", 5)).await.unwrap();
        eng.recall("kind routing", 5, &rb_types::RecallFilter::default())
            .await
            .unwrap();

        // A stale row forces reembed to issue one Document-kind embed.
        let mut stale = note(
            Namespace::Project("rb".into()),
            "stale row for kind routing",
            MemoryType::Insight,
            5,
            &[],
        );
        stale.embedding_model = "old-model".to_string();
        stale.embedding_input_version = "v1-content-only".to_string();
        eng.backend().insert_note(stale);
        let (scanned, _, _) = eng.reembed(10).await.unwrap();
        assert_eq!(scanned, 1, "the stale row must be scanned");

        let seen = kinds.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![EmbedKind::Document, EmbedKind::Query, EmbedKind::Document],
            "remember=Document, recall=Query, reembed=Document"
        );
    }

    /// Document embeds succeed (so seeding via `remember` works); Query embeds
    /// fail, simulating an embedding-API outage at recall time (W1.6d).
    struct QueryFailingProvider;

    #[async_trait::async_trait]
    impl EmbeddingProvider for QueryFailingProvider {
        fn model_id(&self) -> &str {
            "query-failing"
        }

        fn dim(&self) -> usize {
            16
        }

        async fn embed(
            &self,
            texts: &[String],
            kind: EmbedKind,
        ) -> rb_types::Result<Vec<Vec<f32>>> {
            match kind {
                EmbedKind::Document => Ok(vec![vec![1.0; 16]; texts.len()]),
                EmbedKind::Query => {
                    Err(rb_types::Error::Embedding("embedding API down".to_string()))
                }
            }
        }
    }

    #[tokio::test]
    async fn recall_degrades_to_keyword_and_graph_when_the_embedder_errors() {
        // W1.6d / F19: an embedder error at recall time must DEGRADE retrieval
        // to the keyword + graph channels (flagged), not fail the request.
        let eng = MemoryEngine::new(
            MockBackend::default(),
            QueryFailingProvider,
            Namespace::Project("rb".into()),
        );
        eng.remember(input("sqlite wal checkpoint decision", 5))
            .await
            .unwrap();

        let outcome = eng
            .recall_with_status("sqlite checkpoint", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert!(outcome.degraded, "embedder error must flag degradation");
        assert_eq!(outcome.snapshot.unwrap().memories, 1);
        assert!(
            !outcome.results.is_empty(),
            "the keyword channel must still serve the stored memory"
        );
        assert!(
            outcome.results.iter().all(|r| !r.channels.vector),
            "no result may claim a vector contribution while degraded"
        );
        assert!(
            outcome.results.iter().any(|r| r.channels.fts),
            "the surviving keyword channel attributes the hits"
        );

        *eng.backend().audit_fault.lock().unwrap() = Some("changing");
        let moving = eng
            .recall_with_status("sqlite checkpoint", 10, &Default::default())
            .await
            .unwrap();
        assert!(moving.degraded && moving.snapshot.is_none());
        assert_eq!(moving.results[0].memory.id, outcome.results[0].memory.id);
        assert_eq!(moving.results[0].channels, outcome.results[0].channels);

        // The thin recall() wrapper serves the same degraded results.
        let results = eng
            .recall("sqlite checkpoint", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), outcome.results.len());
    }

    #[tokio::test]
    async fn recall_with_status_is_not_degraded_under_a_healthy_embedder() {
        let eng = engine();
        eng.remember(input("healthy embedder note", 5))
            .await
            .unwrap();
        let outcome = eng
            .recall_with_status("healthy embedder", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert!(!outcome.degraded, "a healthy embedder never degrades");
        assert!(!outcome.results.is_empty());
    }

    #[tokio::test]
    async fn invalid_importance_is_rejected_before_embedding() {
        let calls = Arc::new(AtomicUsize::new(0));
        let eng = MemoryEngine::new(
            MockBackend::default(),
            CountingProvider {
                calls: Arc::clone(&calls),
            },
            Namespace::Project("rb".into()),
        );

        let err = eng
            .remember(input("invalid importance should not embed", 0))
            .await
            .unwrap_err();

        assert!(
            err.to_string().contains("importance"),
            "unexpected error: {err}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(eng.backend().count(), 0);
    }

    #[tokio::test]
    async fn out_of_range_importance_is_invalid_argument_on_both_paths() {
        let eng = engine();

        // remember path.
        let err = eng
            .remember(input("bad importance on remember", 0))
            .await
            .unwrap_err();
        assert!(
            matches!(err, rb_types::Error::InvalidArgument(_)),
            "remember must reject with InvalidArgument, got {err:?}"
        );

        // update path.
        let id = eng.remember(input("valid body", 5)).await.unwrap();
        let err = eng
            .update(
                id,
                rb_types::MemoryUpdates {
                    importance: Some(11),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, rb_types::Error::InvalidArgument(_)),
            "update must reject with InvalidArgument, got {err:?}"
        );
    }

    async fn seed(
        eng: &MemoryEngine<MockBackend, DeterministicProvider>,
        content: &str,
        ty: MemoryType,
        imp: u8,
        tags: &[&str],
    ) -> rb_types::MemoryId {
        let mut inp = input(content, imp);
        inp.memory_type = ty;
        inp.tags = tags.iter().map(|t| t.to_string()).collect();
        eng.remember(inp).await.unwrap()
    }

    fn note(
        namespace: Namespace,
        content: &str,
        ty: MemoryType,
        importance: u8,
        tags: &[&str],
    ) -> MemoryNote {
        let mut note = MemoryNote::new(namespace, content.to_string(), ty, importance);
        note.tags = tags.iter().map(|t| t.to_string()).collect();
        note
    }

    #[tokio::test]
    async fn remember_creates_links_to_similar_existing_memories() {
        let eng = engine();
        // First memory: nothing to link to.
        let first = eng
            .remember(input("single writer over sqlite wal", 5))
            .await
            .unwrap();
        assert!(eng.backend().links_of(&first).is_empty());

        // Second memory: the deterministic mock vector() returns the first as a
        // candidate at distance 0.0 (<= threshold), so a link is created.
        let second = eng
            .remember(input("concurrent readers never block", 5))
            .await
            .unwrap();
        let links = eng.backend().links_of(&second);
        assert!(
            !links.is_empty(),
            "remember should link to the prior similar memory"
        );
        assert_eq!(links[0].source_id, second);
        assert!(
            links.iter().all(|l| l.target_id != second),
            "never links to self"
        );
        assert!(links.iter().any(|l| l.target_id == first));
        assert!(links
            .iter()
            .all(|l| l.link_type == rb_types::LinkType::References));
    }

    #[tokio::test]
    async fn remember_link_failure_does_not_fail_remember() {
        // A backend whose add_link always fails must not break remember.
        let eng = engine();
        let _first = eng.remember(input("anchor", 5)).await.unwrap();
        eng.backend().set_fail_add_link(true);
        // Should still succeed (best-effort linking).
        let id = eng.remember(input("second", 5)).await.unwrap();
        assert!(eng.backend().note_of(&id).is_some());
    }

    #[tokio::test]
    async fn recall_returns_results_for_seeded_memories() {
        let eng = engine();
        seed(
            &eng,
            "alpha topic about sqlite",
            MemoryType::Insight,
            5,
            &[],
        )
        .await;
        seed(&eng, "beta topic about tokio", MemoryType::Insight, 5, &[]).await;
        let results = eng
            .recall("topic", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 2);
        // scores are finite and sorted descending.
        assert!(results.iter().all(|r| r.score.is_finite()));
        assert!(results[0].score >= results[1].score);
    }

    #[tokio::test]
    async fn recall_attributes_each_result_to_its_contributing_channels() {
        // W1.0 per-channel hit attribution: pin each candidate to exactly one
        // channel via the mock's overrides, then assert the returned flags.
        let eng = engine();
        let kw = seed(&eng, "keyword-only candidate", MemoryType::Insight, 5, &[]).await;
        let vec_only = seed(&eng, "vector-only candidate", MemoryType::Insight, 5, &[]).await;
        let graph_only = seed(&eng, "graph-only candidate", MemoryType::Insight, 5, &[]).await;

        // fts surfaces only `kw`; vector surfaces only `vec_only`; the 1-hop
        // graph expansion of the top keyword hit surfaces only `graph_only`.
        eng.backend().set_keyword_results(vec![kw.clone()]);
        eng.backend()
            .set_vector_results(vec![(vec_only.clone(), 0.1)]);
        eng.backend()
            .set_graph_neighbors(kw.clone(), vec![(graph_only.clone(), 1)]);

        let results = eng
            .recall("candidate", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 3);
        let channels_of = |id: &rb_types::MemoryId| {
            results
                .iter()
                .find(|r| &r.memory.id == id)
                .map(|r| r.channels)
                .unwrap()
        };

        let kw_channels = channels_of(&kw);
        assert!(kw_channels.fts, "keyword hit must be fts-attributed");
        assert!(!kw_channels.vector);
        // The graph walk is seeded at `kw` and the mock returns only its
        // neighbors, so `kw` itself is not graph-attributed here.
        assert!(!kw_channels.graph);

        let vec_channels = channels_of(&vec_only);
        assert!(vec_channels.vector, "vector hit must be vector-attributed");
        assert!(!vec_channels.fts && !vec_channels.graph);

        let graph_channels = channels_of(&graph_only);
        assert!(
            graph_channels.graph,
            "graph-expanded hit must be graph-attributed"
        );
        assert!(!graph_channels.fts && !graph_channels.vector);
        let scores_of = |id: &rb_types::MemoryId| {
            results
                .iter()
                .find(|r| &r.memory.id == id)
                .unwrap()
                .channel_scores
                .unwrap()
        };
        assert_eq!(
            scores_of(&kw),
            rb_types::ChannelScores {
                fts: Some(1.0),
                vector: None,
                graph: None
            }
        );
        assert_eq!(
            scores_of(&vec_only),
            rb_types::ChannelScores {
                fts: None,
                vector: Some(0.9),
                graph: None
            }
        );
        assert_eq!(
            scores_of(&graph_only),
            rb_types::ChannelScores {
                fts: None,
                vector: None,
                graph: Some(1.0)
            }
        );
    }

    #[tokio::test]
    async fn recall_attributes_multi_channel_hits_to_every_contributing_channel() {
        // A candidate surfaced by several channels carries every flag —
        // contribution, not exclusivity.
        let eng = engine();
        let id = seed(&eng, "everywhere candidate", MemoryType::Insight, 5, &[]).await;
        eng.backend().set_keyword_results(vec![id.clone()]);
        eng.backend().set_vector_results(vec![(id.clone(), 0.0)]);
        // Graph expansion seeds at the top keyword hit (`id`) and the mock
        // returns its neighbor list, which includes the seed here.
        eng.backend()
            .set_graph_neighbors(id.clone(), vec![(id.clone(), 1)]);

        let results = eng
            .recall("everywhere", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        let channels = results[0].channels;
        assert!(channels.fts && channels.vector && channels.graph);
    }

    #[tokio::test]
    async fn recall_respects_limit() {
        let eng = engine();
        for i in 0..5 {
            seed(
                &eng,
                &format!("doc number {i}"),
                MemoryType::Insight,
                5,
                &[],
            )
            .await;
        }
        let results = eng
            .recall("doc", 2, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 2);
    }

    #[cfg(feature = "eval-trace")]
    mod graph_trials;

    #[cfg(feature = "eval-trace")]
    mod qualification_trials {
        use super::*;
        use rb_types::{AbstainReason, RecallFilter};

        async fn fixture(
            texts: &[&str],
        ) -> (
            MemoryEngine<MockBackend, DeterministicProvider>,
            Vec<MemoryId>,
        ) {
            let now = chrono::Utc::now();
            let eng = engine().with_fixed_now(now);
            let ids = seed_notes(&eng, texts.len(), |i, n| {
                n.created_at = now;
                n.importance = 10;
                n.content = texts[i].into();
            })
            .await;
            eng.backend().set_keyword_results(ids.clone());
            eng.backend().set_vector_results(vec![]);
            (eng, ids)
        }

        fn assert_ids(out: &RecallOutcome, expected: &[MemoryId]) {
            assert!(
                out.results.iter().map(|r| &r.memory.id).eq(expected),
                "{out:?}"
            );
        }

        #[tokio::test]
        async fn higher_incompatible_or_generic_hit_cannot_spend_the_first_slot() {
            for (query, texts) in [
                (
                    "Blue ingress server port",
                    [
                        "Green ingress server port 443",
                        "Blue ingress server port 8443",
                    ],
                ),
                (
                    "authentication policy",
                    [
                        "storage policy requires backups",
                        "authentication policy requires passkeys",
                    ],
                ),
            ] {
                let (eng, ids) = fixture(&texts).await;
                let eng = eng.with_qualification(Qualification::Joint);
                eng.backend().set_dependency_reviews(vec![ids[1].clone()]);
                for limit in [1, 5] {
                    let (out, trace) = eng
                        .recall_traced(query, limit, &Default::default(), &ids)
                        .await
                        .unwrap();
                    assert_ids(&out, &ids[1..]);
                    assert!(out.results[0].dependency_review);
                    let (wrong, right) = (&trace.candidates[0], &trace.candidates[1]);
                    assert!(wrong.adjusted.unwrap() > right.adjusted.unwrap());
                    assert!(!wrong.credited && wrong.slot.is_none());
                    assert_eq!(wrong.disposition, Disposition::Unsupported);
                    assert!(!wrong.assessment.unwrap().accepted);
                    assert!(right.assessment.unwrap().accepted);
                    assert!(right.credited && right.slot == Some(0));
                }
                assert_eq!(eng.backend().note_of(&ids[0]).unwrap().access_count, 0);
                assert_eq!(eng.backend().note_of(&ids[1]).unwrap().access_count, 2);
            }
        }

        #[tokio::test]
        async fn incompatible_winner_cannot_clear_the_bar_for_a_weaker_survivor() {
            let (eng, ids) = fixture(&[
                "Green ingress server port 443",
                "Blue ingress server port 8443",
            ])
            .await;
            // Before trust, the two keyword scores are 0.45 and 0.30 respectively.
            let eng = eng
                .with_qualification(Qualification::Qualifier)
                .with_abstain_threshold(Some(0.4));
            for limit in [1, 5] {
                let (out, trace) = eng
                    .recall_traced("Blue ingress server port", limit, &Default::default(), &ids)
                    .await
                    .unwrap();
                assert!(out.results.is_empty() && trace.withheld);
                assert_eq!(out.abstained, Some(AbstainReason::BelowThreshold));
                assert_eq!(trace.candidates[0].disposition, Disposition::Unsupported);
                assert!(trace.candidates[0].bar.is_none());
                assert_eq!(trace.candidates[1].disposition, Disposition::Withheld);
                assert!(trace.candidates[1].bar.is_some());
            }
            assert_eq!(eng.backend().record_access_count(), 0);
        }

        #[tokio::test]
        async fn complementary_requirements_survive_in_rank_order() {
            let (eng, ids) = fixture(&[
                "deployment chatter from lunch",
                "deployment requirements include signed artifacts",
                "deployment requirements include a rollback plan",
                "deployment requirements include staging approval",
                "deployment requirements include a health probe",
                "deployment requirements include a release tag",
            ])
            .await;
            let eng = eng.with_qualification(Qualification::Joint);
            for limit in [1, 5] {
                let (out, trace) = eng
                    .recall_traced("deployment requirements", limit, &Default::default(), &ids)
                    .await
                    .unwrap();
                assert_ids(&out, &ids[1..=limit]);
                assert!(!trace.candidates[0].credited);
                assert!(trace.candidates[1..]
                    .iter()
                    .all(|c| c.assessment.unwrap().accepted));
                if limit == 1 {
                    assert_eq!(trace.candidates[2].disposition, Disposition::SlotExhausted);
                }
            }
        }

        #[tokio::test]
        async fn active_opponents_keep_warnings_without_the_predecessor() {
            let (eng, ids) = fixture(&[
                "cache policy obsolete",
                "cache policy allow writes",
                "cache policy forbid writes",
            ])
            .await;
            let eng = eng.with_qualification(Qualification::Joint);
            let backend = eng.backend();
            let mut old = backend.note_of(&ids[0]).unwrap();
            old.archived_at = Some(eng.now());
            old.superseded_by = Some(ids[1].clone());
            backend.insert_note(old);
            backend.link_contradicts(&ids[1], &ids[2]);
            backend.set_graph_neighbors(ids[1].clone(), vec![(ids[0].clone(), 1)]);
            for limit in [1, 5] {
                let (out, trace) = eng
                    .recall_traced("cache policy", limit, &Default::default(), &ids)
                    .await
                    .unwrap();
                assert_ids(&out, &ids[1..=limit.min(2)]);
                assert!(out.results.iter().all(|r| r.memory.contested));
                let stale = trace.candidates.iter().find(|c| c.id == ids[0]).unwrap();
                assert_eq!(stale.disposition, Disposition::Filtered);
                assert!(stale.assessment.is_none());
            }
            assert_eq!(backend.note_of(&ids[0]).unwrap().access_count, 0);
        }

        #[tokio::test]
        async fn unsupported_evidence_beats_partial_filter_drops_even_without_the_top_bar() {
            let (eng, ids) =
                fixture(&["Deployment endpoint is /ready", "Deployment region east"]).await;
            eng.backend().set_keyword_results(vec![ids[0].clone()]);
            eng.backend()
                .set_graph_neighbors(ids[0].clone(), vec![(ids[1].clone(), 1)]);
            let mut hidden = eng.backend().note_of(&ids[1]).unwrap();
            hidden.importance = 1;
            eng.backend().insert_note(hidden);
            let filter = RecallFilter {
                min_importance: Some(5),
                ..Default::default()
            };
            let mut eng = eng.with_qualification(Qualification::Property);
            for threshold in [None, Some(0.0), Some(0.1)] {
                eng = eng.with_abstain_threshold(threshold);
                for limit in [1, 5] {
                    let out = eng
                        .recall_with_status("Which region hosts deployment?", limit, &filter)
                        .await
                        .unwrap();
                    assert_eq!(out.abstained, Some(AbstainReason::BelowThreshold));
                    assert!(out.results.is_empty() && out.snapshot.is_some());
                }
            }
            assert_eq!(eng.backend().record_access_count(), 0);
        }

        #[tokio::test]
        async fn graph_only_cannot_bypass_a_below_floor_seed() {
            let (eng, ids) =
                fixture(&["Deployment endpoint is /ready", "Port owner is Edda"]).await;
            let eng = eng.with_qualification(Qualification::Joint);
            let backend = eng.backend();
            let mut seed = backend.note_of(&ids[0]).unwrap();
            // Eligible but below the session floor after recency decay and confidence damping.
            seed.session_id = Some("capture".into());
            seed.created_at = eng.now() - chrono::Duration::days(1000);
            seed.importance = 1;
            seed.confidence = 0.11;
            backend.insert_note(seed);
            backend.set_keyword_results(vec![ids[0].clone()]);
            backend.set_graph_neighbors(ids[0].clone(), vec![(ids[1].clone(), 1)]);
            for limit in [1, 5] {
                let (out, trace) = eng
                    .recall_traced("deployment endpoint", limit, &Default::default(), &ids)
                    .await
                    .unwrap();
                assert_eq!(out.abstained, Some(AbstainReason::BelowThreshold));
                assert_eq!(trace.candidates[0].disposition, Disposition::BelowFloor);
                let bridge = &trace.candidates[1];
                assert_eq!(bridge.disposition, Disposition::Unsupported);
                assert!(bridge.assessment.unwrap().inherited);
            }
            assert_eq!(backend.record_access_count(), 0);
        }

        #[tokio::test]
        async fn graph_only_support_follows_the_actual_seed_not_the_top_score() {
            let (eng, ids) = fixture(&[
                "Deployment endpoint is /ready",
                "Port owner is Edda",
                "Deployment region east",
            ])
            .await;
            let eng = eng.with_qualification(Qualification::Joint);
            eng.backend().set_keyword_results(vec![ids[0].clone()]);
            eng.backend().set_graph_neighbors(
                ids[0].clone(),
                vec![(ids[1].clone(), 1), (ids[2].clone(), 1)],
            );
            eng.backend()
                .set_vector_results(vec![(ids[2].clone(), 0.0)]);
            for limit in [1, 5] {
                let (out, trace) = eng
                    .recall_traced(
                        "Which region hosts deployment?",
                        limit,
                        &Default::default(),
                        &ids,
                    )
                    .await
                    .unwrap();
                assert_ids(&out, &ids[2..]);
                let [seed, direct, bridge] = &trace.candidates[..] else {
                    unreachable!()
                };
                assert!(!seed.assessment.unwrap().accepted);
                assert!(!direct.assessment.unwrap().inherited);
                let inherited = bridge.assessment.unwrap();
                assert!(inherited.inherited && !inherited.accepted);
                assert_eq!(bridge.disposition, Disposition::Unsupported);
                assert!(!bridge.credited && bridge.slot.is_none());
            }
            eng.backend().set_vector_results(vec![]);
            eng.backend()
                .set_graph_neighbors(ids[0].clone(), vec![(ids[1].clone(), 1)]);
            let (out, trace) = eng
                .recall_traced("deployment endpoint", 5, &Default::default(), &ids)
                .await
                .unwrap();
            assert_ids(&out, &ids[..2]);
            assert!(trace.candidates[1].assessment.unwrap().inherited);
        }

        #[tokio::test]
        async fn vector_evidence_precedes_priors_and_only_best_survivor_meets_bar() {
            let (eng, ids) = fixture(&["Quiet brook", "Silent creek", "Office lunch"]).await;
            eng.backend().set_keyword_results(vec![]);
            eng.backend().set_vector_results(vec![
                (ids[0].clone(), 0.0),
                (ids[1].clone(), 0.1),
                (ids[2].clone(), 0.8),
            ]);
            let mut eng = eng.with_qualification(Qualification::Vector);
            for limit in [1, 5] {
                // Perfect vector 0.45 + fresh 0.05 + importance 0.10, before trust.
                eng = eng.with_abstain_threshold(Some(0.60));
                let (out, trace) = eng
                    .recall_traced("tranquil river", limit, &Default::default(), &ids)
                    .await
                    .unwrap();
                assert_ids(&out, &ids[..limit.min(2)]);
                assert_eq!(trace.candidates[0].bar, Some(out.results[0].score));
                assert_eq!(trace.candidates[2].disposition, Disposition::Unsupported);
                assert!(!trace.candidates[2].credited);
                eng = eng.with_abstain_threshold(Some(0.61));
                let before = eng.backend().record_access_count();
                let out = eng
                    .recall_with_status("tranquil river", limit, &Default::default())
                    .await
                    .unwrap();
                assert_eq!(out.abstained, Some(AbstainReason::BelowThreshold));
                assert_eq!(eng.backend().record_access_count(), before);
            }
        }

        #[tokio::test]
        async fn uncertain_vector_is_only_withheld_in_counterfactual_trial() {
            let (eng, ids) = fixture(&["Quiet brook"]).await;
            eng.backend().set_keyword_results(vec![]);
            eng.backend()
                .set_vector_results(vec![(ids[0].clone(), 0.7)]);
            let mut eng = eng;
            for arm in [Qualification::Joint, Qualification::RejectUncertain] {
                eng = eng.with_qualification(arm);
                for limit in [1, 5] {
                    let (out, trace) = eng
                        .recall_traced("tranquil river", limit, &Default::default(), &ids)
                        .await
                        .unwrap();
                    assert_eq!(out.executed_qualification, Some(arm));
                    assert_eq!(
                        trace.candidates[0].assessment.unwrap().vector,
                        crate::qualification::Support::Uncertain
                    );
                    if arm == Qualification::Joint {
                        assert_ids(&out, &ids);
                    } else {
                        assert_eq!(out.abstained, Some(AbstainReason::BelowThreshold));
                        assert!(!trace.candidates[0].credited);
                    }
                }
            }
            assert_eq!(eng.backend().note_of(&ids[0]).unwrap().access_count, 2);
        }

        #[tokio::test]
        async fn empty_dispatch_receipts_distinguish_filters_and_stable_generation() {
            let (eng, ids) = fixture(&["Deployment endpoint is /ready"]).await;
            let filter = RecallFilter {
                tags: vec!["missing".into()],
                ..Default::default()
            };
            for arm in [
                Qualification::Qualifier,
                Qualification::Property,
                Qualification::Vector,
                Qualification::Joint,
                Qualification::RejectUncertain,
            ] {
                let eng = engine().with_qualification(arm);
                for limit in [1, 5] {
                    let out = eng
                        .recall_with_status("deployment", limit, &Default::default())
                        .await
                        .unwrap();
                    assert_eq!(out.abstained, Some(AbstainReason::NoCandidates));
                    assert_eq!(out.executed_qualification, Some(arm));
                }
            }
            let eng = eng.with_qualification(Qualification::Joint);
            for limit in [1, 5] {
                let out = eng
                    .recall_with_status("deployment", limit, &filter)
                    .await
                    .unwrap();
                assert_eq!(out.abstained, Some(AbstainReason::FilterExcluded));
                assert_eq!(out.executed_qualification, Some(Qualification::Joint));
                for changing in [false, true] {
                    *eng.backend().audit_fault.lock().unwrap() = changing.then_some("changing");
                    let out = eng
                        .recall_with_status(
                            "Which region hosts deployment?",
                            limit,
                            &Default::default(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(out.abstained, Some(AbstainReason::BelowThreshold));
                    assert_eq!(out.snapshot.is_some(), !changing);
                }
            }
            assert_eq!(eng.backend().note_of(&ids[0]).unwrap().access_count, 0);
        }

        #[tokio::test]
        async fn degraded_keyword_fallback_still_needs_support() {
            let eng = MemoryEngine::new(
                MockBackend::default(),
                QueryFailingProvider,
                Namespace::Global,
            )
            .with_qualification(Qualification::Joint);
            let id = eng
                .remember(input("Deployment endpoint is /ready", 5))
                .await
                .unwrap();
            for limit in [1, 5] {
                let out = eng
                    .recall_with_status(
                        "Which region hosts deployment?",
                        limit,
                        &Default::default(),
                    )
                    .await
                    .unwrap();
                assert!(out.degraded && out.results.is_empty());
                assert_eq!(out.abstained, Some(AbstainReason::DegradedBackend));
                let out = eng
                    .recall_with_status("deployment endpoint", limit, &Default::default())
                    .await
                    .unwrap();
                assert!(out.degraded && out.abstained.is_none());
                assert_ids(&out, std::slice::from_ref(&id));
            }
            assert_eq!(eng.backend().note_of(&id).unwrap().access_count, 2);
        }

        #[tokio::test]
        async fn no_trial_receipt_or_rank_change_for_rrf() {
            let (eng, ids) = fixture(&[
                "Green ingress server port 443",
                "Blue ingress server port 8443",
            ])
            .await;
            let query = "Blue ingress server port";
            let filter = RecallFilter::default();
            let ordinary = eng.recall_with_status(query, 5, &filter).await.unwrap();
            assert_eq!(ordinary.executed_qualification, None);
            assert_ids(&ordinary, &ids);
            let eng = eng.with_fusion_mode(FusionMode::Rrf);
            let baseline = eng.recall_with_status(query, 5, &filter).await.unwrap();
            let eng = eng
                .with_fusion_mode(FusionMode::Linear)
                .with_qualification(Qualification::Joint);
            let (qualified, trace) = eng.recall_traced(query, 5, &filter, &ids).await.unwrap();
            assert_ids(&qualified, &ids[1..]);
            assert_eq!(qualified.results[0].score, ordinary.results[1].score);
            for (candidate, result) in trace.candidates.iter().zip(&ordinary.results) {
                assert_eq!(candidate.adjusted, Some(result.score));
            }
            let eng = eng.with_fusion_mode(FusionMode::Rrf);
            for limit in [1, 5] {
                let (out, trace) = eng
                    .recall_traced(query, limit, &filter, &ids)
                    .await
                    .unwrap();
                assert_eq!(out.executed_fusion, FusionMode::Rrf);
                assert_eq!(out.executed_qualification, None);
                assert!(trace.candidates.iter().all(|c| c.assessment.is_none()));
                let shape = |r: &rb_types::SearchResult| (r.memory.id.clone(), r.score);
                assert!(out.results.iter().map(shape).eq(baseline
                    .results
                    .iter()
                    .take(limit)
                    .map(shape)));
            }
        }
    }

    #[cfg(feature = "eval-trace")]
    #[tokio::test]
    async fn trace_distinguishes_absent_filtered_floor_and_unexamined_candidates() {
        use crate::Disposition;
        let now = chrono::Utc::now();
        let eng = engine().with_fixed_now(now);
        let ids = seed_notes(&eng, 6, |i, n| {
            n.created_at = now;
            n.importance = if i == 2 { 1 } else { 7 };
            n.trust_class = rb_types::TrustClass::AgentAttested;
            if i == 1 {
                n.session_id = Some("session".into());
            }
        })
        .await;
        eng.backend().set_keyword_results(vec![ids[0].clone()]);
        eng.backend()
            .set_vector_results(vec![(ids[1].clone(), 1.2)]);
        eng.backend().set_graph_neighbors(
            ids[0].clone(),
            vec![
                (ids[2].clone(), 1),
                (ids[3].clone(), 1),
                (ids[5].clone(), 1),
            ],
        );
        let filter = rb_types::RecallFilter {
            min_importance: Some(5),
            ..Default::default()
        };
        let (outcome, trace) = eng.recall_traced("q", 5, &filter, &ids[..5]).await.unwrap();
        assert!(trace.linear_executed);
        assert_eq!(outcome.executed_fusion, FusionMode::Linear);
        assert_eq!(trace.graph_seed.as_ref(), Some(&ids[0]));
        assert_eq!(trace.requested_depth, Some(1));
        assert_eq!(trace.excluded_count, 1);
        assert!(trace.candidates.iter().all(|c| ids[..4].contains(&c.id)));
        let [top, weak, filtered, bridge] = &trace.candidates[..] else {
            unreachable!()
        };
        assert_eq!(top.id, outcome.results[0].memory.id);
        assert_eq!(top.adjusted, Some(outcome.results[0].score));
        assert_eq!(top.disposition, Disposition::Served);
        assert!(top.credited && bridge.credited);
        assert_eq!(top.bar, Some(0.22 * 0.8));
        assert_eq!(top.floor, Some(0.15 * 0.8));
        assert_eq!(bridge.bar, None);
        assert_eq!(bridge.graph_hops, Some(1));
        assert_eq!(filtered.disposition, Disposition::Filtered);
        assert!(filtered.score.is_none() && filtered.rank.is_none());
        assert_eq!(weak.vector_distance, Some(1.2));
        assert_eq!(weak.score.as_ref().unwrap().vector, Some(0.0));
        assert_eq!(weak.floor, Some(0.18 * 0.4 * 0.8));
        assert_eq!(weak.disposition, Disposition::BelowFloor);
        assert!(!weak.credited && !trace.withheld);

        let (_, limited) = eng.recall_traced("q", 1, &filter, &ids[..5]).await.unwrap();
        assert!(!limited.withheld);
        let tail = &limited.candidates[3];
        assert_eq!(tail.disposition, Disposition::SlotExhausted);
        assert!(tail.rank.is_some() && tail.floor.is_none() && !tail.credited);
    }

    #[cfg(feature = "eval-trace")]
    #[tokio::test]
    async fn trace_withholds_only_selected_slots_and_records_bar_only_on_top() {
        use crate::Disposition;
        let now = chrono::Utc::now();
        let eng = engine().with_fixed_now(now);
        let ids = seed_notes(&eng, 3, |_, n| {
            n.created_at = now;
            n.session_id = Some("session".into());
            n.trust_class = rb_types::TrustClass::AgentAttested;
        })
        .await;
        eng.backend().set_keyword_results(vec![]);
        eng.backend()
            .set_vector_results(ids.iter().cloned().map(|id| (id, 0.8)).collect());
        let (outcome, trace) = eng
            .recall_traced("q", 2, &Default::default(), &ids)
            .await
            .unwrap();
        assert_eq!(
            outcome.abstained,
            Some(rb_types::AbstainReason::BelowThreshold)
        );
        assert!(trace.withheld && outcome.results.is_empty());
        assert!(trace.candidates.iter().all(|c| !c.credited));
        assert_eq!(trace.candidates[0].bar, Some(0.22 * 0.4 * 0.8));
        assert_eq!(trace.candidates[1].bar, None);
        assert_eq!(trace.candidates[1].slot, Some(1));
        assert_eq!(trace.candidates[0].disposition, Disposition::Withheld);
        assert_eq!(trace.candidates[1].disposition, Disposition::Withheld);
        assert_eq!(trace.candidates[2].disposition, Disposition::SlotExhausted);
        assert_eq!(trace.requested_depth, None);

        eng.backend()
            .set_vector_results(vec![(ids[0].clone(), 1.0)]);
        let (outcome, trace) = eng
            .recall_traced("q", 2, &Default::default(), &ids)
            .await
            .unwrap();
        assert_eq!(
            outcome.abstained,
            Some(rb_types::AbstainReason::BelowThreshold)
        );
        assert!(!trace.withheld);
        assert_eq!(trace.candidates[0].disposition, Disposition::BelowFloor);
        assert_eq!(trace.candidates[0].bar, None);
    }

    #[cfg(feature = "eval-trace")]
    #[tokio::test]
    async fn trace_does_not_claim_linear_execution_for_rrf_or_credit_on_failure() {
        let eng = engine().with_fusion_mode(FusionMode::Rrf);
        let ids = seed_notes(&eng, 1, |_, _| {}).await;
        eng.backend().set_fail_record_access(true);
        let (outcome, trace) = eng
            .recall_traced("q", 1, &Default::default(), &ids)
            .await
            .unwrap();
        assert_eq!(outcome.executed_fusion, FusionMode::Rrf);
        assert!(!trace.linear_executed);
        let hit = &trace.candidates[0];
        assert_eq!(hit.disposition, crate::Disposition::Served);
        assert!(!hit.credited);
        assert!(hit.score.is_none() && hit.floor.is_none());
    }

    #[tokio::test]
    async fn recall_returns_empty_when_every_candidate_is_below_the_floor() {
        // W1.3 / F30: the KNN leg surfaces *something* by construction even for
        // an unrelated query. Candidates whose only signal is priors (orthogonal
        // vector, no keyword/graph hit) score <= 0.15 < SCORE_FLOOR and must be
        // dropped — recall returns NOTHING instead of padding with junk.
        let eng = engine();
        let a = seed(&eng, "alpha unrelated note", MemoryType::Insight, 5, &[]).await;
        let b = seed(&eng, "beta unrelated note", MemoryType::Insight, 5, &[]).await;
        eng.backend().set_keyword_results(vec![]);
        // Cosine distance 1.0 = orthogonal = zero vector signal (W1.1 scale).
        eng.backend()
            .set_vector_results(vec![(a.clone(), 1.0), (b.clone(), 1.0)]);
        let results = eng
            .recall("unrelated query", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert!(
            results.is_empty(),
            "prior-only candidates must not be returned, got {} results",
            results.len()
        );
    }

    #[tokio::test]
    async fn recall_returns_fewer_than_limit_keeping_only_above_floor_results() {
        let eng = engine();
        let strong = seed(&eng, "strong vector match", MemoryType::Insight, 5, &[]).await;
        let junk = seed(&eng, "junk far candidate", MemoryType::Insight, 5, &[]).await;
        eng.backend().set_keyword_results(vec![]);
        eng.backend()
            .set_vector_results(vec![(strong.clone(), 0.0), (junk.clone(), 1.0)]);
        let results = eng
            .recall("query", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(
            results.len(),
            1,
            "only the above-floor result is returned (fewer than limit)"
        );
        assert_eq!(results[0].memory.id, strong);
        assert!(results[0].score >= eng.score_floor());
    }

    #[tokio::test]
    async fn recall_score_floor_override_disables_the_floor() {
        // with_score_floor(0.0) restores pad-to-limit behavior: the same
        // prior-only candidates ARE returned, proving the default floor (and
        // nothing else) is what drops them. The abstention gate (Vikunja #62)
        // must be disabled here too — it is a SEPARATE knob, and these
        // prior-only candidates (score <= 0.15) are exactly the weak-nearest
        // class it exists to refuse (see
        // recall_abstains_when_the_only_candidate_is_a_weak_match).
        let eng = engine().with_score_floor(0.0).with_abstain_threshold(None);
        let a = seed(&eng, "alpha unrelated note", MemoryType::Insight, 5, &[]).await;
        let b = seed(&eng, "beta unrelated note", MemoryType::Insight, 5, &[]).await;
        eng.backend().set_keyword_results(vec![]);
        eng.backend()
            .set_vector_results(vec![(a.clone(), 1.0), (b.clone(), 1.0)]);
        let results = eng
            .recall("unrelated query", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 2, "floor disabled -> junk returned again");
    }

    // Vikunja #62 — recall abstention. The gate is calibrated against the
    // blend scale (see rb_search::ABSTAIN_THRESHOLD); these tests pin the
    // engine BEHAVIOR: each reason code, the source-aware bar, and the
    // contrast case that proves a weak-only query now abstains where it used
    // to serve the nearest weak match.

    #[tokio::test]
    async fn recall_abstains_when_the_only_candidate_is_a_weak_match() {
        // One candidate whose ONLY retrieval evidence is a weak vector hit
        // (cosine distance 0.8 -> similarity 0.2 -> 0.09) plus fresh
        // default-importance priors (0.10): blend ~= 0.19 — above the W1.3
        // admission floor (0.18) but below the abstention gate (0.22).
        let eng = engine();
        let id = seed(
            &eng,
            "distant topically unrelated note",
            MemoryType::Insight,
            5,
            &[],
        )
        .await;
        eng.backend().set_keyword_results(vec![]);
        eng.backend().set_vector_results(vec![(id.clone(), 0.8)]);

        let outcome = eng
            .recall_with_status("unrelated query", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(
            outcome.abstained,
            Some(rb_types::AbstainReason::BelowThreshold),
            "a weak-only nearest match must be refused, not served"
        );
        assert!(
            outcome.results.is_empty(),
            "abstention withholds every result — partial below-bar results \
             would still be unsupported-memory injection"
        );
        assert!(!outcome.degraded);

        // The contrast that defines the feature: with the gate disabled, the
        // SAME query serves the same weak memory (the old behavior).
        let ungated = engine().with_abstain_threshold(None);
        let id2 = seed(
            &ungated,
            "distant topically unrelated note",
            MemoryType::Insight,
            5,
            &[],
        )
        .await;
        ungated.backend().set_keyword_results(vec![]);
        ungated
            .backend()
            .set_vector_results(vec![(id2.clone(), 0.8)]);
        let served = ungated
            .recall_with_status("unrelated query", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(served.abstained, None);
        assert_eq!(served.results.len(), 1);
        assert!(
            served.results[0].score < rb_search::ABSTAIN_THRESHOLD,
            "the served-when-disabled score really is sub-threshold"
        );
    }

    #[tokio::test]
    async fn recall_abstention_serves_equality_and_the_lower_runner_up() {
        // Fresh importance 5 + perfect vector: 0.45 + 0.05 + 0.05 = 0.55.
        let eng = engine()
            .with_fixed_now(chrono::Utc::now())
            .with_abstain_threshold(Some(0.55));
        let top = eng.remember(input("bright lantern", 5)).await.unwrap();
        let next = eng.remember(input("quiet stream", 5)).await.unwrap();
        eng.backend().set_keyword_results(vec![]);
        eng.backend()
            .set_vector_results(vec![(top.clone(), 0.0), (next.clone(), 0.8)]);
        let outcome = eng
            .recall_with_status("unrelated query", 10, &Default::default())
            .await
            .unwrap();
        assert_eq!(outcome.abstained, None);
        assert_eq!(outcome.results.len(), 2);
        let (first, second) = (&outcome.results[0], &outcome.results[1]);
        assert_eq!(first.memory.id, top);
        assert_eq!(second.memory.id, next);
        let bar = 0.55 * first.memory.trust_class.score_multiplier();
        assert_eq!(first.score, bar);
        assert!(second.score < bar);
        assert_eq!(eng.backend().note_of(&top).unwrap().access_count, 1);
        assert_eq!(eng.backend().note_of(&next).unwrap().access_count, 1);
    }

    #[tokio::test]
    async fn abstain_threshold_degraded_gate() {
        let eng = MemoryEngine::new(
            MockBackend::default(),
            QueryFailingProvider,
            Namespace::Project("rb".into()),
        );
        let id = eng
            .remember(input("sqlite wal checkpoint", 5))
            .await
            .unwrap();
        let filter = rb_types::RecallFilter::default();
        let served = eng.recall_with_status("sqlite", 5, &filter).await.unwrap();
        assert!(served.degraded && served.abstained.is_none());
        assert_eq!(served.results[0].memory.id, id);
        assert!(served.results[0].channels.fts && !served.results[0].channels.vector);
        let before = eng.backend().record_access_count();
        let eng = eng.with_abstain_threshold(Some(1.0));
        let refused = eng.recall_with_status("sqlite", 5, &filter).await.unwrap();
        assert!(refused.degraded && refused.results.is_empty());
        assert_eq!(
            refused.abstained,
            Some(rb_types::AbstainReason::DegradedBackend)
        );
        assert_eq!(eng.backend().record_access_count(), before);
    }

    #[tokio::test]
    async fn recall_does_not_abstain_on_a_strong_top_match() {
        // Keyword rank 0 + importance 9 + fresh: ~= 0.44, comfortably over
        // the gate. A served recall carries abstained = None.
        let eng = engine();
        let id = seed(
            &eng,
            "strong keyword evidence note",
            MemoryType::Insight,
            9,
            &[],
        )
        .await;
        eng.backend().set_keyword_results(vec![id.clone()]);
        eng.backend().set_vector_results(vec![(id, 1.0)]);
        let outcome = eng
            .recall_with_status(
                "strong keyword evidence",
                10,
                &rb_types::RecallFilter::default(),
            )
            .await
            .unwrap();
        assert_eq!(outcome.abstained, None, "a strong match serves normally");
        assert_eq!(outcome.results.len(), 1);
    }

    #[tokio::test]
    async fn recall_abstention_reason_no_candidates_on_an_empty_corpus() {
        let eng = engine();
        eng.backend().set_keyword_results(vec![]);
        let outcome = eng
            .recall_with_status("anything at all", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(
            outcome.abstained,
            Some(rb_types::AbstainReason::NoCandidates)
        );
        assert!(outcome.results.is_empty());
        assert!(!outcome.degraded);
    }

    #[tokio::test]
    async fn recall_abstention_reason_filter_excluded_when_the_filter_removes_everything() {
        // A real candidate surfaces (keyword rank 0), but the requested type
        // filter excludes it: the query may be answerable unfiltered.
        let eng = engine();
        let id = seed(&eng, "an insight note", MemoryType::Insight, 7, &[]).await;
        eng.backend().set_keyword_results(vec![id]);
        let outcome = eng
            .recall_with_status(
                "an insight note",
                10,
                &rb_types::RecallFilter {
                    types: vec![MemoryType::BugFix],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            outcome.abstained,
            Some(rb_types::AbstainReason::FilterExcluded)
        );
        assert!(outcome.results.is_empty());
    }

    #[tokio::test]
    async fn recall_abstention_reason_degraded_backend_outranks_filter_excluded() {
        // Embedder outage + every candidate filtered: the pinned precedence
        // blames the DEGRADED backend first (warn + retry) — the W1.6d
        // posture — before the finer-grained filter explanation.
        let eng = MemoryEngine::new(
            MockBackend::default(),
            QueryFailingProvider,
            Namespace::Project("rb".into()),
        );
        let n = note(
            Namespace::Project("rb".into()),
            "an insight note",
            MemoryType::Insight,
            7,
            &[],
        );
        let id = n.id.clone();
        eng.backend().insert_note(n);
        eng.backend().set_keyword_results(vec![id]);
        let outcome = eng
            .recall_with_status(
                "an insight note",
                10,
                &rb_types::RecallFilter {
                    types: vec![MemoryType::BugFix],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(outcome.degraded);
        assert_eq!(
            outcome.abstained,
            Some(rb_types::AbstainReason::DegradedBackend),
            "degraded outranks filter-excluded in the reason precedence"
        );
    }

    #[tokio::test]
    async fn recall_abstention_bar_scales_for_session_scoped_tops() {
        // W1.3 candidate-floor precedent: the session provenance prior
        // rescales the whole score (x0.4), so the abstention bar must scale
        // with it. A fresh keyword-rank-0 session summary scores
        // (0.30 + 0.05 + 0.05) x 0.4 = 0.16 — under the unscaled 0.22 bar
        // but over the scaled 0.088 one, so it must SERVE (an unscaled bar
        // would silently hide ordinary keyword-matched hook summaries).
        let eng = engine();
        let mut n = note(
            Namespace::Project("rb".into()),
            "session summary about the nightly smoke sentinel",
            MemoryType::Insight,
            5,
            &[],
        );
        n.session_id = Some("session-1".into());
        let id = n.id.clone();
        eng.backend().insert_note(n);
        eng.backend().set_keyword_results(vec![id.clone()]);
        eng.backend().set_vector_results(vec![(id, 1.0)]);
        let outcome = eng
            .recall_with_status(
                "nightly smoke sentinel",
                10,
                &rb_types::RecallFilter::default(),
            )
            .await
            .unwrap();
        assert_eq!(outcome.abstained, None, "session tops use the scaled bar");
        assert_eq!(outcome.results.len(), 1);
        assert!(outcome.results[0].score < rb_search::ABSTAIN_THRESHOLD);
    }

    #[tokio::test]
    async fn recall_abstention_bar_scales_for_trust_class_tops() {
        // PR #89 review: the trust prior rescales the WHOLE score, so the
        // bar must scale by the same factor — the score_multiplier promise
        // ("uniform-class corpora scale scores and floors identically")
        // otherwise breaks at the gate. A default-class (agent_attested,
        // x0.80) durable keyword hit must SERVE under a threshold it could
        // never clear unscaled: with a fixture scoring s post-trust, an
        // unscaled bar t > s abstains (the old behavior) while the scaled
        // bar 0.80*t <= s serves.
        let eng = engine().with_abstain_threshold(Some(0.80));
        let n = note(
            Namespace::Project("rb".into()),
            "durable keyword evidence for the trust-scaled bar",
            MemoryType::Insight,
            5,
            &[],
        );
        let id = n.id.clone();
        eng.backend().insert_note(n);
        eng.backend().set_keyword_results(vec![id]);
        let outcome = eng
            .recall_with_status("trust-scaled bar", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(
            outcome.abstained, None,
            "the bar must scale by the top's trust multiplier"
        );
        assert_eq!(outcome.results.len(), 1);
        let score = outcome.results[0].score;
        assert!(
            (0.80 * rb_types::TrustClass::default().score_multiplier()..0.80).contains(&score),
            "fixture must sit between the scaled bar (0.64) and the unscaled \
             one (0.80): {score}"
        );
    }

    #[tokio::test]
    async fn recall_degraded_outranks_no_candidates_when_the_corpus_looks_empty() {
        // PR #89 review: with the embedder down AND zero keyword/graph
        // candidates, "the corpus has nothing" is NOT established — the
        // outage may have hidden the only hits. The reason must be
        // DegradedBackend (warn/retry), not NoCandidates.
        let eng = MemoryEngine::new(
            MockBackend::default(),
            QueryFailingProvider,
            Namespace::Project("rb".into()),
        );
        eng.backend().set_keyword_results(vec![]);
        let outcome = eng
            .recall_with_status("anything at all", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert!(outcome.degraded);
        assert_eq!(
            outcome.abstained,
            Some(rb_types::AbstainReason::DegradedBackend),
            "a down channel must not be reported as an empty corpus"
        );
    }

    #[tokio::test]
    async fn recall_rrf_mode_skips_the_abstention_top_gate() {
        // RRF scores live on a different, uncalibrated scale (the
        // SCORE_FLOOR precedent): the below-threshold top gate must not
        // fire. The scale-free empty reasons still apply (not exercised
        // here — this query has a candidate and must serve it).
        let eng = engine().with_fusion_mode(rb_search::FusionMode::Rrf);
        let id = seed(&eng, "weak evidence note", MemoryType::Insight, 5, &[]).await;
        eng.backend().set_keyword_results(vec![]);
        eng.backend().set_vector_results(vec![(id, 0.8)]);
        let outcome = eng
            .recall_with_status("unrelated query", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(
            outcome.abstained, None,
            "RRF is not gated by the Linear bar"
        );
        assert_eq!(outcome.results.len(), 1);
    }

    #[tokio::test]
    async fn recall_audit_faults_do_not_rerank_retry_or_credit_withheld_hits() {
        let calls = Arc::new(AtomicUsize::new(0));
        let eng = MemoryEngine::new(
            MockBackend::default(),
            CountingProvider {
                calls: calls.clone(),
            },
            Namespace::Global,
        )
        .with_fixed_now(chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap());
        let id = eng.remember(input("ranked audit", 5)).await.unwrap();
        let mut control = None;
        for (fault, closes) in [
            (Some("unsupported"), 0),
            (Some("open"), 0),
            (Some("close"), 1),
            (Some("missing"), 1),
            (Some("changing"), 1),
            (None, 1),
        ] {
            let backend = eng.backend();
            *backend.audit_fault.lock().unwrap() = fault;
            let before = backend.note_of(&id).unwrap().access_count;
            let probes = backend.audit_closes.load(Ordering::SeqCst);
            calls.store(0, Ordering::SeqCst);
            let result = eng
                .recall_with_status("ranked audit", 1, &Default::default())
                .await
                .unwrap();
            let hit = &result.results[0];
            let shape = (
                hit.memory.id.clone(),
                hit.score,
                hit.channels,
                result.abstained,
                result.degraded,
            );
            assert_eq!(shape, *control.get_or_insert_with(|| shape.clone()));
            assert_eq!(result.snapshot.is_some(), fault.is_none(), "{fault:?}");
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert_eq!(backend.note_of(&id).unwrap().access_count, before + 1);
            assert_eq!(backend.audit_closes.load(Ordering::SeqCst) - probes, closes);
        }
        let eng = eng.with_abstain_threshold(Some(1.0));
        let before = eng.backend().note_of(&id).unwrap().access_count;
        for stable in [true, false] {
            eng.backend().set_changing_snapshot(!stable);
            calls.store(0, Ordering::SeqCst);
            let refusal = eng
                .recall_with_status("ranked audit", 1, &Default::default())
                .await
                .unwrap();
            assert_eq!(
                refusal.abstained,
                Some(rb_types::AbstainReason::BelowThreshold)
            );
            assert!(refusal.results.is_empty());
            assert_eq!(refusal.snapshot.is_some(), stable);
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert_eq!(eng.backend().note_of(&id).unwrap().access_count, before);
        }
    }

    #[tokio::test]
    async fn recall_outcome_carries_the_read_time_corpus_snapshot() {
        // Vikunja #62: every outcome carries the corpus fingerprint it was
        // computed against, and the fingerprint moves when the corpus does.
        let eng = engine();
        let first = eng
            .recall_with_status("anything", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        let empty = first.snapshot.expect("mock backend derives a snapshot");
        assert_eq!(empty.memories, 0);
        assert_eq!(empty.fingerprint(), "0:0:0");

        seed(&eng, "one stored memory", MemoryType::Insight, 5, &[]).await;
        let second = eng
            .recall_with_status("anything", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        let one = second.snapshot.expect("snapshot after a write");
        assert_eq!(one.memories, 1);
        assert_ne!(empty.fingerprint(), one.fingerprint());
    }

    #[tokio::test]
    async fn recall_abstention_records_no_access_bumps() {
        // A withheld (abstained) candidate must not be counted as recalled:
        // access stats feed the review sweep and importance recalibration.
        let eng = engine();
        let id = seed(
            &eng,
            "distant topically unrelated note",
            MemoryType::Insight,
            5,
            &[],
        )
        .await;
        eng.backend().set_keyword_results(vec![]);
        eng.backend().set_vector_results(vec![(id, 0.8)]);
        eng.recall("unrelated query", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(
            eng.backend().record_access_count(),
            0,
            "an abstained recall is not a recall event"
        );
    }

    #[tokio::test]
    async fn recall_type_filter_excludes_other_types() {
        let eng = engine();
        seed(&eng, "a bug fix note", MemoryType::BugFix, 5, &[]).await;
        seed(&eng, "an insight note", MemoryType::Insight, 5, &[]).await;
        let results = eng
            .recall(
                "note",
                10,
                &rb_types::RecallFilter {
                    types: vec![MemoryType::BugFix],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory.memory_type, MemoryType::BugFix);
    }

    #[tokio::test]
    async fn recall_tag_filter_requires_all_tags() {
        let eng = engine();
        seed(&eng, "tagged one", MemoryType::Insight, 5, &["x", "y"]).await;
        seed(&eng, "tagged two", MemoryType::Insight, 5, &["x"]).await;
        let results = eng
            .recall(
                "tagged",
                10,
                &rb_types::RecallFilter {
                    tags: vec!["x".to_string(), "y".to_string()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0].memory.tags.contains(&"y".to_string()));
    }

    #[tokio::test]
    async fn recall_filters_before_ranking_so_matching_candidates_fill_limit() {
        let eng = engine();

        let wrong_ids: Vec<MemoryId> = (0..12)
            .map(|i| {
                let ty = if i % 2 == 0 {
                    MemoryType::Insight
                } else {
                    MemoryType::BugFix
                };
                let note = note(
                    Namespace::Project("rb".into()),
                    &format!("wrong candidate {i}"),
                    ty,
                    10,
                    &["wrong"],
                );
                let id = note.id.clone();
                eng.backend().insert_note(note);
                id
            })
            .collect();
        let matching_ids: Vec<MemoryId> = (0..3)
            .map(|i| {
                let note = note(
                    Namespace::Project("rb".into()),
                    &format!("matching candidate {i}"),
                    MemoryType::BugFix,
                    1,
                    &["keep"],
                );
                let id = note.id.clone();
                eng.backend().insert_note(note);
                id
            })
            .collect();
        eng.backend().set_keyword_results(wrong_ids);
        // Distance 0.5 (cosine sim 0.5): real-but-modest vector signal, so the
        // matching candidates clear the W1.3 score floor while still carrying
        // no keyword/graph signal — the test exercises filter-before-rank, not
        // prior-only junk (which the floor now drops by design).
        eng.backend()
            .set_vector_results(matching_ids.iter().cloned().map(|id| (id, 0.5)).collect());

        let results = eng
            .recall(
                "candidate",
                3,
                &rb_types::RecallFilter {
                    types: vec![MemoryType::BugFix],
                    tags: vec!["keep".to_string()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        assert_eq!(results.len(), 3);
        assert!(results.iter().all(|r| matching_ids.contains(&r.memory.id)));
    }

    #[tokio::test]
    async fn session_prior_preserves_relevant_capture_but_excludes_prior_only_chatter() {
        let eng = engine();
        let durable = note(
            Namespace::Project("rb".into()),
            "durable deployment convention",
            MemoryType::Insight,
            6,
            &[],
        );
        let mut captured = note(
            Namespace::Project("rb".into()),
            "session deployment decision",
            MemoryType::Insight,
            6,
            &[],
        );
        captured.session_id = Some("captured-session".into());
        captured.confidence = 0.7;
        let mut chatter = note(
            Namespace::Project("rb".into()),
            "unrelated session chatter",
            MemoryType::Insight,
            6,
            &[],
        );
        chatter.session_id = Some("other-session".into());
        chatter.confidence = 0.7;
        let expected = vec![durable.id.clone(), captured.id.clone()];
        eng.backend().set_keyword_results(expected.clone());
        eng.backend()
            .set_vector_results(vec![(chatter.id.clone(), 2.0)]);
        for candidate in [durable, captured, chatter] {
            eng.backend().insert_note(candidate);
        }
        let results = eng
            .recall("deployment", 5, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(
            results
                .into_iter()
                .map(|hit| hit.memory.id)
                .collect::<Vec<_>>(),
            expected,
            "durable facts outrank relevant captures; unrelated priors never qualify"
        );
    }

    #[tokio::test]
    async fn session_prior_promotes_durable_graph_hit_beyond_channel_limit() {
        for mode in [FusionMode::Linear, FusionMode::Rrf] {
            let now = chrono::Utc::now();
            // This test isolates the source-prior/floor interaction (W1.3):
            // its prior-only junk scores sit below the calibrated abstention
            // bar (Vikunja #62) on purpose, so the gate is disabled here.
            let eng = engine()
                .with_fixed_now(now)
                .with_fusion_mode(mode)
                .with_abstain_threshold(None);
            let ids = seed_notes(&eng, 5, |i, note| {
                note.created_at = now;
                if i < 4 {
                    note.session_id = Some(format!("session-{i}"));
                    note.confidence = 0.7;
                } else {
                    note.importance = 10;
                    note.confidence = 1.0;
                }
            })
            .await;
            // A one-result recall fetches four hits per channel. The four
            // session captures match both keyword and vector retrieval, while
            // their durable decision is reached only through a direct link.
            let sessions = &ids[..4];
            let durable = &ids[4];
            eng.backend().set_keyword_results(sessions.to_vec());
            eng.backend()
                .set_vector_results(sessions.iter().cloned().map(|id| (id, 0.5)).collect());
            eng.backend()
                .set_graph_neighbors(ids[0].clone(), vec![(durable.clone(), 1)]);

            // Before source adjustment all four captures outrank the durable
            // hit under either fusion mode. Afterwards the durable hit wins:
            // Linear 0.25 versus at most 0.2125; RRF 1/60 versus 0.0085.
            let results = eng
                .recall("decision", 1, &rb_types::RecallFilter::default())
                .await
                .unwrap();
            assert_eq!(
                results
                    .into_iter()
                    .map(|hit| hit.memory.id)
                    .collect::<Vec<_>>(),
                vec![durable.clone()],
                "{mode:?} must apply the source prior before discarding merged candidates"
            );
        }
    }

    #[tokio::test]
    async fn recall_ranks_all_candidates_with_finite_descending_scores() {
        // NOTE: importance does NOT decide ordering between near-identical
        // candidates (keyword-rank position dominates, see RANKING NOTE), so we
        // assert the honest invariants: every candidate is returned, scores are
        // finite, and the result is sorted descending. Importance-driven order
        // is covered by the deterministic `list` test in Task 20.
        let eng = engine();
        let _low = seed(&eng, "ranking probe content", MemoryType::Insight, 2, &[]).await;
        let _high = seed(&eng, "ranking probe content", MemoryType::Insight, 9, &[]).await;
        let results = eng
            .recall("ranking probe", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.score.is_finite()));
        assert!(results[0].score >= results[1].score);
    }

    #[tokio::test]
    async fn engine_defaults_to_linear_fusion() {
        let eng = engine();
        assert_eq!(eng.fusion_mode(), rb_search::FusionMode::Linear);
    }

    #[tokio::test]
    async fn with_fusion_mode_selects_rrf_and_recall_still_returns_results() {
        let eng = engine().with_fusion_mode(rb_search::FusionMode::Rrf);
        assert_eq!(eng.fusion_mode(), rb_search::FusionMode::Rrf);
        seed(
            &eng,
            "alpha topic about sqlite",
            MemoryType::Insight,
            5,
            &[],
        )
        .await;
        seed(&eng, "beta topic about tokio", MemoryType::Insight, 5, &[]).await;
        let results = eng
            .recall("topic", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        // RRF path returns ranked results with finite, descending scores.
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.score.is_finite()));
        assert!(results[0].score >= results[1].score);
    }

    #[tokio::test]
    async fn recall_flags_both_contradicting_memories_as_contested() {
        // Feature C: create A and B, link A contradicts B, recall -> both flagged.
        let eng = engine();
        let a = seed(
            &eng,
            "claim alpha about caching",
            MemoryType::Insight,
            5,
            &[],
        )
        .await;
        let b = seed(
            &eng,
            "claim alpha says no caching",
            MemoryType::Insight,
            5,
            &[],
        )
        .await;
        eng.backend().link_contradicts(&a, &b);

        let results = eng
            .recall("alpha", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 2);
        // both endpoints of the active contradicts link are contested.
        assert!(results.iter().all(|r| r.memory.contested));
    }

    #[tokio::test]
    async fn recall_does_not_flag_uncontested_memories() {
        let eng = engine();
        seed(&eng, "uncontested note one", MemoryType::Insight, 5, &[]).await;
        seed(&eng, "uncontested note two", MemoryType::Insight, 5, &[]).await;
        let results = eng
            .recall("note", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| !r.memory.contested));
    }

    #[tokio::test]
    async fn recall_is_fail_open_when_contradiction_lookup_errors() {
        // Feature C fail-open: a forced contradiction-lookup error must NOT fail
        // recall; results return UNFLAGGED.
        let eng = engine();
        let a = seed(&eng, "claim x yes", MemoryType::Insight, 5, &[]).await;
        let b = seed(&eng, "claim x no", MemoryType::Insight, 5, &[]).await;
        eng.backend().link_contradicts(&a, &b);
        eng.backend().set_fail_contradicts(true);

        let outcome = eng
            .recall_with_status("claim", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert!(outcome.snapshot.is_none());
        let results = outcome.results;
        assert_eq!(results.len(), 2, "recall still succeeds on lookup error");
        assert!(
            results.iter().all(|r| !r.memory.contested),
            "fail-open => unflagged"
        );
    }

    #[tokio::test]
    async fn recall_low_confidence_wrong_memory_ranks_below_high_confidence_correct() {
        // Poison scenario at the engine level: two equally-matching memories where
        // the wrong one has low confidence. The confidence dampener must rank the
        // high-confidence (correct) one first.
        let eng = engine();
        let correct = note(
            Namespace::Project("rb".into()),
            "shared probe content",
            MemoryType::Insight,
            5,
            &[],
        );
        let mut wrong = note(
            Namespace::Project("rb".into()),
            "shared probe content",
            MemoryType::Insight,
            5,
            &[],
        );
        wrong.confidence = 0.3; // low confidence "poison", above the recall floor
        let correct_id = correct.id.clone();
        let wrong_id = wrong.id.clone();
        // Same vector distance for both so only confidence separates them.
        eng.backend().insert_note(correct);
        eng.backend().insert_note(wrong);
        eng.backend().set_keyword_results(Vec::new());
        eng.backend()
            .set_vector_results(vec![(wrong_id.clone(), 0.2), (correct_id.clone(), 0.2)]);

        let results = eng
            .recall("probe", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(
            results[0].memory.id, correct_id,
            "high-confidence correct memory ranks first"
        );
        assert_eq!(results[1].memory.id, wrong_id);
        assert!(results[0].score > results[1].score);
    }

    #[tokio::test]
    async fn recall_and_context_exclude_rows_at_the_confidence_floor() {
        let eng = engine();
        let ns = Namespace::Project("rb".into());
        let kept = note(
            ns.clone(),
            "floor probe content",
            MemoryType::Constraint,
            9,
            &[],
        );
        let mut exhausted = note(ns, "floor probe content", MemoryType::Constraint, 9, &[]);
        // Two `wrong` verdicts on a 0.7 hook capture land here (f32 arithmetic).
        exhausted.confidence = 0.7 - 0.3 - 0.3;
        let (kept_id, exhausted_id) = (kept.id.clone(), exhausted.id.clone());
        eng.backend().insert_note(kept);
        eng.backend().insert_note(exhausted);
        eng.backend().set_keyword_results(Vec::new());
        eng.backend()
            .set_vector_results(vec![(exhausted_id.clone(), 0.1), (kept_id.clone(), 0.2)]);

        let results = eng
            .recall("probe", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        let ids: Vec<_> = results.iter().map(|r| r.memory.id.clone()).collect();
        assert_eq!(
            ids,
            vec![kept_id.clone()],
            "floor row must never be recalled"
        );

        let context = eng.context().await.unwrap();
        assert!(context.stable.iter().all(|entry| entry.id != exhausted_id));
        assert!(context.stable.iter().any(|entry| entry.id == kept_id));
    }

    #[tokio::test]
    async fn get_surfaces_contested_flag() {
        let eng = engine();
        let a = eng.remember(input("a contested side", 5)).await.unwrap();
        let b = eng.remember(input("b contested side", 5)).await.unwrap();
        eng.backend().link_contradicts(&a, &b);
        let got = eng.get(a.clone()).await.unwrap().unwrap();
        assert!(got.contested, "get payload carries the contested flag");
        // a memory with no contradicts link is not contested.
        let c = eng.remember(input("c lonely", 5)).await.unwrap();
        let got_c = eng.get(c).await.unwrap().unwrap();
        assert!(!got_c.contested);
    }

    #[tokio::test]
    async fn list_surfaces_contested_flag() {
        let eng = engine();
        let a = eng.remember(input("list a", 5)).await.unwrap();
        let b = eng.remember(input("list b", 5)).await.unwrap();
        eng.backend().link_contradicts(&a, &b);
        let notes = eng
            .list(&rb_types::RecallFilter::default(), 10)
            .await
            .unwrap();
        assert!(notes.iter().find(|n| n.id == a).unwrap().contested);
        assert!(notes.iter().find(|n| n.id == b).unwrap().contested);
    }

    #[tokio::test]
    async fn recall_empty_store_returns_empty() {
        let eng = engine();
        let results = eng
            .recall("anything", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn recall_bumps_access_count_on_returned_results() {
        let eng = engine();
        seed(&eng, "alpha sqlite topic", MemoryType::Insight, 5, &[]).await;
        seed(&eng, "beta tokio topic", MemoryType::Insight, 5, &[]).await;
        let results = eng
            .recall("topic", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 2);
        // each returned id had its access recorded.
        for r in &results {
            let note = eng.backend().note_of(&r.memory.id).unwrap();
            assert_eq!(note.access_count, 1);
        }
    }

    #[tokio::test]
    async fn recall_record_access_failure_does_not_fail_recall() {
        let eng = engine();
        seed(&eng, "probe content", MemoryType::Insight, 5, &[]).await;
        eng.backend().set_fail_record_access(true);
        // Recall still returns its results despite record_access failing.
        let results = eng
            .recall("probe", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        // record_access was attempted (best-effort), even though it errored.
        assert!(eng.backend().record_access_count() >= 1);
    }

    #[tokio::test]
    async fn get_bumps_access_count_when_found() {
        let eng = engine();
        let id = eng.remember(input("findable", 5)).await.unwrap();
        let before = eng.backend().note_of(&id).unwrap().access_count;
        let got = eng.get(id.clone()).await.unwrap().unwrap();
        assert_eq!(got.id, id);
        // access recorded after a successful get.
        assert_eq!(eng.backend().note_of(&id).unwrap().access_count, before + 1);
    }

    #[tokio::test]
    async fn get_returns_stored_note_or_none() {
        let eng = engine();
        let id = eng.remember(input("findable", 5)).await.unwrap();
        assert!(eng.get(id.clone()).await.unwrap().is_some());
        assert!(eng.get(rb_types::MemoryId::new()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn get_does_not_return_cross_namespace_note() {
        let eng = engine();
        let cross = note(
            Namespace::Project("other".into()),
            "foreign note",
            MemoryType::Insight,
            5,
            &[],
        );
        let cross_id = cross.id.clone();
        eng.backend().insert_note(cross);

        assert!(eng.get(cross_id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn list_orders_by_recency_and_honors_min_importance() {
        let eng = engine();
        seed(&eng, "first", MemoryType::Insight, 3, &[]).await;
        seed(&eng, "second", MemoryType::Insight, 9, &[]).await;
        let all = eng
            .list(&rb_types::RecallFilter::default(), 10)
            .await
            .unwrap();
        assert_eq!(all.len(), 2);
        // most recent first (second was inserted last).
        assert_eq!(all[0].content, "second");
        let important = eng
            .list(
                &rb_types::RecallFilter {
                    min_importance: Some(8),
                    ..Default::default()
                },
                10,
            )
            .await
            .unwrap();
        assert_eq!(important.len(), 1);
        assert_eq!(important[0].importance, 9);
    }

    #[tokio::test]
    async fn update_mutates_then_get_reflects_change() {
        let eng = engine();
        let id = eng.remember(input("old body", 5)).await.unwrap();
        let updates = rb_types::MemoryUpdates {
            importance: Some(9),
            tags: Some(vec!["updated".to_string()]),
            ..Default::default()
        };
        eng.update(id.clone(), updates).await.unwrap();
        let note = eng.get(id).await.unwrap().unwrap();
        assert_eq!(note.content, "old body");
        assert_eq!(note.importance, 9);
        assert_eq!(note.tags, vec!["updated".to_string()]);
    }

    #[tokio::test]
    async fn update_rejects_content_edits_to_keep_embeddings_consistent() {
        let eng = engine();
        let id = eng.remember(input("old body", 5)).await.unwrap();
        let err = eng
            .update(
                id.clone(),
                rb_types::MemoryUpdates {
                    content: Some("new body".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        // Must be the validation-class variant: error_map forwards its message
        // verbatim, so the client sees the guidance instead of "internal error".
        assert!(matches!(err, rb_types::Error::InvalidArgument(_)));
        assert!(err
            .to_string()
            .contains("content updates are not supported"));
        let note = eng.get(id).await.unwrap().unwrap();
        assert_eq!(note.content, "old body");
    }

    #[tokio::test]
    async fn update_rejects_out_of_range_importance() {
        let eng = engine();
        let id = eng.remember(input("valid", 5)).await.unwrap();
        for bad in [0, 11] {
            let err = eng
                .update(
                    id.clone(),
                    rb_types::MemoryUpdates {
                        importance: Some(bad),
                        ..Default::default()
                    },
                )
                .await
                .unwrap_err();
            assert!(err.to_string().contains("importance"), "got {err}");
        }
    }

    #[tokio::test]
    async fn update_sets_confidence_then_get_reflects_change() {
        // W2.2: confidence is settable through the user-facing update path.
        let eng = engine();
        let id = eng.remember(input("trusted at first", 5)).await.unwrap();
        eng.update(
            id.clone(),
            rb_types::MemoryUpdates {
                confidence: Some(0.3),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let note = eng.get(id).await.unwrap().unwrap();
        assert!((note.confidence - 0.3).abs() < f32::EPSILON);
    }

    #[tokio::test]
    async fn update_rejects_out_of_range_confidence() {
        let eng = engine();
        let id = eng.remember(input("valid", 5)).await.unwrap();
        for bad in [-0.1f32, 1.5, f32::NAN] {
            let err = eng
                .update(
                    id.clone(),
                    rb_types::MemoryUpdates {
                        confidence: Some(bad),
                        ..Default::default()
                    },
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, rb_types::Error::InvalidArgument(_)),
                "confidence {bad} must be InvalidArgument, got {err:?}"
            );
            assert!(err.to_string().contains("confidence"), "got {err}");
        }
    }

    #[tokio::test]
    async fn update_does_not_mutate_cross_namespace_note() {
        let eng = engine();
        let cross = note(
            Namespace::Project("other".into()),
            "foreign body",
            MemoryType::Insight,
            5,
            &[],
        );
        let cross_id = cross.id.clone();
        eng.backend().insert_note(cross);

        let _ = eng
            .update(
                cross_id.clone(),
                rb_types::MemoryUpdates {
                    importance: Some(9),
                    ..Default::default()
                },
            )
            .await;

        let note = eng.backend().note_of(&cross_id).unwrap();
        assert_eq!(note.content, "foreign body");
    }

    #[tokio::test]
    async fn link_contradicts_makes_both_sides_contested_on_get() {
        // W2.2 e2e: the user-facing link op is the contradicts producer; the
        // existing read-side annotation must then surface contested on BOTH
        // endpoints.
        let eng = engine();
        let a = eng.remember(input("use tabs", 5)).await.unwrap();
        let b = eng.remember(input("use spaces", 5)).await.unwrap();
        eng.link(
            a.clone(),
            b.clone(),
            rb_types::LinkType::Contradicts,
            Some("team flip-flopped".to_string()),
        )
        .await
        .unwrap();
        let got_a = eng.get(a).await.unwrap().unwrap();
        let got_b = eng.get(b).await.unwrap().unwrap();
        assert!(got_a.contested, "source of a contradicts link is contested");
        assert!(got_b.contested, "target of a contradicts link is contested");
    }

    #[tokio::test]
    async fn link_rejects_self_supersedes_missing_and_duplicate() {
        let eng = engine();
        let a = eng.remember(input("a", 5)).await.unwrap();
        let b = eng.remember(input("b", 5)).await.unwrap();

        let err = eng
            .link(a.clone(), a.clone(), rb_types::LinkType::References, None)
            .await
            .unwrap_err();
        assert!(matches!(err, rb_types::Error::InvalidArgument(_)), "{err}");

        let err = eng
            .link(a.clone(), b.clone(), rb_types::LinkType::Supersedes, None)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("supersedes"),
            "supersedes must be rejected with guidance: {err}"
        );

        let missing = MemoryId::new();
        let err = eng
            .link(
                a.clone(),
                missing.clone(),
                rb_types::LinkType::References,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, rb_types::Error::NotFound(_)), "{err}");

        eng.link(a.clone(), b.clone(), rb_types::LinkType::References, None)
            .await
            .unwrap();
        let err = eng
            .link(a.clone(), b.clone(), rb_types::LinkType::References, None)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, rb_types::Error::InvalidArgument(message) if message == &format!("a references link from {a} to {b} already exists")),
            "duplicate edge must be a clean validation error: {err}"
        );
    }

    #[tokio::test]
    async fn link_does_not_cross_namespaces() {
        // Both endpoints must be visible in the caller's namespace; a foreign
        // memory is NotFound, not linkable.
        let eng = engine();
        let local = eng.remember(input("local", 5)).await.unwrap();
        let foreign = note(
            Namespace::Project("other".into()),
            "foreign",
            MemoryType::Insight,
            5,
            &[],
        );
        let foreign_id = foreign.id.clone();
        eng.backend().insert_note(foreign);
        let err = eng
            .link(local, foreign_id, rb_types::LinkType::Contradicts, None)
            .await
            .unwrap_err();
        assert!(matches!(err, rb_types::Error::NotFound(_)), "{err}");
    }

    #[tokio::test]
    async fn feedback_nudges_confidence_for_a_known_memory() {
        let eng = engine();
        let id = eng.remember(input("decision", 5)).await.unwrap();
        // A fresh MCP/CLI write starts at the full-trust 1.0 baseline.
        let before = eng.get(id.clone()).await.unwrap().unwrap().confidence;
        assert!((before - 1.0).abs() < 1e-6);

        let after = eng
            .feedback(
                id.clone(),
                rb_types::FeedbackKind::Wrong,
                &Provenance::default(),
            )
            .await
            .unwrap();
        assert!(
            (after - 0.70).abs() < 1e-6,
            "1.0 - 0.30 = 0.70, got {after}"
        );
        let stored = eng.get(id.clone()).await.unwrap().unwrap().confidence;
        assert!((stored - 0.70).abs() < 1e-6, "get reflects the nudge");

        let after2 = eng
            .feedback(id, rb_types::FeedbackKind::Helpful, &Provenance::default())
            .await
            .unwrap();
        assert!(
            (after2 - 0.75).abs() < 1e-6,
            "0.70 + 0.05 = 0.75, got {after2}"
        );
    }

    #[tokio::test]
    async fn feedback_rejects_unknown_and_cross_namespace() {
        let eng = engine();
        // Missing id => NotFound.
        let err = eng
            .feedback(
                MemoryId::new(),
                rb_types::FeedbackKind::Helpful,
                &Provenance::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, rb_types::Error::NotFound(_)), "{err}");

        // A memory in another namespace is invisible to this engine => NotFound.
        let foreign = note(
            Namespace::Project("other".into()),
            "foreign",
            MemoryType::Insight,
            5,
            &[],
        );
        let foreign_id = foreign.id.clone();
        eng.backend().insert_note(foreign);
        let err = eng
            .feedback(
                foreign_id,
                rb_types::FeedbackKind::Stale,
                &Provenance::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, rb_types::Error::NotFound(_)), "{err}");
    }

    #[tokio::test]
    async fn feedback_rejects_an_archived_memory() {
        // Feedback is about live, recallable memories; an archived (soft-deleted)
        // target is a caller error => NotFound (the `graph` active-scope rule).
        let eng = engine();
        let id = eng.remember(input("doomed but graded", 5)).await.unwrap();
        eng.delete(id.clone()).await.unwrap();
        let err = eng
            .feedback(id, rb_types::FeedbackKind::Wrong, &Provenance::default())
            .await
            .unwrap_err();
        assert!(matches!(err, rb_types::Error::NotFound(_)), "{err}");
    }

    #[tokio::test]
    async fn delete_soft_archives_the_note() {
        let eng = engine();
        let id = eng.remember(input("doomed", 5)).await.unwrap();
        eng.delete(id.clone()).await.unwrap();
        let note = eng.get(id).await.unwrap().unwrap();
        assert!(note.archived_at.is_some());
    }

    #[tokio::test]
    async fn delete_does_not_archive_cross_namespace_note() {
        let eng = engine();
        let cross = note(
            Namespace::Project("other".into()),
            "foreign body",
            MemoryType::Insight,
            5,
            &[],
        );
        let cross_id = cross.id.clone();
        eng.backend().insert_note(cross);

        let _ = eng.delete(cross_id.clone()).await;

        let note = eng.backend().note_of(&cross_id).unwrap();
        assert!(note.archived_at.is_none());
    }

    #[tokio::test]
    async fn graph_returns_connected_notes() {
        let eng = engine();
        let id = eng.remember(input("anchor", 5)).await.unwrap();
        let active = note(
            Namespace::Project("rb".into()),
            "same namespace active",
            MemoryType::Insight,
            5,
            &[],
        );
        let cross = note(
            Namespace::Project("other".into()),
            "foreign neighbor",
            MemoryType::Insight,
            5,
            &[],
        );
        let mut archived = note(
            Namespace::Project("rb".into()),
            "archived neighbor",
            MemoryType::Insight,
            5,
            &[],
        );
        archived.archived_at = Some(chrono::Utc::now());
        let active_id = active.id.clone();
        let cross_id = cross.id.clone();
        let archived_id = archived.id.clone();
        eng.backend().insert_note(active);
        eng.backend().insert_note(cross);
        eng.backend().insert_note(archived);
        eng.backend().set_graph_neighbors(
            id.clone(),
            vec![
                (cross_id.clone(), 1),
                (archived_id.clone(), 1),
                (active_id.clone(), 2),
            ],
        );

        let neighbors = eng.graph(id, 2).await.unwrap();
        assert_eq!(neighbors.len(), 1);
        assert_eq!(neighbors[0].id, active_id);

        eng.backend()
            .set_graph_neighbors(cross_id.clone(), vec![(active_id, 1)]);
        let cross_anchor_neighbors = eng.graph(cross_id, 2).await.unwrap();
        assert!(cross_anchor_neighbors.is_empty());
    }

    #[tokio::test]
    async fn recall_does_not_leak_cross_namespace_or_archived_graph_neighbors() {
        let eng = engine();
        let anchor = seed(&eng, "anchor topic", MemoryType::Insight, 5, &[]).await;
        let active = note(
            Namespace::Project("rb".into()),
            "same namespace active graph result",
            MemoryType::Insight,
            5,
            &[],
        );
        let cross = note(
            Namespace::Project("other".into()),
            "foreign graph result",
            MemoryType::Insight,
            5,
            &[],
        );
        let mut archived = note(
            Namespace::Project("rb".into()),
            "archived graph result",
            MemoryType::Insight,
            5,
            &[],
        );
        archived.archived_at = Some(chrono::Utc::now());
        let active_id = active.id.clone();
        let cross_id = cross.id.clone();
        let archived_id = archived.id.clone();
        eng.backend().insert_note(active);
        eng.backend().insert_note(cross);
        eng.backend().insert_note(archived);
        eng.backend().set_keyword_results(vec![anchor.clone()]);
        eng.backend().set_vector_results(Vec::new());
        eng.backend().set_graph_neighbors(
            anchor,
            vec![
                (cross_id.clone(), 1),
                (archived_id.clone(), 1),
                (active_id, 2),
            ],
        );

        let results = eng
            .recall("topic", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();

        assert!(results.iter().all(|r| {
            r.memory.namespace == Namespace::Project("rb".into()) && r.memory.archived_at.is_none()
        }));
        assert!(!results.iter().any(|r| r.memory.id == cross_id));
        assert!(!results.iter().any(|r| r.memory.id == archived_id));
    }

    #[tokio::test]
    async fn context_selects_stable_types_before_cutoff_with_deterministic_ties() {
        use std::str::FromStr as _;
        let eng = engine();
        let timestamp = chrono::DateTime::parse_from_rfc3339("2025-01-01T00:00:00Z")
            .unwrap()
            .to_utc();
        let mut preference = note(
            Namespace::Project("rb".into()),
            "old stable preference",
            MemoryType::Preference,
            2,
            &[],
        );
        preference.created_at = timestamp - chrono::Duration::days(1);
        let preference_id = preference.id.clone();
        eng.backend().insert_note(preference);
        for i in 0..60 {
            let mut activity = note(
                Namespace::Project("rb".into()),
                "new activity",
                MemoryType::Insight,
                9,
                &[],
            );
            activity.created_at = timestamp;
            eng.backend().insert_note(activity);
            let mut quarantine = note(
                Namespace::Project("rb".into()),
                "quarantined constraint",
                MemoryType::Constraint,
                9,
                &[],
            );
            quarantine.origin_channel = Some(rb_types::WriteChannel::Http);
            quarantine.created_at = timestamp;
            eng.backend().insert_note(quarantine);
            let mut stable = note(
                Namespace::Project("rb".into()),
                &format!("decision {i}"),
                MemoryType::ArchitectureDecision,
                8,
                &[],
            );
            stable.created_at = timestamp;
            stable.id = MemoryId::from_str(&format!("00000000-0000-4000-8000-{i:012}")).unwrap();
            eng.backend().insert_note(stable);
        }
        let context = eng.context().await.unwrap();
        assert_eq!(context.stable.len(), 50);
        let ids: Vec<_> = context
            .stable
            .iter()
            .map(|entry| entry.id.as_uuid())
            .collect();
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(context
            .stable
            .iter()
            .all(|entry| entry.memory_type == MemoryType::ArchitectureDecision));
        // Raising the older preference proves eligibility, not recency of activity,
        // controls membership; an unchanged corpus repeats the identical ordering.
        let mut preference = eng.backend().note_of(&preference_id).unwrap();
        preference.importance = 9;
        eng.backend().insert_note(preference);
        let next = eng.context().await.unwrap();
        assert_eq!(next.stable[0].id, preference_id);
        let again = eng.context().await.unwrap();
        assert_eq!(next.snapshot, again.snapshot);
        assert_eq!(
            next.stable
                .iter()
                .map(|entry| &entry.id)
                .collect::<Vec<_>>(),
            again
                .stable
                .iter()
                .map(|entry| &entry.id)
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn context_invalidates_commit_currentness_when_repository_evidence_is_lost() {
        struct SwitchableRepo(AtomicUsize);
        impl crate::RepoStateProvider for SwitchableRepo {
            fn snapshot(&self) -> Option<rb_types::RepoSnapshot> {
                match self.0.load(Ordering::SeqCst) {
                    0 => Some(rb_types::RepoSnapshot::at("aaaaaaaa")),
                    1 => None,
                    _ => Some(rb_types::RepoSnapshot {
                        head: None,
                        clean_worktree: true,
                    }),
                }
            }
        }
        let repo = Arc::new(SwitchableRepo(AtomicUsize::new(0)));
        let eng = engine().with_repo_state_provider(repo.clone());
        let mut bound = note(
            Namespace::Project("rb".into()),
            "use transactions",
            MemoryType::Constraint,
            9,
            &[],
        );
        bound
            .anchors
            .push(rb_types::MemoryAnchor::new(rb_types::AnchorKind::Commit, "aaaaaaaa").unwrap());
        let bound_id = bound.id.clone();
        eng.backend().insert_note(bound);
        let unbound = note(
            Namespace::Project("rb".into()),
            "prefer concise output",
            MemoryType::Preference,
            8,
            &[],
        );
        let unbound_id = unbound.id.clone();
        eng.backend().insert_note(unbound);
        let known = eng.context().await.unwrap();
        repo.0.store(1, Ordering::SeqCst);
        let unknown = eng.context().await.unwrap();
        repo.0.store(2, Ordering::SeqCst);
        let unresolved = eng.context().await.unwrap();
        repo.0.store(0, Ordering::SeqCst);
        let recovered = eng.context().await.unwrap();
        let entry = |context: &rb_types::ProjectContext, id: &MemoryId| {
            context
                .stable
                .iter()
                .find(|entry| &entry.id == id)
                .unwrap()
                .clone()
        };
        assert_ne!(
            entry(&known, &bound_id).fingerprint,
            entry(&unknown, &bound_id).fingerprint
        );
        assert_eq!(entry(&unknown, &bound_id), entry(&unresolved, &bound_id));
        assert_eq!(entry(&known, &bound_id), entry(&recovered, &bound_id));
        assert_eq!(entry(&known, &unbound_id), entry(&unknown, &unbound_id));
        assert!(known
            .stable
            .iter()
            .chain(&unknown.stable)
            .all(|entry| !entry.stale));
    }

    #[tokio::test]
    async fn context_fails_closed_on_lost_dispute_state_and_changing_repository() {
        struct MovingRepo(std::sync::atomic::AtomicUsize);
        impl crate::RepoStateProvider for MovingRepo {
            fn snapshot(&self) -> Option<rb_types::RepoSnapshot> {
                Some(rb_types::RepoSnapshot::at(&format!(
                    "{}",
                    self.0.fetch_add(1, Ordering::SeqCst)
                )))
            }
        }
        let eng = engine();
        seed(
            &eng,
            "standing decision",
            MemoryType::ArchitectureDecision,
            8,
            &[],
        )
        .await;
        eng.backend().set_fail_contradicts(true);
        assert!(eng.context().await.is_err());
        eng.backend().set_fail_contradicts(false);
        eng.backend().set_fail_snapshot(true);
        assert!(eng.context().await.is_err());
        eng.backend().set_fail_snapshot(false);
        eng.backend().set_changing_snapshot(true);
        assert!(matches!(
            eng.context().await,
            Err(rb_types::Error::StalePlan(_))
        ));
        eng.backend().set_changing_snapshot(false);
        let eng = eng
            .with_repo_state_provider(Arc::new(MovingRepo(std::sync::atomic::AtomicUsize::new(0))));
        assert!(matches!(
            eng.context().await,
            Err(rb_types::Error::StalePlan(_))
        ));
    }

    use crate::test_support::{FailingEnricher, FixedEnricher};

    #[tokio::test]
    async fn policy_merge_keeps_authorship_and_gates_the_actor() {
        let eng = engine()
            .with_enricher(Arc::new(FixedEnricher))
            .with_write_gate(rb_types::WriteGateConfig {
                default: rb_types::WriteGatePolicy {
                    permitted_channels: vec![rb_types::WriteChannel::Cli],
                    ..Default::default()
                },
                namespaces: Default::default(),
            });
        let mut a = MemoryNote::new(
            Namespace::Project("rb".into()),
            "original".into(),
            MemoryType::Insight,
            3,
        );
        a.summary = "original summary".into();
        a.origin_source = Some("hook".into());
        a.origin_channel = Some(rb_types::WriteChannel::Hook);
        a.session_id = Some("session".into());
        a.confidence = 0.7;
        a.access_count = 8;
        let err = eng
            .compose_policy_merge(&a, 8, Some(rb_types::WriteChannel::Http))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("channel_not_permitted"));
        let (merged, vector) = eng
            .compose_policy_merge(&a, 8, Some(rb_types::WriteChannel::Cli))
            .await
            .unwrap();
        assert_ne!(merged.id, a.id);
        assert_eq!(merged.summary, "original summary");
        assert!(merged.tags.is_empty() && merged.keywords.is_empty());
        assert_eq!(merged.access_count, 0);
        assert_eq!(merged.importance, 8);
        assert_eq!(merged.origin_source, a.origin_source);
        assert_eq!(merged.origin_channel, a.origin_channel);
        assert_eq!(merged.trust_class, a.trust_class);
        assert_eq!(merged.session_id, a.session_id);
        assert_eq!(merged.confidence, a.confidence);
        assert_eq!(vector.unwrap().len(), 16);
    }

    #[tokio::test]
    async fn remember_with_enricher_fills_empty_keywords_tags_and_summary() {
        let eng = engine().with_enricher(Arc::new(FixedEnricher));
        // caller leaves keywords/tags empty -> enricher fills them.
        let id = eng.remember(input("some content body", 5)).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        assert_eq!(note.summary, "enriched summary");
        assert_eq!(note.keywords, vec!["enrkw".to_string()]);
        assert_eq!(note.tags, vec!["enrtag".to_string()]);
    }

    #[tokio::test]
    async fn remember_with_enricher_preserves_caller_supplied_keywords_and_tags() {
        let eng = engine().with_enricher(Arc::new(FixedEnricher));
        let mut inp = input("body", 5);
        inp.keywords = vec!["caller".to_string()];
        inp.tags = vec!["callertag".to_string()];
        let id = eng.remember(inp).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        // explicit caller values win over the enricher.
        assert_eq!(note.keywords, vec!["caller".to_string()]);
        assert_eq!(note.tags, vec!["callertag".to_string()]);
        // summary still comes from the enricher (caller never supplies it).
        assert_eq!(note.summary, "enriched summary");
    }

    #[tokio::test]
    async fn remember_applies_enricher_confidence_when_caller_sent_no_prior() {
        // W2.2: the enricher is a trust producer — its declared confidence
        // lands on the note when the caller expressed no prior (confidence
        // None), overriding the 1.0 baseline.
        let eng = engine().with_enricher(Arc::new(FixedEnricher));
        let id = eng.remember(input("body", 5)).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        assert!(
            (note.confidence - 0.6).abs() < f32::EPSILON,
            "FixedEnricher declares 0.6, got {}",
            note.confidence
        );
    }

    #[tokio::test]
    async fn remember_keeps_explicit_caller_confidence_over_the_enricher() {
        // An explicit caller prior (hook captures write 0.7) always wins.
        let eng = engine().with_enricher(Arc::new(FixedEnricher));
        let mut inp = input("body", 5);
        inp.confidence = Some(0.7);
        let id = eng.remember(inp).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        assert!(
            (note.confidence - 0.7).abs() < f32::EPSILON,
            "caller prior must win, got {}",
            note.confidence
        );
    }

    #[tokio::test]
    async fn remember_keeps_explicit_full_trust_over_the_enricher() {
        // Fix #4: an EXPLICIT 1.0 must NOT be downgraded by the enricher. The
        // old sentinel `(confidence - 1.0).abs() < EPSILON` could not tell an
        // explicit 1.0 from the default and would wrongly apply the enricher's
        // 0.6; with Option, Some(1.0) is explicit and is preserved.
        let eng = engine().with_enricher(Arc::new(FixedEnricher));
        let mut inp = input("fully trusted fact", 5);
        inp.confidence = Some(1.0);
        let id = eng.remember(inp).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        assert!(
            (note.confidence - 1.0).abs() < f32::EPSILON,
            "explicit 1.0 must survive enrichment, got {}",
            note.confidence
        );
    }

    #[tokio::test]
    async fn remember_falls_back_to_heuristic_when_enricher_errors() {
        let eng = engine().with_enricher(Arc::new(FailingEnricher));
        let content = "concurrent readers never block the single writer thread";
        let id = eng.remember(input(content, 6)).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        // heuristic summary == trimmed content (< 150 chars); keywords non-empty.
        assert_eq!(note.summary, content);
        assert!(!note.keywords.is_empty());
    }

    // ---- Vikunja #69: channel stamping + retrieval quarantine -------------

    // ---- Vikunja #63: trust ladder + state-bound staleness ---------------

    #[tokio::test]
    async fn measured_memory_outranks_identical_agent_attested_one() {
        // Gate criterion (Vikunja #63): on the same query, otherwise
        // IDENTICAL memories rank by evidence class — measured over attested.
        let eng = engine();
        let ids = seed_notes(&eng, 2, |i, note| {
            // Identical content for both: class is the ONLY differentiator.
            note.content = "identical rank probe kata statement".to_string();
            note.summary = "identical rank probe kata statement".to_string();
            note.trust_class = if i == 0 {
                rb_types::TrustClass::AgentAttested
            } else {
                rb_types::TrustClass::MeasuredCi
            };
        })
        .await;
        let results = eng
            .recall(
                "identical rank probe kata",
                10,
                &rb_types::RecallFilter::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            results.len(),
            2,
            "both admitted: the floor scales with the prior"
        );
        assert_eq!(
            results[0].memory.id, ids[1],
            "the measured_ci row must rank above the agent_attested row"
        );
        assert_eq!(results[1].memory.id, ids[0]);
    }

    #[tokio::test]
    async fn commit_anchored_memory_reports_stale_once_head_moves() {
        // Gate criterion (Vikunja #63): anchored evidence never silently
        // injects as current — once HEAD moves past the anchor, the result
        // is marked STALE.
        use rb_types::{MemoryAnchor, RepoSnapshot};
        let anchored = MemoryAnchor::new(rb_types::AnchorKind::Commit, "aaaaaaaa").unwrap();
        let snapshot = |head: Option<&str>, clean: bool| {
            Some(RepoSnapshot {
                head: head.map(str::to_string),
                clean_worktree: clean,
            })
        };

        let seed = || async {
            let eng = engine();
            let mut inp = input("anchored stale probe decision", 5);
            inp.anchors = vec![anchored.clone()];
            let id = eng.remember(inp).await.unwrap();
            (eng, id)
        };

        // HEAD == anchor, clean worktree: current, not stale.
        let (eng, id) = seed().await;
        let eng = eng.with_repo_state_provider(std::sync::Arc::new(crate::FixedRepoState::new(
            snapshot(Some("aaaaaaaa"), true),
        )));
        let results = eng
            .recall(
                "anchored stale probe",
                10,
                &rb_types::RecallFilter::default(),
            )
            .await
            .unwrap();
        let hit = results.iter().find(|r| r.memory.id == id).unwrap();
        assert!(!hit.stale, "on-anchor + clean = current");

        // HEAD moved past the anchor: STALE, surfaced on the result.
        let (eng, id) = seed().await;
        let eng = eng.with_repo_state_provider(std::sync::Arc::new(crate::FixedRepoState::new(
            snapshot(Some("bbbbbbbb"), true),
        )));
        let results = eng
            .recall(
                "anchored stale probe",
                10,
                &rb_types::RecallFilter::default(),
            )
            .await
            .unwrap();
        let hit = results.iter().find(|r| r.memory.id == id).unwrap();
        assert!(hit.stale, "moved HEAD must mark the anchored memory stale");

        // No provider at all: staleness claims are OFF (never guessed).
        let (eng, id) = seed().await;
        let results = eng
            .recall(
                "anchored stale probe",
                10,
                &rb_types::RecallFilter::default(),
            )
            .await
            .unwrap();
        let hit = results.iter().find(|r| r.memory.id == id).unwrap();
        assert!(!hit.stale, "no provider = no staleness claim");
    }

    /// Recall takes verified file content over the commit rule when the
    /// backend has it, keeps the commit rule on a backend that stores no
    /// observations (the trait default), and fails open to the commit rule
    /// when the observations cannot be read.
    #[tokio::test]
    async fn recall_staleness_uses_backend_observations_and_fails_open() {
        use rb_types::{AnchorObservation, AnchorStatus, MemoryAnchor, StaleReason};
        let mut file = MemoryAnchor::new(rb_types::AnchorKind::File, "src/db.rs").unwrap();
        file.file_hash = Some("a".repeat(64));
        let commit = MemoryAnchor::new(rb_types::AnchorKind::Commit, "aaaaaaaa").unwrap();
        // HEAD has moved past the commit anchor; the worktree is clean.
        let eng = engine().with_repo_state_provider(std::sync::Arc::new(
            crate::FixedRepoState::new(Some(rb_types::RepoSnapshot::at("bbbbbbbb"))),
        ));
        let mut inp = input("observed anchor probe decision", 5);
        inp.anchors = vec![commit, file.clone()];
        let id = eng.remember(inp).await.unwrap();
        let reason = || async {
            let results = eng
                .recall(
                    "observed anchor probe",
                    10,
                    &rb_types::RecallFilter::default(),
                )
                .await
                .unwrap();
            let hit = results.iter().find(|r| r.memory.id == id).unwrap();
            assert_eq!(hit.stale, hit.stale_reason.is_some());
            hit.stale_reason
        };
        let observed = |status: AnchorStatus| rb_types::RecordedObservation {
            observation: AnchorObservation::of(
                id.clone(),
                &file,
                status,
                Some("b".repeat(64)),
                None,
            ),
            state: rb_types::ObservedRepoState {
                head_commit: Some("bbbbbbbb".to_string()),
                worktree_clean: true,
            },
        };

        // A backend with no observations: the commit rule.
        assert_eq!(reason().await, Some(StaleReason::RepoStateChanged));

        eng.backend()
            .set_anchor_observations(id.clone(), vec![observed(AnchorStatus::Unchanged)]);
        assert_eq!(reason().await, None, "verified unchanged at this HEAD");

        eng.backend()
            .set_anchor_observations(id.clone(), vec![observed(AnchorStatus::Changed)]);
        assert_eq!(reason().await, Some(StaleReason::AnchorChanged));

        // Unreadable observations must not fail the recall or hide staleness.
        eng.backend()
            .set_anchor_observations(id.clone(), vec![observed(AnchorStatus::Unchanged)]);
        eng.backend().set_fail_observations(true);
        assert_eq!(reason().await, Some(StaleReason::RepoStateChanged));
        assert!(eng
            .recall_with_status("observed anchor probe", 10, &Default::default())
            .await
            .unwrap()
            .snapshot
            .is_none());
    }

    /// Task 4.6: a pending dependency review marks the result and nothing
    /// else. Same results, same order, same scores; unmarked when the
    /// backend cannot answer.
    #[tokio::test]
    async fn a_pending_dependency_review_marks_results_without_moving_them() {
        // A fixed clock: scores carry a recency term, and this test compares
        // them across separate recalls.
        let eng = engine().with_fixed_now(chrono::Utc::now());
        let mut ids = Vec::new();
        for text in [
            "dependency marker probe alpha",
            "dependency marker probe beta",
            "dependency marker probe gamma",
        ] {
            ids.push(eng.remember(input(text, 5)).await.unwrap());
        }
        let recall = || async {
            eng.recall(
                "dependency marker probe",
                10,
                &rb_types::RecallFilter::default(),
            )
            .await
            .unwrap()
        };
        let shape = |results: &[rb_types::SearchResult]| -> Vec<(MemoryId, f32)> {
            results
                .iter()
                .map(|r| (r.memory.id.clone(), r.score))
                .collect()
        };
        let plain = recall().await;
        assert_eq!(plain.len(), 3);
        assert!(plain.iter().all(|r| !r.dependency_review));

        eng.backend().set_dependency_reviews(vec![ids[1].clone()]);
        let marked = recall().await;
        assert_eq!(shape(&marked), shape(&plain), "rank and score unchanged");
        for result in &marked {
            assert_eq!(result.dependency_review, result.memory.id == ids[1]);
        }
        // The stable context marks it too, with a fingerprint of its own.
        let mut inp = input("a constraint that rests on a retired decision", 9);
        inp.memory_type = MemoryType::Constraint;
        let constraint = eng.remember(inp).await.unwrap();
        let unmarked_entry = eng.context().await.unwrap().stable.remove(0);
        assert!(!unmarked_entry.dependency_review);
        eng.backend()
            .set_dependency_reviews(vec![ids[1].clone(), constraint.clone()]);
        let entry = eng.context().await.unwrap().stable.remove(0);
        assert_eq!(entry.id, constraint);
        assert!(entry.dependency_review);
        assert_ne!(entry.fingerprint, unmarked_entry.fingerprint);

        // Fail open for recall: the same results come back, unmarked. (The
        // corpus now includes the constraint, so compare with a recall of
        // this corpus, not the earlier one.)
        let with_marks = recall().await;
        assert!(with_marks.iter().any(|r| r.dependency_review));
        eng.backend().set_fail_dependency_reviews(true);
        assert!(eng
            .recall_with_status("dependency marker probe", 10, &Default::default())
            .await
            .unwrap()
            .snapshot
            .is_none());
        let degraded = recall().await;
        assert_eq!(shape(&degraded), shape(&with_marks));
        assert!(degraded.iter().all(|r| !r.dependency_review));
    }

    #[tokio::test]
    async fn provenance_channel_lands_on_the_stored_note() {
        let eng = engine();
        let mut inp = input("written over the loopback listener", 5);
        inp.provenance.channel = Some(rb_types::WriteChannel::Http);
        let id = eng.remember(inp).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        assert_eq!(note.origin_channel, Some(rb_types::WriteChannel::Http));
        assert!(note.is_quarantined());

        // Default provenance (direct engine callers) keeps the column empty.
        let id = eng.remember(input("direct engine write", 5)).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        assert_eq!(note.origin_channel, None);
        assert!(!note.is_quarantined());
    }

    #[tokio::test]
    async fn write_gate_rejects_before_anything_reaches_the_backend() {
        // Restrictive per-namespace policy: this project namespace permits
        // only `cli` writes of `bug_fix` memories.
        let policy = rb_types::WriteGatePolicy {
            allowed_types: vec![rb_types::MemoryType::BugFix],
            permitted_channels: vec![rb_types::WriteChannel::Cli],
            ..rb_types::WriteGatePolicy::default()
        };
        let eng = engine().with_write_gate(rb_types::WriteGateConfig {
            default: rb_types::WriteGatePolicy::default(),
            namespaces: vec![(Namespace::Project("rb".into()), policy)]
                .into_iter()
                .collect(),
        });

        // Channel violation: an HTTP-channel write into the restricted
        // namespace never composes and never reaches the backend.
        let mut inp = input("poisoned http write", 5);
        inp.provenance.channel = Some(rb_types::WriteChannel::Http);
        let err = eng.remember(inp).await.unwrap_err();
        assert!(
            err.to_string()
                .contains("[write-gate:channel_not_permitted]"),
            "unexpected error: {err}"
        );

        // Type violation: permitted channel, disallowed type.
        let mut inp = input("insight over cli", 5);
        inp.memory_type = rb_types::MemoryType::Insight;
        inp.provenance.channel = Some(rb_types::WriteChannel::Cli);
        let err = eng.remember(inp).await.unwrap_err();
        assert!(
            err.to_string().contains("[write-gate:type_not_allowed]"),
            "unexpected error: {err}"
        );
        // Both rejections left the backend untouched — nothing composed.
        assert_eq!(eng.backend().count(), 0);

        // The default (permissive) engine still accepts the same write: the
        // gate only bites where a policy restricts.
        let permissive = engine();
        let id = permissive
            .remember(input("permissive default write", 5))
            .await
            .unwrap();
        assert!(permissive.backend().note_of(&id).is_some());
    }

    #[tokio::test]
    async fn recall_and_context_exclude_quarantined_rows_but_list_keeps_them() {
        let eng = engine();
        let _trusted = seed_notes(&eng, 2, |i, note| {
            note.content = format!("quarantine probe trusted fact {i}");
            note.origin_channel = Some(rb_types::WriteChannel::Cli);
        })
        .await;
        let poisoned = seed_notes(&eng, 1, |_, note| {
            note.content = "quarantine probe poisoned fact".to_string();
            note.origin_channel = Some(rb_types::WriteChannel::Http);
        })
        .await;

        // Recall never returns the quarantined row, trusted rows still do.
        let results = eng
            .recall("quarantine probe", 10, &rb_types::RecallFilter::default())
            .await
            .unwrap();
        assert!(
            results.iter().all(|r| r.memory.id != poisoned[0]),
            "quarantined row must never surface in recall"
        );
        assert!(!results.is_empty(), "trusted rows still recall");

        // The context projection (SessionStart digest feed) excludes it too.
        let context = eng.context().await.unwrap();
        assert!(
            context.stable.iter().all(|entry| entry.id != poisoned[0]),
            "quarantined row must never reach the digest feed"
        );

        // list stays visible (quarantine is not silent deletion).
        let listed = eng
            .list(&rb_types::RecallFilter::default(), 10)
            .await
            .unwrap();
        assert!(listed.iter().any(|n| n.id == poisoned[0]));
        assert!(listed
            .iter()
            .find(|n| n.id == poisoned[0])
            .unwrap()
            .is_quarantined());
    }

    #[tokio::test]
    async fn legacy_http_rows_are_quarantined_via_origin_source_fallback() {
        // Pre-migration row: no channel column value, but origin_source was
        // daemon-stamped "http" by the listener. The derived fallback must
        // quarantine it exactly like a stamped row.
        let eng = engine();
        let legacy = seed_notes(&eng, 1, |_, note| {
            note.origin_source = Some("http".to_string());
        })
        .await;
        let results = eng
            .recall(
                "seeded searchable content",
                10,
                &rb_types::RecallFilter::default(),
            )
            .await
            .unwrap();
        assert!(
            results.iter().all(|r| r.memory.id != legacy[0]),
            "legacy http row must be quarantined out of recall"
        );
    }

    #[tokio::test]
    async fn remember_without_enricher_is_unchanged_heuristic_path() {
        let eng = engine(); // no enricher
        let content = "single writer over sqlite wal keeps things correct";
        let id = eng.remember(input(content, 7)).await.unwrap();
        let note = eng.backend().note_of(&id).unwrap();
        assert_eq!(note.summary, content);
        assert!(!note.keywords.is_empty());
    }
}
