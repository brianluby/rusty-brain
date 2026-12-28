//! Async client for the rusty-brain daemon: generic over any async stream
//! (W5a.3 / HTTP PRD HTTP-3), with a Unix-domain-socket connect path as the
//! default. The framing, handshake, and every typed wrapper are shared across
//! transports so the wire contract stays single-sourced.

use crate::codec::bounded_framed;
use crate::frame::{read_frame, write_frame};
use crate::messages::{
    request_uses_as_of, request_uses_human_curation, Handshake, HandshakeAck, Request, Response,
    ScrubResult, CONTRACT_VERSION,
};
use crate::{response_error_to_error, Response as Resp};
use futures::SinkExt;
use rb_types::{
    Error, FeedbackKind, MemoryChanged, MemoryId, MemoryNote, MemoryType, MemoryUpdates, Namespace,
    ProjectContext, Result, SearchResult,
};
use std::path::Path;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio_util::codec::{Framed, LengthDelimitedCodec};

/// A connected, handshaken client. Sends one `Request`, reads one `Response`.
///
/// Generic over the transport stream `S` (W5a.3, pulled forward by the HTTP
/// PRD): `UnixStream` is the default (and the only transport with a public
/// `connect`); any other `AsyncRead + AsyncWrite` stream goes through
/// [`Client::handshake`]. All request/response methods are transport-agnostic
/// so the two paths can never drift.
#[derive(Debug)]
pub struct Client<S = UnixStream> {
    framed: Framed<S, LengthDelimitedCodec>,
    state: ConnectionState,
    /// Whether the daemon advertised [`crate::CAP_ANCHORS`] at handshake —
    /// i.e. it evaluates typed code anchors instead of silently dropping
    /// (`Remember.anchors`) or ignoring (pre-filter daemons) them.
    supports_anchors: bool,
    advertises_agent_decisions: bool,
    supports_project_readiness: bool,
    supports_fold_receipt: bool,
    /// Whether the daemon accepts durable curation intent on write requests.
    supports_human_curation: bool,
    supports_legacy_quarantine: bool,
    /// Request id for the NEXT remember only (see
    /// [`Client::set_next_request_id`]).
    next_request_id: Option<String>,
    next_choice_key: Option<String>,
    /// Whether the most recent remember was answered as a replay.
    last_remember_replayed: bool,
    /// Whether the daemon advertised [`crate::CAP_AS_OF`]: it honors
    /// `RecallFilter.as_of` instead of dropping it (Vikunja #102).
    supports_as_of: bool,
}

#[derive(Debug, Clone, Copy)]
enum ConnectionState {
    Idle,
    /// `as_of`: the pending request asked for a point-in-time list, so its
    /// `Listed` answer must carry the as-of envelope (Vikunja #102).
    AwaitingResponse {
        subscribe: bool,
        as_of: bool,
    },
    Streaming,
    Poisoned,
}

/// One item yielded by a live subscribe stream: either a change event or a
/// notice that the broadcast dropped `n` events for this slow subscriber.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubscribeItem {
    /// A committed change in the connection's namespace.
    Change(MemoryChanged),
    /// The subscriber fell behind; `n` events were dropped by the broadcast.
    Lagged(u64),
}

impl Client {
    /// Connect to the daemon socket, perform the versioned handshake, and verify
    /// the daemon speaks `CONTRACT_VERSION`. Fails closed on any version drift or
    /// a non-ok ack. Sends no identity; provenance-aware callers use
    /// [`connect_with_identity`](Self::connect_with_identity).
    pub async fn connect(socket_path: &Path, namespace: Namespace) -> Result<Client> {
        Self::connect_with_identity(socket_path, namespace, None).await
    }

    /// [`connect`](Self::connect) carrying an optional client identity on the
    /// handshake (W0.5): the daemon stamps it as provenance on every memory this
    /// connection writes. `None` matches the pre-W0.5 wire shape exactly.
    pub async fn connect_with_identity(
        socket_path: &Path,
        namespace: Namespace,
        identity: Option<crate::ClientIdentity>,
    ) -> Result<Client> {
        let stream = UnixStream::connect(socket_path)
            .await
            .map_err(|e| Error::from_io(&e))?;
        Client::handshake(stream, namespace, identity).await
    }
}

impl<S> Client<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    /// Perform the versioned handshake over an ALREADY-CONNECTED stream and
    /// verify the daemon speaks `CONTRACT_VERSION`. Fails closed on any
    /// version drift or a non-ok ack — identical semantics to the UDS
    /// [`connect`](Self::connect) path, which delegates here (W5a.3: one
    /// handshake implementation for every transport).
    pub async fn handshake(
        stream: S,
        namespace: Namespace,
        identity: Option<crate::ClientIdentity>,
    ) -> Result<Client<S>> {
        let mut framed = bounded_framed(stream);

        let handshake = Handshake {
            contract_version: CONTRACT_VERSION,
            namespace,
            identity,
        };
        write_frame(&mut framed, &handshake).await?;

        let ack: HandshakeAck = read_frame(&mut framed).await?;
        if ack.contract_version != CONTRACT_VERSION {
            return Err(Error::Storage(format!(
                "contract version mismatch: client {CONTRACT_VERSION}, daemon {}",
                ack.contract_version
            )));
        }
        if !ack.ok {
            let detail = ack
                .message
                .unwrap_or_else(|| "handshake rejected".to_string());
            return Err(Error::Storage(format!("handshake rejected: {detail}")));
        }

        let supports_anchors = ack.capabilities.iter().any(|c| c == crate::CAP_ANCHORS);
        let supports_human_curation = ack
            .capabilities
            .iter()
            .any(|c| c == crate::CAP_HUMAN_CURATION);
        Ok(Client {
            framed,
            state: ConnectionState::Idle,
            supports_anchors,
            supports_human_curation,
            advertises_agent_decisions: ack
                .capabilities
                .iter()
                .any(|c| c == crate::CAP_AGENT_DECISIONS),
            supports_fold_receipt: ack
                .capabilities
                .iter()
                .any(|c| c == crate::CAP_FOLD_RECEIPT),
            supports_project_readiness: ack
                .capabilities
                .iter()
                .any(|c| c == crate::CAP_PROJECT_READINESS),
            supports_legacy_quarantine: ack
                .capabilities
                .iter()
                .any(|c| c == crate::CAP_LEGACY_QUARANTINE),
            next_request_id: None,
            next_choice_key: None,
            last_remember_replayed: false,
            supports_as_of: ack.capabilities.iter().any(|c| c == crate::CAP_AS_OF),
        })
    }

    /// Whether the daemon advertised typed-code-anchor support
    /// ([`crate::CAP_ANCHORS`]) at handshake. Raw-`Request` callers (the MCP
    /// adapter) combine this with [`crate::request_uses_anchors`] to fail
    /// fast instead of letting an old daemon silently drop/ignore anchors.
    #[must_use]
    pub fn supports_anchors(&self) -> bool {
        self.supports_anchors
    }

    /// Raw advertised bit. Decision calls additionally require anchors.
    #[must_use]
    pub fn advertises_agent_decisions(&self) -> bool {
        self.advertises_agent_decisions
    }

    #[must_use]
    pub fn supports_project_readiness(&self) -> bool {
        self.supports_project_readiness
    }

    /// One page of the hashed file anchors of active memories in this
    /// namespace, longest-unverified first: the work list of a verification
    /// pass. The daemon may cap a page below `limit`; the list ends at the
    /// first empty page.
    pub async fn hashed_anchors(
        &mut self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<rb_types::HashedAnchor>> {
        match self
            .request(Request::HashedAnchors {
                limit,
                offset,
                memory_ids: Vec::new(),
            })
            .await?
        {
            Resp::HashedAnchors { anchors } => Ok(anchors),
            other => Err(self.unexpected(other)),
        }
    }

    /// With empty `memory_ids`, returns the first unfiltered page of hashed
    /// file anchors. Continue with [`Self::hashed_anchors`], advancing `offset`
    /// by the number actually returned each time until a page is empty.
    ///
    /// With nonempty `memory_ids`, returns all matching anchors from offset
    /// zero or `InvalidArgument` if there are more than 500 IDs, more than
    /// `min(limit, 5000)` matches, or the encoded response exceeds 1 MiB.
    pub async fn hashed_anchors_for(
        &mut self,
        limit: usize,
        memory_ids: Vec<MemoryId>,
    ) -> Result<Vec<rb_types::HashedAnchor>> {
        match self
            .request(Request::HashedAnchors {
                limit,
                offset: 0,
                memory_ids,
            })
            .await?
        {
            Resp::HashedAnchors { anchors } => Ok(anchors),
            other => Err(self.unexpected(other)),
        }
    }

    /// Report anchor observations and wait for the count of anchors updated.
    pub async fn report_anchor_observations(
        &mut self,
        observations: Vec<rb_types::AnchorObservation>,
        state: rb_types::ObservedRepoState,
    ) -> Result<u64> {
        match self
            .request(Request::ReportAnchorObservations {
                observations,
                state,
            })
            .await?
        {
            Resp::AnchorObservationsRecorded { recorded } => Ok(recorded),
            other => Err(self.unexpected(other)),
        }
    }

    /// Send anchor observations WITHOUT waiting for the reply, for callers
    /// that must not be delayed by it (the injection hooks). The connection
    /// cannot be used for another request afterwards.
    pub async fn report_anchor_observations_no_reply(
        &mut self,
        observations: Vec<rb_types::AnchorObservation>,
        state: rb_types::ObservedRepoState,
    ) -> Result<()> {
        self.send_request(&Request::ReportAnchorObservations {
            observations,
            state,
        })
        .await
    }

    /// Attach an idempotency key to the NEXT remember on this client (any of
    /// the `remember*` methods); it is consumed by that call. A malformed id
    /// is rejected here, before anything touches the wire.
    pub fn set_next_request_id(&mut self, request_id: String) -> Result<()> {
        rb_types::validate_request_id(&request_id)?;
        self.next_request_id = Some(request_id);
        Ok(())
    }

    /// Validate and normalize the choice key for the next `remember*` call only.
    pub fn set_next_choice_key(&mut self, key: String) -> Result<()> {
        self.next_choice_key = Some(rb_types::normalize_choice_key(&key)?);
        Ok(())
    }

    /// Whether the most recent remember was answered as a replay of an
    /// earlier request id (nothing was written; the id names the original).
    #[must_use]
    pub fn last_remember_replayed(&self) -> bool {
        self.last_remember_replayed
    }

    /// Whether the daemon advertised [`crate::CAP_AS_OF`] (Vikunja #102).
    #[must_use]
    pub fn supports_as_of(&self) -> bool {
        self.supports_as_of
    }

    /// Whether the daemon advertised support for persistent human curation.
    #[must_use]
    pub fn supports_human_curation(&self) -> bool {
        self.supports_human_curation
    }

    /// Send one request frame WITHOUT reading the response. Finish with
    /// [`recv_response`](Self::recv_response) before sending another request.
    /// Cancellation or transport failure makes this connection unusable: a
    /// partial send may have reached the daemon, so failure alone does not make
    /// a mutation safe to retry.
    /// Local capability/size rejection returns `InvalidArgument` before writing
    /// and leaves an idle connection healthy.
    pub async fn send_request(&mut self, req: &Request) -> Result<()> {
        if !matches!(self.state, ConnectionState::Idle) {
            return Err(Error::Io(
                "connection has an unfinished request, is streaming, or is broken".into(),
            ));
        }
        if matches!(req, Request::FoldReceipt { .. }) && !self.supports_fold_receipt {
            return Err(Error::InvalidArgument(
                "daemon does not advertise fold receipts".into(),
            ));
        }
        if matches!(req, Request::ProjectReadiness) && !self.supports_project_readiness {
            return Err(Error::InvalidArgument(
                "daemon does not advertise project readiness".into(),
            ));
        }
        if matches!(req, Request::Decision(_))
            && !(self.supports_anchors && self.advertises_agent_decisions)
        {
            return Err(Error::InvalidArgument(
                "daemon lacks agent_decisions or anchors; upgrade and restart the daemon".into(),
            ));
        }
        if matches!(
            req,
            Request::Remember {
                legacy_unknown: Some(true),
                ..
            } | Request::HasHistoricalDuplicate { .. }
        ) && !self.supports_legacy_quarantine
        {
            return Err(Error::InvalidArgument(
                "daemon does not advertise legacy quarantine support".to_string(),
            ));
        }
        if request_uses_human_curation(req) && !self.supports_human_curation {
            return Err(Error::InvalidArgument(
                "daemon does not advertise human curation support".to_string(),
            ));
        }
        let as_of = request_uses_as_of(req);
        if as_of && !self.supports_as_of {
            // Fail closed (Vikunja #102, the CAP_ANCHORS precedent): an older
            // daemon would drop `as_of` and answer an active-only list.
            return Err(Error::InvalidArgument(
                "this daemon does not support point-in-time lists (no `as_of` capability \
                 in its handshake); upgrade and restart the daemon to use --as-of"
                    .to_string(),
            ));
        }
        let bytes = serde_json::to_vec(req).map_err(|e| Error::Serialization(e.to_string()))?;
        if bytes.len() > self.framed.codec().max_frame_length() {
            return Err(Error::InvalidArgument(
                "request exceeds the maximum frame size".into(),
            ));
        }
        // Only a complete send/read can restore usability after an await.
        self.state = ConnectionState::Poisoned;
        self.framed
            .send(bytes::Bytes::from(bytes))
            .await
            .map_err(|e| Error::Io(e.to_string()))?;
        self.state = ConnectionState::AwaitingResponse {
            subscribe: matches!(req, Request::Subscribe { .. }),
            as_of,
        };
        Ok(())
    }

    /// Read one response frame for a request previously sent with
    /// [`send_request`](Self::send_request).
    /// Cancellation or a malformed/lost response permanently breaks the
    /// connection rather than letting a later request consume its response.
    pub async fn recv_response(&mut self) -> Result<Response> {
        let ConnectionState::AwaitingResponse { subscribe, as_of } = self.state else {
            return Err(Error::Io(
                "connection has no readable pending response or is broken".into(),
            ));
        };
        self.state = ConnectionState::Poisoned;
        let response = read_frame(&mut self.framed).await?;
        self.state = if subscribe {
            match &response {
                Response::SubscribeAck => ConnectionState::Streaming,
                Response::Error { .. } => ConnectionState::Idle,
                _ => ConnectionState::Poisoned,
            }
        } else {
            ConnectionState::Idle
        };
        if as_of
            && !matches!(
                response,
                Response::ListedAsOf { .. } | Response::Error { .. }
            )
        {
            // Second guard (Vikunja #102): rows without `temporal_basis` were
            // not produced by the as-of predicate, so never return them.
            return Err(Error::Storage(
                "daemon answered a point-in-time list without temporal_basis; refusing \
                 rows that may be an ordinary active-only list"
                    .to_string(),
            ));
        }
        Ok(response)
    }

    /// Send one request and read one response.
    pub async fn request(&mut self, req: Request) -> Result<Response> {
        self.send_request(&req).await?;
        self.recv_response().await
    }

    /// Open a live change-notification stream on this connection. After this
    /// returns `Ok`, the connection no longer follows request/response cadence;
    /// call [`recv_change`](Self::recv_change) in a loop to read streamed frames.
    /// The stream is scoped server-side to the handshake namespace.
    pub async fn subscribe(&mut self) -> Result<()> {
        self.subscribe_since(None).await
    }

    /// Like [`subscribe`](Self::subscribe), but resume from an oplog cursor
    /// (W2.7): every change with `seq > since` is replayed from the durable
    /// oplog before live streaming begins, so a reconnecting consumer misses
    /// nothing. Track the cursor as `max(seq)` over received changes.
    pub async fn subscribe_since(&mut self, since: Option<u64>) -> Result<()> {
        self.send_request(&Request::Subscribe { since }).await?;
        // Block until the daemon confirms the broadcast receiver is registered.
        // Returning before the ack would let the caller commit a change that
        // races ahead of an active subscription and is silently missed.
        let resp = self.recv_response().await?;
        match resp {
            Resp::SubscribeAck => Ok(()),
            Resp::Error { kind, message } => Err(response_error_to_error(&kind, &message)),
            other => Err(Error::Storage(format!(
                "unexpected frame awaiting subscribe ack: {other:?}"
            ))),
        }
    }

    /// Read the next streamed item from a subscribe stream. Blocks until the
    /// daemon emits the next `Change`/`Lagged` frame; a closed stream surfaces as
    /// `Error::Io`. Any non-streamed response is a protocol violation.
    /// Cancelling a stream read is safe to resume; requests remain forbidden.
    pub async fn recv_change(&mut self) -> Result<SubscribeItem> {
        if !matches!(self.state, ConnectionState::Streaming) {
            return Err(Error::Io(
                "connection is not a readable subscribe stream".into(),
            ));
        }
        let resp: Response = match read_frame(&mut self.framed).await {
            Ok(response) => response,
            Err(error) => {
                self.state = ConnectionState::Poisoned;
                return Err(error);
            }
        };
        match resp {
            Response::Change(evt) => Ok(SubscribeItem::Change(evt)),
            Response::Lagged { dropped } => Ok(SubscribeItem::Lagged(dropped)),
            Resp::Error { kind, message } => Err(response_error_to_error(&kind, &message)),
            other => {
                self.state = ConnectionState::Poisoned;
                Err(Error::Storage(format!(
                    "unexpected frame on subscribe stream: {other:?}"
                )))
            }
        }
    }
}

impl<S> Client<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    /// Helper: turn an unexpected response (including a wire `Error`) into an
    /// `Err`. The daemon's `Response::Error` is mapped back to a domain error;
    /// any other unexpected variant is a protocol violation -> `Error::Storage`.
    fn unexpected(&mut self, resp: Resp) -> Error {
        match resp {
            Resp::Error { kind, message } => response_error_to_error(&kind, &message),
            other => {
                self.state = ConnectionState::Poisoned;
                Error::Storage(format!("unexpected response: {other:?}"))
            }
        }
    }

    /// Store a new memory; returns its id. `confidence` is the EXPLICIT trust
    /// prior in `0.0..=1.0`, or `None` to express no prior (the daemon applies
    /// the full-trust 1.0 baseline and lets an enricher fill it). Hook captures
    /// pass `Some(0.7)`. An explicit out-of-range value is rejected client-side
    /// with [`Error::InvalidArgument`] before anything touches the wire.
    ///
    /// To store a replacement that supersedes an existing memory, use
    /// [`Client::remember_superseding`].
    #[allow(clippy::too_many_arguments)]
    pub async fn remember(
        &mut self,
        content: String,
        context: Option<String>,
        memory_type: MemoryType,
        importance: u8,
        keywords: Vec<String>,
        tags: Vec<String>,
        related_files: Vec<String>,
        confidence: Option<f32>,
    ) -> Result<MemoryId> {
        self.remember_anchored_with_intent(
            content,
            context,
            memory_type,
            importance,
            keywords,
            tags,
            related_files,
            confidence,
            Vec::new(),
            None,
            None,
            false,
            false,
            false,
        )
        .await
    }

    /// [`Client::remember`] carrying typed code anchors (PRD 2026-07-02) and
    /// an optional atomic supersede. Fails fast with
    /// [`Error::InvalidArgument`] when `anchors` is non-empty but the daemon
    /// did NOT advertise anchor support at handshake — a pre-anchor daemon
    /// would silently DROP the additive `anchors` field, storing an
    /// un-anchored memory the caller believes is anchored.
    #[allow(clippy::too_many_arguments)]
    pub async fn remember_anchored(
        &mut self,
        content: String,
        context: Option<String>,
        memory_type: MemoryType,
        importance: u8,
        keywords: Vec<String>,
        tags: Vec<String>,
        related_files: Vec<String>,
        confidence: Option<f32>,
        anchors: Vec<rb_types::MemoryAnchor>,
        supersedes: Option<MemoryId>,
        evidence: Option<rb_types::CaptureEvidence>,
    ) -> Result<MemoryId> {
        self.remember_anchored_with_intent(
            content,
            context,
            memory_type,
            importance,
            keywords,
            tags,
            related_files,
            confidence,
            anchors,
            supersedes,
            evidence,
            false,
            false,
            false,
        )
        .await
    }

    /// Store a new memory that ATOMICALLY supersedes `supersedes` daemon-side
    /// (W3.1 update-as-supersede): the replacement is written, then the prior
    /// memory is archived and stamped `superseded_by` through the existing
    /// atomic supersede. Returns the NEW memory's id. Same `confidence`
    /// semantics as [`Client::remember`]. See [`Request::Remember::supersedes`].
    #[allow(clippy::too_many_arguments)]
    pub async fn remember_superseding(
        &mut self,
        content: String,
        context: Option<String>,
        memory_type: MemoryType,
        importance: u8,
        keywords: Vec<String>,
        tags: Vec<String>,
        related_files: Vec<String>,
        confidence: Option<f32>,
        supersedes: MemoryId,
    ) -> Result<MemoryId> {
        self.remember_anchored_with_intent(
            content,
            context,
            memory_type,
            importance,
            keywords,
            tags,
            related_files,
            confidence,
            Vec::new(),
            Some(supersedes),
            None,
            false,
            false,
            false,
        )
        .await
    }

    /// Remember with deliberate curation and supersede intent. The daemon
    /// capability is checked before either intent is sent.
    #[allow(clippy::too_many_arguments)]
    pub async fn remember_anchored_with_intent(
        &mut self,
        content: String,
        context: Option<String>,
        memory_type: MemoryType,
        importance: u8,
        keywords: Vec<String>,
        tags: Vec<String>,
        related_files: Vec<String>,
        confidence: Option<f32>,
        anchors: Vec<rb_types::MemoryAnchor>,
        supersedes: Option<MemoryId>,
        evidence: Option<rb_types::CaptureEvidence>,
        human_curated: bool,
        allow_curated_supersede: bool,
        legacy_unknown: bool,
    ) -> Result<MemoryId> {
        // Consume both before validation so neither leaks onto a later write.
        let request_id = self.next_request_id.take();
        let choice_key = self.next_choice_key.take();
        self.last_remember_replayed = false;
        if allow_curated_supersede && supersedes.is_none() {
            return Err(Error::InvalidArgument(
                "curated supersede intent requires a superseded memory id".to_string(),
            ));
        }
        self.ensure_anchor_capable(!anchors.is_empty())?;
        for anchor in &anchors {
            anchor.validate()?;
        }
        // Mirrors the engine-side check so a bad EXPLICIT value fails fast and
        // with the same error class the daemon would round-trip back. None
        // carries no prior and is always valid.
        if let Some(c) = confidence {
            if !c.is_finite() || !(0.0..=1.0).contains(&c) {
                return Err(Error::InvalidArgument(format!(
                    "confidence {c} out of range 0.0..=1.0"
                )));
            }
        }
        let resp = self
            .request(Request::Remember {
                legacy_unknown: legacy_unknown.then_some(true),
                content,
                context,
                memory_type,
                importance,
                keywords,
                tags,
                related_files,
                confidence,
                supersedes,
                anchors,
                evidence,
                human_curated: human_curated.then_some(true),
                allow_curated_supersede: allow_curated_supersede.then_some(true),
                request_id,
                choice_key,
            })
            .await?;
        match resp {
            Resp::Remembered { id, replay } => {
                self.last_remember_replayed = replay;
                Ok(id)
            }
            other => Err(self.unexpected(other)),
        }
    }

    /// Hybrid recall; returns ranked results. Callers that surface the W1.6d
    /// degraded flag should use [`Client::recall_with_status`] (the
    /// `ping`/`ping_stats` pattern); this convenience wrapper drops it.
    pub async fn recall(
        &mut self,
        query: String,
        memory_type: Option<MemoryType>,
        tags: Vec<String>,
        limit: usize,
    ) -> Result<Vec<SearchResult>> {
        Ok(self
            .recall_with_status(query, memory_type, tags, limit)
            .await?
            .0)
    }

    /// Hybrid recall; returns ranked results plus the W1.6d `degraded` flag —
    /// `true` when recall fell back to keyword+graph because the embedding
    /// provider errored, so the caller can warn that results are vector-blind
    /// (rb-mcp consumes the raw `Response` frame for the same purpose).
    pub async fn recall_with_status(
        &mut self,
        query: String,
        memory_type: Option<MemoryType>,
        tags: Vec<String>,
        limit: usize,
    ) -> Result<(Vec<SearchResult>, bool)> {
        let filter = rb_types::RecallFilter::default().fold_recall_legacy(memory_type, tags);
        let (results, degraded, _abstained, _snapshot) = self
            .recall_filtered_with_status(query, filter, limit)
            .await?;
        Ok((results, degraded))
    }

    /// Fail-fast anchor-capability gate: anchor payloads may only ride the
    /// wire when the daemon advertised [`crate::CAP_ANCHORS`] at handshake.
    /// A PRE-ANCHOR contract-v2 daemon either silently IGNORES the additive
    /// `filter` field (pre-parity daemons — anchor-filtered recall would come
    /// back unfiltered) or rejects it server-side; a pre-anchor daemon
    /// silently DROPS `Remember.anchors`. Rejecting locally keeps the
    /// fail-fast guarantee independent of the daemon version.
    fn ensure_anchor_capable(&self, uses_anchors: bool) -> Result<()> {
        if uses_anchors && !self.supports_anchors {
            return Err(Error::InvalidArgument(
                "this daemon does not support typed code anchors (no `anchors` capability \
                 in its handshake); upgrade and restart the daemon to use anchor \
                 filters/anchored memories"
                    .to_string(),
            ));
        }
        Ok(())
    }

    /// Fail-fast gate shared by the filtered wrappers: non-empty anchor
    /// filters require the daemon's advertised anchor capability (see
    /// [`Client::ensure_anchor_capable`]).
    fn ensure_filter_sendable(&self, filter: &rb_types::RecallFilter) -> Result<()> {
        self.ensure_anchor_capable(!filter.anchors.is_empty())
    }

    /// [`Client::recall_with_status`] over the unified [`rb_types::RecallFilter`]
    /// (PRD 2026-07-02 search-filter parity). Wire strategy: the dimensions a
    /// pre-filter frame can express (a single type + tags) are SPLIT into the
    /// legacy request slots so an old daemon still honors them; only the new
    /// dimensions ride the additive `filter` field (which an old daemon
    /// ignores — graceful degradation to the legacy subset). Non-empty anchor
    /// filters are rejected BEFORE sending unless the daemon advertised
    /// anchor support (see `ensure_filter_sendable`).
    pub async fn recall_filtered_with_status(
        &mut self,
        query: String,
        filter: rb_types::RecallFilter,
        limit: usize,
    ) -> Result<(
        Vec<SearchResult>,
        bool,
        Option<rb_types::AbstainReason>,
        Option<rb_types::CorpusSnapshot>,
    )> {
        self.ensure_filter_sendable(&filter)?;
        let (memory_type, tags, filter) = filter.split_recall_legacy();
        let resp = self
            .request(Request::Recall {
                query,
                memory_type,
                tags,
                limit,
                filter,
            })
            .await?;
        match resp {
            Resp::Recalled {
                results,
                degraded,
                abstained,
                snapshot,
            } => Ok((results, degraded, abstained, snapshot)),
            other => Err(self.unexpected(other)),
        }
    }

    /// Read-only exact-content restore probe, independent of recall/list limits.
    pub async fn has_historical_duplicate(&mut self, content: String) -> Result<bool> {
        let response = self
            .request(Request::HasHistoricalDuplicate { content })
            .await?;
        match response {
            Resp::HistoricalDuplicate { found } => Ok(found),
            other => Err(self.unexpected(other)),
        }
    }

    /// Fetch a single memory by id.
    pub async fn get(&mut self, id: MemoryId) -> Result<Option<MemoryNote>> {
        let resp = self.request(Request::Get { id }).await?;
        match resp {
            Resp::Got { memory } => Ok(memory),
            other => Err(self.unexpected(other)),
        }
    }

    /// List memories in scope.
    pub async fn list(
        &mut self,
        min_importance: Option<u8>,
        limit: usize,
    ) -> Result<Vec<MemoryNote>> {
        let filter = rb_types::RecallFilter::default().fold_list_legacy(min_importance);
        self.list_filtered(filter, limit).await
    }

    /// [`Client::list`] over the unified [`rb_types::RecallFilter`] — the same
    /// legacy-slot split as [`Client::recall_filtered_with_status`]:
    /// `min_importance` rides the pre-filter wire slot (old daemons honor it),
    /// the new dimensions ride the additive `filter` field. Non-empty anchor
    /// filters are rejected BEFORE sending unless the daemon advertised
    /// anchor support (see `ensure_filter_sendable`).
    pub async fn list_filtered(
        &mut self,
        filter: rb_types::RecallFilter,
        limit: usize,
    ) -> Result<Vec<MemoryNote>> {
        if filter.as_of.is_some() || filter.as_of_after.is_some() {
            // Dropping the envelope would hide `truncated` from the caller.
            return Err(Error::InvalidArgument(
                "an as_of filter goes through Client::list_as_of, which returns its \
                 truncation envelope"
                    .to_string(),
            ));
        }
        self.ensure_filter_sendable(&filter)?;
        let (min_importance, filter) = filter.split_list_legacy();
        let resp = self
            .request(Request::List {
                min_importance,
                limit,
                filter,
            })
            .await?;
        match resp {
            Resp::Listed { memories } => Ok(memories),
            other => Err(self.unexpected(other)),
        }
    }

    /// One page of a recording-time point-in-time list (Vikunja #102):
    /// `filter.as_of` must be set (and `filter.as_of_after` to continue from
    /// a previous page's `next_after`). Fails before sending unless the
    /// daemon advertised [`crate::CAP_AS_OF`], and fails if the answer lacks
    /// the as-of envelope (`temporal_basis`) — never an active-only result.
    pub async fn list_as_of(
        &mut self,
        filter: rb_types::RecallFilter,
        limit: usize,
    ) -> Result<(Vec<MemoryNote>, rb_types::AsOfPage)> {
        if filter.as_of.is_none() {
            return Err(Error::InvalidArgument(
                "list_as_of requires filter.as_of".to_string(),
            ));
        }
        filter.validate()?;
        self.ensure_filter_sendable(&filter)?;
        // Every dimension rides the filter (no legacy split): a daemon that
        // reaches this point advertised as_of, so it reads the whole filter.
        let resp = self
            .request(Request::List {
                min_importance: None,
                limit,
                filter,
            })
            .await?;
        match resp {
            Resp::ListedAsOf {
                memories,
                as_of: page,
            } => Ok((memories, page)),
            other => Err(self.unexpected(other)),
        }
    }

    /// Walk the link graph from a memory.
    pub async fn graph(&mut self, id: MemoryId, depth: u8) -> Result<Vec<MemoryNote>> {
        let resp = self.request(Request::Graph { id, depth }).await?;
        match resp {
            Resp::GraphResult { memories } => Ok(memories),
            other => Err(self.unexpected(other)),
        }
    }

    /// Apply a partial update to a memory.
    pub async fn update(&mut self, id: MemoryId, updates: MemoryUpdates) -> Result<()> {
        let resp = self.request(Request::Update { id, updates }).await?;
        match resp {
            Resp::Updated => Ok(()),
            other => Err(self.unexpected(other)),
        }
    }

    /// Create an explicit link between two memories (W2.2). `reason` defaults
    /// daemon-side to "user-asserted" when `None`.
    pub async fn link(
        &mut self,
        from: MemoryId,
        to: MemoryId,
        link_type: rb_types::LinkType,
        reason: Option<String>,
    ) -> Result<()> {
        // Fast-fail the one link type the engine rejects outright (supersede is
        // its own atomic op), so the caller gets the same InvalidArgument
        // without a guaranteed-failing round-trip.
        if link_type == rb_types::LinkType::Supersedes {
            return Err(Error::InvalidArgument(
                "supersedes links are created by storing a replacement memory, \
                 not by linking"
                    .to_string(),
            ));
        }
        let resp = self
            .request(Request::Link {
                from,
                to,
                link_type,
                reason,
            })
            .await?;
        match resp {
            Resp::Linked => Ok(()),
            other => Err(self.unexpected(other)),
        }
    }

    /// Record a usefulness signal about a recalled memory (W3.7). Returns the
    /// memory's `confidence` after the bounded nudge.
    pub async fn feedback(&mut self, id: MemoryId, kind: FeedbackKind) -> Result<f32> {
        let resp = self.request(Request::Feedback { id, kind }).await?;
        match resp {
            Resp::FeedbackRecorded { confidence } => Ok(confidence),
            other => Err(self.unexpected(other)),
        }
    }

    /// Soft-archive a memory.
    pub async fn delete(&mut self, id: MemoryId) -> Result<()> {
        let resp = self.request(Request::Delete { id }).await?;
        match resp {
            Resp::Deleted => Ok(()),
            other => Err(self.unexpected(other)),
        }
    }

    /// Fetch eligible stable project navigation and its snapshot.
    pub async fn context(&mut self) -> Result<ProjectContext> {
        let resp = self.request(Request::Context).await?;
        match resp {
            Resp::ContextResult { context } => Ok(context),
            other => Err(self.unexpected(other)),
        }
    }

    /// Round-trip ping; returns the daemon's contract version.
    pub async fn ping(&mut self) -> Result<u32> {
        Ok(self.ping_stats().await?.0)
    }

    /// Round-trip ping; returns the daemon's contract version plus the
    /// aggregate per-channel recall hit counters (W1.0). `None` from a daemon
    /// predating the counters.
    pub async fn ping_stats(
        &mut self,
    ) -> Result<(u32, Option<crate::messages::RecallChannelTotals>)> {
        let resp = self.request(Request::Ping).await?;
        match resp {
            Resp::Pong {
                contract_version,
                recall_channels,
            } => Ok((contract_version, recall_channels)),
            other => Err(self.unexpected(other)),
        }
    }

    /// Trigger one bounded evolution-job pass on the daemon; returns the summary
    /// `(scanned, changed, skipped)`. The daemon performs all mutations through
    /// its single writer; this is just the wire trigger.
    pub async fn run_job(&mut self, job: rb_types::JobKind) -> Result<(u64, u64, u64)> {
        let resp = self.request(Request::RunJob { job }).await?;
        match resp {
            Resp::JobRan {
                scanned,
                changed,
                skipped,
            } => Ok((scanned, changed, skipped)),
            other => Err(self.unexpected(other)),
        }
    }

    /// Trigger one bounded, idempotent re-embed pass on the daemon (P5 Feature
    /// A): up to `limit` active memories with a stale embedding stamp are
    /// re-embedded through the single writer. `None` uses the daemon default.
    /// Returns `(scanned, changed, skipped)`.
    pub async fn reembed(&mut self, limit: Option<usize>) -> Result<(u64, u64, u64)> {
        let resp = self.request(Request::Reembed { limit }).await?;
        match resp {
            Resp::JobRan {
                scanned,
                changed,
                skipped,
            } => Ok((scanned, changed, skipped)),
            other => Err(self.unexpected(other)),
        }
    }

    /// Retroactively redact secrets from every stored memory (W2.4). Returns
    /// `(scanned, redacted, reembed_pending)`; run `reembed` until `scanned=0`
    /// afterward (skips remain pending). Admin op: a
    /// non-admin peer is rejected with `Error::PermissionDenied`.
    pub async fn scrub(&mut self) -> Result<(u64, u64, u64)> {
        let result = self.scrub_with_checkpoint().await?;
        Ok((result.scanned, result.redacted, result.reembed_pending))
    }

    /// Retroactively redact secrets and return the post-scrub WAL checkpoint
    /// status. Prefer this over [`Self::scrub`] when reporting at-rest safety.
    pub async fn scrub_with_checkpoint(&mut self) -> Result<ScrubResult> {
        let resp = self.request(Request::Scrub).await?;
        match resp {
            Resp::Scrubbed {
                scanned,
                redacted,
                reembed_pending,
                wal_checkpoint,
                wal_checkpoint_error,
            } => Ok(ScrubResult {
                scanned,
                redacted,
                reembed_pending,
                wal_checkpoint,
                wal_checkpoint_error,
            }),
            other => Err(self.unexpected(other)),
        }
    }

    /// Read only from a previously verified local peer. The caller still
    /// needs to compare namespace, admission and site before attribution.
    pub async fn project_readiness(&mut self) -> Result<rb_types::ProjectReadiness> {
        match self.request(Request::ProjectReadiness).await? {
            Resp::ProjectReadiness { readiness } => {
                if readiness.dimension == 0
                    || readiness.db_dimension == Some(0)
                    || readiness.model.trim().is_empty()
                    || readiness.input_version.trim().is_empty()
                    || readiness
                        .db_model
                        .as_ref()
                        .is_some_and(|m| m.trim().is_empty())
                    || readiness.coverage.is_some_and(|c| !c.is_consistent())
                {
                    return Err(Error::Storage("invalid project readiness evidence".into()));
                }
                Ok(readiness)
            }
            Resp::Error { kind, message } => Err(response_error_to_error(&kind, &message)),
            _ => Err(Error::Storage("unexpected project readiness reply".into())),
        }
    }

    /// Namespace-scoped observability aggregate (doctor/stats PRD). Returns
    /// `(stats, provider_model, writer_alive)`: the read-pool aggregate for
    /// this connection's namespace, the daemon's running embedding-model
    /// identity, and writer-thread liveness. `window_days` bounds the windowed
    /// fields (`None` = daemon default). Read-only server-side: the stats path
    /// issues zero writer ops (W1.8).
    pub async fn stats(
        &mut self,
        window_days: Option<u32>,
    ) -> Result<(rb_types::MemoryStats, String, bool)> {
        let resp = self.request(Request::Stats { window_days }).await?;
        match resp {
            Resp::Stats {
                stats,
                provider_model,
                writer_alive,
            } => Ok((stats, provider_model, writer_alive)),
            other => Err(self.unexpected(other)),
        }
    }

    /// Dry-run forget (retention PRD RET-2): the exact candidate set one
    /// sweep pass under `policy` in `mode` would touch, computed server-side
    /// by the same query the sweep executes. Read-only; allowed for a
    /// disabled policy.
    pub async fn forget_plan(
        &mut self,
        policy: rb_types::RetentionPolicy,
        mode: rb_types::ForgetMode,
    ) -> Result<rb_types::ForgetPlan> {
        let resp = self
            .request(Request::Forget {
                policy,
                mode,
                dry_run: true,
            })
            .await?;
        match resp {
            Resp::ForgetPlanned { plan } => Ok(plan),
            other => Err(self.unexpected(other)),
        }
    }

    /// Ask once for a database-wide checkpoint, with no destructive fallback.
    pub async fn retry_cleanup(
        &mut self,
    ) -> Result<(Option<rb_types::WalCheckpointOutcome>, Option<String>)> {
        match self.request(Request::RetryCleanup).await? {
            Resp::CleanupRetried {
                wal_checkpoint,
                wal_checkpoint_error,
            } => Ok((wal_checkpoint, wal_checkpoint_error)),
            other => Err(self.unexpected(other)),
        }
    }

    /// Execute one bounded forget pass (retention PRD RET-2): archive (apply)
    /// or purge (hard) the current candidate set, bounded by the policy's
    /// `batch_limit`. Requires `policy.enabled`; hard mode is an admin op
    /// like `scrub` (a non-admin peer gets `Error::PermissionDenied`).
    pub async fn forget_execute(
        &mut self,
        policy: rb_types::RetentionPolicy,
        mode: rb_types::ForgetMode,
    ) -> Result<rb_types::ForgetOutcome> {
        let resp = self
            .request(Request::Forget {
                policy,
                mode,
                dry_run: false,
            })
            .await?;
        match resp {
            Resp::ForgetDone { mut outcome } => {
                // Older daemons omit status. The request, not a defaulted mode
                // in the reply, determines whether cleanup was required.
                if mode == rb_types::ForgetMode::Hard {
                    outcome.mode = mode;
                    if outcome.failure.is_none()
                        && (outcome.wal_checkpoint_error.is_some()
                            || outcome
                                .wal_checkpoint
                                .is_none_or(|row| !row.complete(false)))
                    {
                        outcome.failure = Some("WAL cleanup unverified".into());
                    }
                }
                Ok(outcome)
            }
            other => Err(self.unexpected(other)),
        }
    }

    /// Decision-history timeline for one memory (PRD 2026-07-02): the
    /// supersede chain in both directions plus active
    /// contradicts/extends/references edges, scoped to this connection's
    /// namespace. `depth` bounds the chain walk per direction (`None` =
    /// daemon safety cap). Read-only server-side: the history path issues
    /// zero writer ops (W1.8). A missing (or foreign-namespace) id is
    /// `Error::NotFound`.
    pub async fn history(
        &mut self,
        id: rb_types::MemoryId,
        depth: Option<u32>,
    ) -> Result<rb_types::MemoryHistory> {
        let resp = self.request(Request::History { id, depth }).await?;
        match resp {
            Resp::History { history } => Ok(history),
            other => Err(self.unexpected(other)),
        }
    }

    /// Dry-run review (PRD 2026-07-02 contradiction/dedup review): the
    /// priority-ordered queue for this connection's namespace plus, when
    /// `policy` is named, the per-item plan one apply pass would execute.
    /// Read-only server-side: the queue path issues zero writer ops (W1.8).
    pub async fn review_plan(
        &mut self,
        policy: Option<rb_types::ReviewPolicy>,
        since: Option<u64>,
        limit: Option<u32>,
        threshold: Option<f32>,
    ) -> Result<rb_types::ReviewPlan> {
        let resp = self
            .request(Request::Review {
                policy,
                dry_run: true,
                since,
                limit,
                threshold,
            })
            .await?;
        match resp {
            Resp::ReviewPlanned { plan } => Ok(plan),
            other => Err(self.unexpected(other)),
        }
    }

    /// Execute one bounded review apply pass under `policy` (REV-3): the
    /// daemon recomputes the queue, derives the SAME plan a dry-run shows
    /// (`ReviewPolicy::plan_action` is the single mapping), and applies it
    /// through the existing atomic primitives. Partial failures ride
    /// `ReviewOutcome::failure`; completed items stay committed.
    pub async fn review_apply(
        &mut self,
        policy: rb_types::ReviewPolicy,
        since: Option<u64>,
        limit: Option<u32>,
        threshold: Option<f32>,
    ) -> Result<rb_types::ReviewOutcome> {
        let resp = self
            .request(Request::Review {
                policy: Some(policy),
                dry_run: false,
                since,
                limit,
                threshold,
            })
            .await?;
        match resp {
            Resp::ReviewDone { outcome } => Ok(outcome),
            other => Err(self.unexpected(other)),
        }
    }

    /// Apply one per-item review resolution (REV-2 interactive mode). The
    /// item is identified by `reason` + member `ids`; the daemon recomputes
    /// the canonical key, validates the action fail-closed, and applies it
    /// atomically through the existing primitives.
    ///
    /// This sends no evidence position, so the daemon refuses a keep or
    /// demote of a `dependency_changed` item through it. Resolve those with
    /// [`Self::resolve_listed_item`], from the item as it was listed.
    pub async fn resolve_review_item(
        &mut self,
        reason: rb_types::ReviewReason,
        ids: Vec<MemoryId>,
        action: rb_types::ReviewAction,
        threshold: Option<f32>,
    ) -> Result<rb_types::ReviewResolution> {
        let resp = self
            .request(Request::Resolve {
                reason,
                ids,
                action,
                threshold,
                reviewed_seq: None,
            })
            .await?;
        match resp {
            Resp::Resolved { resolution } => Ok(resolution),
            other => Err(self.unexpected(other)),
        }
    }

    /// Resolve `item` as it was listed: its reason and members, and its
    /// evidence only as far as the listing showed it. An event that reached
    /// the item after it was listed is not acknowledged; the item comes back
    /// with it.
    pub async fn resolve_listed_item(
        &mut self,
        item: &rb_types::ReviewItem,
        action: rb_types::ReviewAction,
        threshold: Option<f32>,
    ) -> Result<rb_types::ReviewResolution> {
        let resp = self
            .request(Request::Resolve {
                reason: item.reason,
                ids: item.members.iter().map(|m| m.id.clone()).collect(),
                action,
                threshold,
                reviewed_seq: item.reviewed_seq(),
            })
            .await?;
        match resp {
            Resp::Resolved { resolution } => Ok(resolution),
            other => Err(self.unexpected(other)),
        }
    }

    /// One-time namespace rename (W0.3 carryover): re-scope every memory from
    /// `old` to `new` in one daemon writer transaction. Refused with
    /// `Error::InvalidArgument` when `new` already has rows unless `merge` is
    /// set. Returns `(moved_memories, moved_vectors)`.
    pub async fn rename_namespace(
        &mut self,
        old: Namespace,
        new: Namespace,
        merge: bool,
    ) -> Result<(u64, u64)> {
        let resp = self
            .request(Request::NamespaceRename { old, new, merge })
            .await?;
        match resp {
            Resp::NamespaceRenamed { moved, vectors } => Ok((moved, vectors)),
            other => Err(self.unexpected(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use crate::{
        read_frame, write_frame, Handshake, HandshakeAck, Request, Response, CONTRACT_VERSION,
    };
    use rb_types::Namespace;
    use std::path::PathBuf;
    use tokio::net::{UnixListener, UnixStream};
    use tokio_util::codec::{Framed, LengthDelimitedCodec};

    fn socket_path() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sock");
        (dir, path)
    }

    // Accept ONE connection, read the handshake, ack it (optionally with a
    // forced ack contract version to simulate drift), then echo one request as
    // a canned Pong response. Returns after serving a single connection.
    async fn run_responder(listener: UnixListener, ack_version: u32, ok: bool) {
        let (stream, _addr) = listener.accept().await.unwrap();
        let mut framed: Framed<UnixStream, LengthDelimitedCodec> =
            Framed::new(stream, LengthDelimitedCodec::new());

        let _hs: Handshake = read_frame(&mut framed).await.unwrap();
        let ack = HandshakeAck {
            contract_version: ack_version,
            ok,
            message: if ok {
                None
            } else {
                Some("version mismatch".into())
            },
            capabilities: vec![],
        };
        write_frame(&mut framed, &ack).await.unwrap();
        if !ok {
            return;
        }

        // Serve exactly one request: reply Pong regardless of the request.
        let _req: Request = read_frame(&mut framed).await.unwrap();
        let resp = Response::Pong {
            contract_version: CONTRACT_VERSION,
            recall_channels: None,
        };
        write_frame(&mut framed, &resp).await.unwrap();
    }

    #[tokio::test]
    async fn connect_handshake_and_request_round_trip() {
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(run_responder(listener, CONTRACT_VERSION, true));

        let mut client = Client::connect(&path, Namespace::Project("rusty-brain".into()))
            .await
            .unwrap();
        let resp = client.request(Request::Ping).await.unwrap();
        match resp {
            Response::Pong {
                contract_version, ..
            } => {
                assert_eq!(contract_version, CONTRACT_VERSION);
            }
            other => panic!("expected Pong, got {other:?}"),
        }
        server.await.unwrap();
    }

    // The split send/recv phases must compose to the same round trip as
    // `request` — they exist so retrying callers can tell a dead-on-send
    // connection from a lost response.
    #[tokio::test]
    async fn send_request_then_recv_response_round_trips() {
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(run_responder(listener, CONTRACT_VERSION, true));

        let mut client = Client::connect(&path, Namespace::Global).await.unwrap();
        client.send_request(&Request::Ping).await.unwrap();
        match client.recv_response().await.unwrap() {
            Response::Pong {
                contract_version, ..
            } => {
                assert_eq!(contract_version, CONTRACT_VERSION);
            }
            other => panic!("expected Pong, got {other:?}"),
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn connect_with_identity_carries_identity_on_the_handshake() {
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        // Inline responder that captures the handshake identity for assertion.
        let server = tokio::spawn(async move {
            let (stream, _addr) = listener.accept().await.unwrap();
            let mut framed: Framed<UnixStream, LengthDelimitedCodec> =
                Framed::new(stream, LengthDelimitedCodec::new());
            let hs: Handshake = read_frame(&mut framed).await.unwrap();
            write_frame(
                &mut framed,
                &HandshakeAck {
                    contract_version: CONTRACT_VERSION,
                    ok: true,
                    message: None,
                    capabilities: vec![],
                },
            )
            .await
            .unwrap();
            hs.identity
        });

        let identity = crate::ClientIdentity {
            agent: Some("claude-code".into()),
            session_id: Some("s-7".into()),
            source: Some("hook".into()),
            ..Default::default()
        };
        let _client =
            Client::connect_with_identity(&path, Namespace::Global, Some(identity.clone()))
                .await
                .unwrap();
        let got = server.await.unwrap();
        assert_eq!(got, Some(identity), "identity must reach the daemon");
    }

    #[tokio::test]
    async fn connect_rejects_contract_version_mismatch() {
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        // Responder acks with a different contract version and ok=false.
        let server = tokio::spawn(run_responder(listener, CONTRACT_VERSION + 1, false));

        let err = Client::connect(&path, Namespace::Global).await.unwrap_err();
        assert!(
            matches!(err, rb_types::Error::Storage(_)),
            "version mismatch must fail connect, got {err:?}"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn connect_to_missing_socket_is_io_error() {
        let (_dir, path) = socket_path();
        // Never bind a listener -> connect must fail with an IO error.
        let err = Client::connect(&path, Namespace::Global).await.unwrap_err();
        // Connect failure now carries the io::ErrorKind via Error::IoKind so the
        // client can classify auto-start policy without string matching.
        assert!(
            err.io_kind().is_some(),
            "missing socket should carry an io::ErrorKind, got {err:?}"
        );
    }
}

#[cfg(test)]
mod wrapper_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use crate::{
        error_to_response, read_frame, write_frame, Handshake, HandshakeAck, Request, Response,
        CONTRACT_VERSION,
    };
    use rb_types::{Error, MemoryId, MemoryNote, MemoryType, Namespace, SearchResult};
    use std::path::PathBuf;
    use tokio::net::{UnixListener, UnixStream};
    use tokio_util::codec::{Framed, LengthDelimitedCodec};

    fn socket_path() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wrap.sock");
        (dir, path)
    }

    fn note() -> MemoryNote {
        MemoryNote::new(
            Namespace::Global,
            "remembered body".into(),
            MemoryType::Insight,
            6,
        )
    }

    // Accept one connection, handshake (advertising NO capabilities — the
    // pre-anchor daemon shape), then answer each incoming Request with a
    // matching canned Response until the client disconnects.
    async fn serve(listener: UnixListener, fixed_id: MemoryId) {
        serve_with_capabilities(listener, fixed_id, vec![]).await;
    }

    // `serve` with an explicit advertised-capability list, so tests cover both
    // the old-daemon (empty) and anchor-capable daemon shapes.
    async fn serve_with_capabilities(
        listener: UnixListener,
        fixed_id: MemoryId,
        capabilities: Vec<String>,
    ) {
        let (stream, _addr) = listener.accept().await.unwrap();
        let mut framed: Framed<UnixStream, LengthDelimitedCodec> =
            Framed::new(stream, LengthDelimitedCodec::new());

        let _hs: Handshake = read_frame(&mut framed).await.unwrap();
        write_frame(
            &mut framed,
            &HandshakeAck {
                contract_version: CONTRACT_VERSION,
                ok: true,
                message: None,
                capabilities,
            },
        )
        .await
        .unwrap();

        let mut scrub_requests = 0u8;
        loop {
            let req: Request = match read_frame(&mut framed).await {
                Ok(r) => r,
                Err(_) => break, // client closed
            };
            let resp = match req {
                Request::Decision(_) => panic!("decision sent to incompatible peer"),
                Request::FoldReceipt { .. } => panic!("receipt lookup sent to incompatible peer"),
                Request::ProjectReadiness => panic!("probe sent to incompatible peer"),
                Request::HashedAnchors { .. } => Response::HashedAnchors { anchors: vec![] },
                Request::ReportAnchorObservations { observations, .. } => {
                    Response::AnchorObservationsRecorded {
                        recorded: observations.len() as u64,
                    }
                }
                Request::HasHistoricalDuplicate { content } => Response::HistoricalDuplicate {
                    found: content == "old unknown row",
                },
                Request::Remember {
                    content,
                    anchors,
                    choice_key,
                    ..
                } => {
                    match content.as_str() {
                        "choice-probe" => assert_eq!(choice_key.as_deref(), Some("http-client")),
                        "unkeyed" | "plain body" => assert!(choice_key.is_none()),
                        _ => {}
                    }
                    if content == "anchored-probe" {
                        // The anchored-remember test: prove the anchors rode
                        // the frame (a panic here fails the joined task).
                        assert_eq!(anchors.len(), 2, "anchors must ride the wire");
                        assert_eq!(anchors[0].value, "src/a.rs");
                        assert_eq!(anchors[0].start_line, Some(3));
                    }
                    Response::Remembered {
                        replay: false,
                        id: fixed_id.clone(),
                    }
                }
                Request::Recall {
                    query,
                    memory_type,
                    tags,
                    filter,
                    ..
                } => {
                    let hit = || {
                        vec![SearchResult {
                            memory: note(),
                            score: 0.5,
                            channels: rb_types::ChannelHits::default(),
                            channel_scores: None,
                            stale: false,
                            stale_reason: None,
                            dependency_review: false,
                        }]
                    };
                    // Filter-parity probes: a hit comes back ONLY when the
                    // dimensions rode the wire in the expected slot, proving
                    // `recall_filtered_with_status` splits legacy vs additive.
                    let results = match query.as_str() {
                        "probe-legacy" => {
                            if memory_type == Some(MemoryType::BugFix)
                                && tags == vec!["t".to_string()]
                                && filter.is_empty()
                            {
                                hit()
                            } else {
                                Vec::new()
                            }
                        }
                        "probe-filter" => {
                            if memory_type.is_none()
                                && filter.min_confidence == Some(0.9)
                                && filter.sources == vec!["hook".to_string()]
                            {
                                hit()
                            } else {
                                Vec::new()
                            }
                        }
                        "probe-anchors" => {
                            // Anchor filters ride the ADDITIVE filter field.
                            if filter.anchors.len() == 1
                                && filter.anchors[0].kind == rb_types::AnchorKind::File
                                && filter.anchors[0].value == "src/a.rs"
                            {
                                hit()
                            } else {
                                Vec::new()
                            }
                        }
                        _ => hit(),
                    };
                    Response::Recalled {
                        results,
                        // Keyed on the query so the typed-wrapper test can prove
                        // the W1.6d flag rides the wire to `recall_with_status`.
                        degraded: query == "degraded",
                        abstained: None,
                        snapshot: (query == "audited").then_some(rb_types::CorpusSnapshot {
                            memories: 7,
                            generation: 42,
                            last_write_epoch_s: 99,
                        }),
                    }
                }
                Request::Get { .. } => Response::Got {
                    memory: Some(note()),
                },
                Request::List {
                    min_importance,
                    limit,
                    filter,
                } => {
                    // Filter-parity probe (keyed on limit=42): a note comes
                    // back ONLY when min_importance rode the legacy slot and
                    // the new dimensions rode the additive filter.
                    let memories = if limit == 42 {
                        if min_importance == Some(6)
                            && filter.min_importance.is_none()
                            && filter.state == rb_types::MemoryState::Archived
                        {
                            vec![note()]
                        } else {
                            Vec::new()
                        }
                    } else {
                        vec![note()]
                    };
                    // As-of probe (keyed on limit=77): a well-behaved as-of
                    // daemon answers with the envelope; every other list —
                    // including an as-of one — gets none, which is what a
                    // daemon that dropped `as_of` would send (Vikunja #102).
                    match filter.as_of {
                        Some(t) if limit == 77 => Response::ListedAsOf {
                            memories,
                            as_of: rb_types::AsOfPage::recorded(t, None),
                        },
                        _ => Response::Listed { memories },
                    }
                }
                Request::Graph { .. } => Response::GraphResult {
                    memories: vec![note()],
                },
                Request::Update { .. } => Response::Updated,
                Request::Link { .. } => Response::Linked,
                Request::Feedback { .. } => Response::FeedbackRecorded { confidence: 0.7 },
                Request::Delete { .. } => Response::Deleted,
                Request::Context => Response::ContextResult {
                    context: rb_types::ProjectContext {
                        stable: vec![rb_types::ContextEntry::from_memory(
                            {
                                let mut memory = note();
                                memory.id = fixed_id.clone();
                                memory.memory_type = MemoryType::Constraint;
                                memory
                            },
                            true,
                            None,
                        )],
                        snapshot: None,
                        repo_state: None,
                    },
                },
                Request::Ping => Response::Pong {
                    contract_version: CONTRACT_VERSION,
                    recall_channels: None,
                },
                Request::Subscribe { .. } => Response::Pong {
                    contract_version: CONTRACT_VERSION,
                    recall_channels: None,
                },
                Request::RunJob { .. } => Response::JobRan {
                    scanned: 4,
                    changed: 2,
                    skipped: 2,
                },
                Request::Reembed { .. } => Response::JobRan {
                    scanned: 6,
                    changed: 5,
                    skipped: 1,
                },
                Request::NamespaceRename { merge, .. } => Response::NamespaceRenamed {
                    // Canned counts keyed on `merge` so the typed-wrapper test
                    // can prove the flag rides the wire.
                    moved: if merge { 7 } else { 3 },
                    vectors: 2,
                },
                Request::RetryCleanup => Response::CleanupRetried {
                    wal_checkpoint: Some(rb_types::WalCheckpointOutcome {
                        busy: false,
                        log_frames: 0,
                        checkpointed_frames: 0,
                    }),
                    wal_checkpoint_error: None,
                },
                Request::Scrub => {
                    scrub_requests += 1;
                    if scrub_requests == 1 {
                        Response::Scrubbed {
                            scanned: 9,
                            redacted: 2,
                            reembed_pending: 1,
                            wal_checkpoint: Some(rb_types::WalCheckpointOutcome {
                                busy: true,
                                log_frames: 7,
                                checkpointed_frames: 3,
                            }),
                            wal_checkpoint_error: None,
                        }
                    } else {
                        Response::Scrubbed {
                            scanned: 9,
                            redacted: 2,
                            reembed_pending: 1,
                            wal_checkpoint: None,
                            wal_checkpoint_error: Some("checkpoint unavailable".to_string()),
                        }
                    }
                }
                // Canned payload keyed on `window_days` so the typed-wrapper
                // test can prove the window rides the wire.
                Request::Stats { window_days } => Response::Stats {
                    stats: rb_types::MemoryStats {
                        window_days: window_days.unwrap_or(30),
                        live: 5,
                        ..Default::default()
                    },
                    provider_model: "deterministic".to_string(),
                    writer_alive: true,
                },
                // Canned payloads keyed on dry_run/mode so the typed-wrapper
                // test can prove both flags ride the wire.
                Request::Forget {
                    policy,
                    mode,
                    dry_run,
                } => {
                    if dry_run {
                        Response::ForgetPlanned {
                            plan: rb_types::ForgetPlan {
                                mode,
                                candidates: vec![],
                                total_eligible: u64::from(policy.enabled),
                            },
                        }
                    } else {
                        Response::ForgetDone {
                            outcome: rb_types::ForgetOutcome {
                                mode,
                                archived: u64::from(mode == rb_types::ForgetMode::Apply),
                                purged: u64::from(mode == rb_types::ForgetMode::Hard),
                                skipped: 0,
                                total_eligible: 1,
                                remaining: 0,
                                failure: None,
                                ..Default::default()
                            },
                        }
                    }
                }
                // Canned payload echoing `id` and keyed on `depth` so the
                // typed-wrapper test can prove both ride the wire.
                Request::History { id, depth } => Response::History {
                    history: rb_types::MemoryHistory {
                        namespace: "global".to_string(),
                        depth: depth.unwrap_or(100),
                        chain_limit: 200,
                        edge_limit: 200,
                        chain: vec![rb_types::HistoryEntry {
                            id,
                            summary: "canned".to_string(),
                            importance: 5,
                            confidence: 1.0,
                            created_at: chrono::Utc::now(),
                            archived: false,
                            archived_at: None,
                            contested: false,
                            current: true,
                            is_target: true,
                            superseded_by: None,
                            predecessors: Vec::new(),
                            evidence: None,
                            origin_user: None,
                            origin_host: None,
                            origin_agent: None,
                            origin_source: None,
                        }],
                        edges: Vec::new(),
                        cycle_detected: false,
                        truncated: false,
                    },
                },
                // Canned payloads keyed on dry_run/policy/since/limit so the
                // typed-wrapper test can prove every knob rides the wire.
                Request::Review {
                    policy,
                    dry_run,
                    since,
                    limit,
                    ..
                } => {
                    if dry_run {
                        Response::ReviewPlanned {
                            plan: rb_types::ReviewPlan {
                                policy,
                                totals: rb_types::ReviewTotals {
                                    contradictions: 1,
                                    near_duplicates: since.unwrap_or(0),
                                    low_confidence: u64::from(limit.unwrap_or(0)),
                                    ..Default::default()
                                },
                                ..Default::default()
                            },
                        }
                    } else {
                        Response::ReviewDone {
                            outcome: rb_types::ReviewOutcome {
                                policy,
                                merged: 1,
                                ..Default::default()
                            },
                        }
                    }
                }
                // Echo the canonical key + action so the wrapper test can
                // prove reason/ids/action ride the wire.
                Request::Resolve {
                    reason,
                    ids,
                    action,
                    ..
                } => Response::Resolved {
                    resolution: rb_types::ReviewResolution {
                        key: rb_types::review_item_key(reason, &ids),
                        action: action.kind_str().to_string(),
                        ..Default::default()
                    },
                },
            };
            write_frame(&mut framed, &resp).await.unwrap();
        }
    }

    async fn connect(path: &std::path::Path) -> Client {
        Client::connect(path, Namespace::Global).await.unwrap()
    }

    #[tokio::test]
    async fn retry_cleanup_never_falls_back_after_a_lost_or_unsupported_reply() {
        for dropped in [false, true] {
            let (_dir, sock) = socket_path();
            let listener = UnixListener::bind(&sock).unwrap();
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut framed = Framed::new(stream, LengthDelimitedCodec::new());
                let _: Handshake = read_frame(&mut framed).await.unwrap();
                write_frame(
                    &mut framed,
                    &HandshakeAck {
                        contract_version: CONTRACT_VERSION,
                        ok: true,
                        message: None,
                        capabilities: vec![],
                    },
                )
                .await
                .unwrap();
                assert!(matches!(
                    read_frame::<_, Request>(&mut framed).await.unwrap(),
                    Request::RetryCleanup
                ));
                if !dropped {
                    write_frame(&mut framed, &Response::Linked).await.unwrap();
                    let next: rb_types::Result<Request> = read_frame(&mut framed).await;
                    assert!(next.is_err());
                }
            });
            let mut client = connect(&sock).await;
            assert!(client.retry_cleanup().await.is_err());
            drop(client);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn recall_audit_client_preserves_present_and_absent_evidence() {
        let (_dir, sock) = socket_path();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = tokio::spawn(serve(listener, MemoryId::new()));
        let mut client = connect(&sock).await;
        for (query, expected) in [("audited", Some("7:42:99")), ("degraded", None)] {
            let (hits, degraded, reason, snapshot) = client
                .recall_filtered_with_status(query.into(), Default::default(), 1)
                .await
                .unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(degraded, query == "degraded");
            assert!(reason.is_none());
            assert_eq!(snapshot.map(|s| s.fingerprint()).as_deref(), expected);
        }
        drop(client);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn forget_wrappers_carry_mode_and_dry_run_over_the_wire() {
        let (_dir, sock) = socket_path();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = tokio::spawn(serve(listener, MemoryId::new()));

        let mut client = connect(&sock).await;
        let policy = rb_types::RetentionPolicy {
            enabled: true,
            max_age_days: Some(30),
            ..rb_types::RetentionPolicy::default()
        };
        // Plan: dry_run=true rode the wire (the fake keys total on enabled).
        let plan = client
            .forget_plan(policy.clone(), rb_types::ForgetMode::Apply)
            .await
            .unwrap();
        assert_eq!(plan.total_eligible, 1);
        assert_eq!(plan.mode, rb_types::ForgetMode::Apply);
        // Execute: mode rides the wire (the fake keys counts on it).
        let outcome = client
            .forget_execute(policy.clone(), rb_types::ForgetMode::Apply)
            .await
            .unwrap();
        assert_eq!((outcome.archived, outcome.purged), (1, 0));
        assert!(outcome.failure.is_none());
        let outcome = client
            .forget_execute(policy, rb_types::ForgetMode::Hard)
            .await
            .unwrap();
        assert_eq!((outcome.archived, outcome.purged), (0, 1));
        assert!(outcome
            .failure
            .as_deref()
            .is_some_and(|f| f.contains("unverified")));

        drop(client);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn review_wrappers_carry_policy_dry_run_and_resolution_over_the_wire() {
        let (_dir, sock) = socket_path();
        let listener = UnixListener::bind(&sock).unwrap();
        let server = tokio::spawn(serve(listener, MemoryId::new()));

        let mut client = connect(&sock).await;

        // Plan: dry_run=true rode the wire (the fake keys the totals on it)
        // and the knobs echo back through the canned payload.
        let plan = client
            .review_plan(
                Some(rb_types::ReviewPolicy::AutoMergeDups),
                Some(7),
                Some(3),
                Some(0.97),
            )
            .await
            .unwrap();
        assert_eq!(plan.policy, Some(rb_types::ReviewPolicy::AutoMergeDups));
        assert_eq!(plan.totals.contradictions, 1, "dry_run rode the wire");
        assert_eq!(plan.totals.near_duplicates, 7, "since rode the wire");
        assert_eq!(plan.totals.low_confidence, 3, "limit rode the wire");

        // Apply: dry_run=false rides the wire and the outcome comes back typed.
        let outcome = client
            .review_apply(rb_types::ReviewPolicy::AutoMergeDups, None, None, None)
            .await
            .unwrap();
        assert_eq!(outcome.policy, Some(rb_types::ReviewPolicy::AutoMergeDups));
        assert_eq!(outcome.merged, 1, "apply keyed the canned outcome");

        // Per-item resolve: reason/ids/action ride the wire.
        let a = MemoryId::new();
        let b = MemoryId::new();
        let resolution = client
            .resolve_review_item(
                rb_types::ReviewReason::NearDuplicate,
                vec![a.clone(), b.clone()],
                rb_types::ReviewAction::Snooze { days: 9 },
                None,
            )
            .await
            .unwrap();
        assert_eq!(resolution.action, "snooze");
        assert_eq!(
            resolution.key,
            rb_types::review_item_key(rb_types::ReviewReason::NearDuplicate, &[a, b])
        );

        drop(client);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn historical_restore_requires_capability_without_breaking_identityless_writes() {
        for advertised in [false, true] {
            let (_directory, path) = socket_path();
            let listener = UnixListener::bind(&path).unwrap();
            let id = MemoryId::new();
            let capabilities = if advertised {
                vec![crate::CAP_LEGACY_QUARANTINE.into()]
            } else {
                vec![]
            };
            let server = tokio::spawn(serve_with_capabilities(listener, id.clone(), capabilities));
            let mut client = connect(&path).await;
            let probe = client
                .has_historical_duplicate("old unknown row".into())
                .await;
            if advertised {
                assert!(probe.unwrap());
            } else {
                assert!(matches!(probe, Err(Error::InvalidArgument(_))));
            }
            let restored = client
                .remember_anchored_with_intent(
                    "old unknown row".into(),
                    None,
                    MemoryType::Insight,
                    5,
                    vec![],
                    vec![],
                    vec![],
                    None,
                    vec![],
                    None,
                    None,
                    false,
                    false,
                    true,
                )
                .await;
            if advertised {
                assert_eq!(restored.unwrap(), id);
            } else {
                assert!(matches!(restored, Err(Error::InvalidArgument(_))));
            }
            let fresh = client
                .remember(
                    "new unverified row".into(),
                    None,
                    MemoryType::Insight,
                    5,
                    vec![],
                    vec![],
                    vec![],
                    None,
                )
                .await
                .unwrap();
            assert_eq!(fresh, id);
            drop(client);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn curation_intent_requires_capability_without_breaking_legacy_operations() {
        for advertised in [false, true] {
            let (_directory, path) = socket_path();
            let listener = UnixListener::bind(&path).unwrap();
            let id = MemoryId::new();
            let capabilities = if advertised {
                vec![crate::CAP_HUMAN_CURATION.into()]
            } else {
                vec![]
            };
            let server = tokio::spawn(serve_with_capabilities(listener, id.clone(), capabilities));
            let mut client = connect(&path).await;
            for human_curated in [false, true] {
                let result = client
                    .update(
                        id.clone(),
                        MemoryUpdates {
                            human_curated: Some(human_curated),
                            ..Default::default()
                        },
                    )
                    .await;
                if advertised {
                    result.unwrap();
                } else {
                    assert!(matches!(result, Err(Error::InvalidArgument(_))));
                }
            }
            let result = client
                .remember_anchored_with_intent(
                    "curated decision".into(),
                    None,
                    MemoryType::Insight,
                    5,
                    vec![],
                    vec![],
                    vec![],
                    None,
                    vec![],
                    None,
                    None,
                    true,
                    false,
                    false,
                )
                .await;
            if advertised {
                assert_eq!(result.unwrap(), id);
            } else {
                assert!(matches!(result, Err(Error::InvalidArgument(_))));
            }
            client
                .update(
                    id,
                    MemoryUpdates {
                        importance: Some(7),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!(client.ping().await.unwrap(), CONTRACT_VERSION);
            drop(client);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn anchor_payloads_are_rejected_against_a_daemon_without_the_capability() {
        // Old-daemon compatibility: a pre-anchor daemon advertises no
        // `anchors` capability. It would silently IGNORE anchor filters on
        // the additive `filter` field (pre-parity daemons) and silently DROP
        // `Remember.anchors` — so the client must reject anchor-bearing calls
        // LOCALLY, before any frame is sent. (The fake server here — acking
        // with NO capabilities — would happily return a hit/ack for any
        // request, so an Err proves the request never round-tripped.)
        use rb_types::{AnchorFilter, AnchorKind, RecallFilter};
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(serve(listener, MemoryId::new()));

        let mut c = connect(&path).await;
        assert!(
            !c.supports_anchors(),
            "a capability-less ack must read as unsupported"
        );
        let anchored = RecallFilter {
            anchors: vec![AnchorFilter {
                kind: AnchorKind::File,
                value: "src/lib.rs".into(),
            }],
            ..Default::default()
        };

        let err = c
            .recall_filtered_with_status("q".into(), anchored.clone(), 5)
            .await
            .unwrap_err();
        assert!(
            matches!(err, rb_types::Error::InvalidArgument(_)),
            "recall must fail fast client-side, got {err:?}"
        );

        let err = c.list_filtered(anchored, 5).await.unwrap_err();
        assert!(
            matches!(err, rb_types::Error::InvalidArgument(_)),
            "list must fail fast client-side, got {err:?}"
        );

        // Even a local rejection must consume the key before the plain write below.
        c.set_next_choice_key("other".into()).unwrap();
        let err = c
            .remember_anchored(
                "anchored body".into(),
                None,
                MemoryType::Insight,
                5,
                vec![],
                vec![],
                vec![],
                None,
                vec![rb_types::MemoryAnchor::parse_file_spec("src/a.rs").unwrap()],
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, rb_types::Error::InvalidArgument(_)),
            "anchored remember must fail fast client-side, got {err:?}"
        );

        // Anchor-FREE calls still work against the old daemon (graceful
        // degradation, not a hard cut).
        let listed = c.list_filtered(RecallFilter::default(), 5).await.unwrap();
        assert_eq!(listed.len(), 1);
        let id = c
            .remember_anchored(
                "plain body".into(),
                None,
                MemoryType::Insight,
                5,
                vec![],
                vec![],
                vec![],
                None,
                vec![],
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(id.to_string().len(), 36);

        drop(c);
        server.await.unwrap();
    }

    fn as_of_filter() -> rb_types::RecallFilter {
        rb_types::RecallFilter {
            as_of: Some(chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
            ..Default::default()
        }
    }

    /// #88 test 11: a daemon without the `as_of` capability would drop the
    /// field and answer an active-only list, so the client fails BEFORE
    /// sending, naming the capability — through the typed wrapper and the
    /// raw request path alike — and the connection stays usable.
    #[tokio::test]
    async fn as_of_is_rejected_against_a_daemon_without_the_capability() {
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        // The fake server answers ANY list with rows, so an Err proves the
        // request never round-tripped.
        let server = tokio::spawn(serve(listener, MemoryId::new()));
        let mut c = connect(&path).await;
        assert!(!c.supports_as_of());

        let err = c.list_as_of(as_of_filter(), 5).await.unwrap_err();
        match &err {
            rb_types::Error::InvalidArgument(msg) => {
                assert!(
                    msg.contains("`as_of` capability"),
                    "names the capability: {msg}"
                );
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
        let raw = c
            .request(Request::List {
                min_importance: None,
                limit: 5,
                filter: as_of_filter(),
            })
            .await
            .unwrap_err();
        assert!(
            matches!(raw, rb_types::Error::InvalidArgument(_)),
            "{raw:?}"
        );
        let recall = c
            .recall_filtered_with_status("q".into(), as_of_filter(), 5)
            .await
            .unwrap_err();
        assert!(
            matches!(recall, rb_types::Error::InvalidArgument(_)),
            "{recall:?}"
        );
        // An as-of filter never leaks through the envelope-dropping wrapper.
        assert!(c.list_filtered(as_of_filter(), 5).await.is_err());

        // Non-as-of lists still work against the old daemon.
        let listed = c
            .list_filtered(rb_types::RecallFilter::default(), 5)
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        drop(c);
        server.await.unwrap();
    }

    /// #88 test 12: an as-of request answered WITHOUT `temporal_basis` (no
    /// as-of envelope) is an error, never rows — on the typed and raw paths.
    #[tokio::test]
    async fn as_of_response_without_temporal_basis_is_an_error() {
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(serve_with_capabilities(
            listener,
            MemoryId::new(),
            vec![crate::CAP_AS_OF.to_string()],
        ));
        let mut c = connect(&path).await;
        assert!(c.supports_as_of());

        let err = c.list_as_of(as_of_filter(), 5).await.unwrap_err();
        match &err {
            rb_types::Error::Storage(msg) => assert!(msg.contains("temporal_basis"), "{msg}"),
            other => panic!("expected a temporal_basis error, got {other:?}"),
        }
        let raw = c
            .request(Request::List {
                min_importance: None,
                limit: 5,
                filter: as_of_filter(),
            })
            .await
            .unwrap_err();
        assert!(matches!(raw, rb_types::Error::Storage(_)), "{raw:?}");

        // The well-formed answer (limit 77 probe) returns rows + envelope.
        let (rows, page) = c.list_as_of(as_of_filter(), 77).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(page.temporal_basis, rb_types::TemporalBasis::Recorded);
        assert_eq!(page.precision, rb_types::TimePrecision::Second);
        assert!(!page.truncated);
        drop(c);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn project_readiness_is_gated_independently_of_decisions_and_anchors() {
        for caps in [
            vec![],
            vec![crate::CAP_AGENT_DECISIONS.into()],
            vec![crate::CAP_ANCHORS.into(), crate::CAP_AGENT_DECISIONS.into()],
        ] {
            let (_dir, path) = socket_path();
            let listener = UnixListener::bind(&path).unwrap();
            let decisions = !caps.is_empty();
            let anchors = caps.len() == 2;
            let server = tokio::spawn(serve_with_capabilities(listener, MemoryId::new(), caps));
            let mut c = connect(&path).await;
            assert_eq!(c.advertises_agent_decisions(), decisions);
            assert_eq!(c.supports_anchors(), anchors);
            assert!(!c.supports_project_readiness());
            assert!(matches!(
                c.request(Request::FoldReceipt {
                    request_id: "fold-1".into()
                })
                .await,
                Err(Error::InvalidArgument(_))
            ));
            assert!(matches!(
                c.send_request(&Request::ProjectReadiness).await,
                Err(Error::InvalidArgument(_))
            ));
            assert!(matches!(
                c.project_readiness().await,
                Err(Error::InvalidArgument(_))
            ));
            assert!(matches!(
                c.request(Request::Ping).await.unwrap(),
                Response::Pong { .. }
            ));
            drop(c);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn project_readiness_rejects_malformed_and_overflowing_evidence() {
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut framed = bounded_framed(stream);
            let _: Handshake = read_frame(&mut framed).await.unwrap();
            write_frame(
                &mut framed,
                &HandshakeAck {
                    contract_version: CONTRACT_VERSION,
                    ok: true,
                    message: None,
                    capabilities: vec![crate::CAP_PROJECT_READINESS.into()],
                },
            )
            .await
            .unwrap();
            for (live, missing, pending, dimension) in [
                (1, 1, 0, 8),
                (0, 1, 1, 8),
                (0, u64::MAX, 0, 8),
                (2, 1, 2, 0),
                (2, 1, 2, 8),
            ] {
                assert!(matches!(
                    read_frame::<_, Request>(&mut framed).await.unwrap(),
                    Request::ProjectReadiness
                ));
                write_frame(&mut framed, &serde_json::json!({"result":"ProjectReadiness", "readiness":{
                    "namespace":"project:probe", "db_path":"/tmp/db", "db_file_identity":[2,3], "site_matches":true,
                    "writer_alive":true, "enrichment_active":false, "model":"local", "dimension":dimension, "input_version":"v2",
                    "db_model":"local", "db_dimension":8, "coverage":{"live":live, "missing":missing, "stale":1, "current":0, "pending":pending}
                }})).await.unwrap();
            }
        });
        let mut c = Client::connect(&path, Namespace::Project("probe".into()))
            .await
            .unwrap();
        assert!(c.supports_project_readiness());
        for _ in 0..4 {
            assert!(c.project_readiness().await.is_err());
        }
        assert_eq!(
            c.project_readiness()
                .await
                .unwrap()
                .coverage
                .unwrap()
                .pending,
            2
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn decisions_require_both_capabilities_before_any_bytes_are_sent() {
        for caps in [
            vec![],
            vec![crate::CAP_ANCHORS.into()],
            vec![crate::CAP_AGENT_DECISIONS.into()],
        ] {
            let (_dir, path) = socket_path();
            let listener = UnixListener::bind(&path).unwrap();
            let server = tokio::spawn(serve_with_capabilities(listener, MemoryId::new(), caps));
            let mut c = connect(&path).await;
            let req = Request::Decision(rb_types::Decision::Get {
                choice_key: "db".into(),
            });
            for err in [
                c.send_request(&req).await.unwrap_err(),
                c.request(req).await.unwrap_err(),
            ] {
                assert!(matches!(err, Error::InvalidArgument(msg) if msg.contains("upgrade")));
            }
            assert!(matches!(
                c.request(Request::Ping).await.unwrap(),
                Response::Pong { .. }
            ));
            drop(c);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn anchor_payloads_flow_when_the_daemon_advertises_the_capability() {
        use rb_types::{AnchorFilter, AnchorKind, RecallFilter};
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let fixed_id = MemoryId::new();
        let server = tokio::spawn(serve_with_capabilities(
            listener,
            fixed_id.clone(),
            vec![crate::CAP_ANCHORS.to_string()],
        ));

        let mut c = connect(&path).await;
        assert!(
            c.supports_anchors(),
            "the capability must be read off the ack"
        );

        // Anchored remember: the fake server ASSERTS the anchors rode the
        // frame for this content (a mismatch panics the joined task).
        let id = c
            .remember_anchored(
                "anchored-probe".into(),
                None,
                MemoryType::Insight,
                5,
                vec![],
                vec![],
                vec![],
                None,
                vec![
                    rb_types::MemoryAnchor::parse_file_spec("src/a.rs:3-9").unwrap(),
                    rb_types::MemoryAnchor::new(AnchorKind::Symbol, "Foo::bar").unwrap(),
                ],
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(id, fixed_id);

        // Anchor filters ride the additive filter field: a hit comes back
        // ONLY when the fake server saw them there.
        let (results, _, _, _) = c
            .recall_filtered_with_status(
                "probe-anchors".into(),
                RecallFilter {
                    anchors: vec![AnchorFilter {
                        kind: AnchorKind::File,
                        value: "src/a.rs".into(),
                    }],
                    ..Default::default()
                },
                5,
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 1, "anchor filter must ride the wire");

        // An invalid anchor is still rejected locally (validation before send).
        let err = c
            .remember_anchored(
                "bad".into(),
                None,
                MemoryType::Insight,
                5,
                vec![],
                vec![],
                vec![],
                None,
                vec![rb_types::MemoryAnchor {
                    file_hash: None,
                    range_hash: None,
                    kind: AnchorKind::Commit,
                    value: "abc".into(),
                    start_line: Some(1),
                    end_line: None,
                }],
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, rb_types::Error::InvalidArgument(_)));

        drop(c);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn filtered_wrappers_split_legacy_slots_from_the_additive_filter() {
        use rb_types::{MemoryState, RecallFilter};
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(serve(listener, MemoryId::new()));

        let mut c = connect(&path).await;

        // A single type + tags are expressible pre-filter, so they must ride
        // the LEGACY wire slots (old daemons keep honoring them) and the
        // additive filter must stay off the frame.
        let (results, _, _, _) = c
            .recall_filtered_with_status(
                "probe-legacy".into(),
                RecallFilter {
                    types: vec![MemoryType::BugFix],
                    tags: vec!["t".into()],
                    ..Default::default()
                },
                5,
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 1, "legacy slots must carry type+tags");

        // New dimensions ride the additive filter field.
        let (results, _, _, _) = c
            .recall_filtered_with_status(
                "probe-filter".into(),
                RecallFilter {
                    min_confidence: Some(0.9),
                    sources: vec!["hook".into()],
                    ..Default::default()
                },
                5,
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 1, "new dimensions must ride the filter");

        // List: min_importance rides the legacy slot; state rides the filter.
        let listed = c
            .list_filtered(
                RecallFilter {
                    min_importance: Some(6),
                    state: MemoryState::Archived,
                    ..Default::default()
                },
                42,
            )
            .await
            .unwrap();
        assert_eq!(listed.len(), 1, "legacy min_importance + filtered state");

        drop(c);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn typed_wrappers_return_domain_types() {
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let fixed_id = MemoryId::new();
        let server = tokio::spawn(serve(listener, fixed_id.clone()));

        let mut c = connect(&path).await;

        let id = c
            .remember(
                "body".into(),
                Some("ctx".into()),
                MemoryType::Insight,
                6,
                vec!["k".into()],
                vec!["t".into()],
                vec![],
                Some(1.0),
            )
            .await
            .unwrap();
        assert_eq!(id, fixed_id);

        let results = c.recall("q".into(), None, vec![], 5).await.unwrap();
        assert_eq!(results.len(), 1);
        assert!((results[0].score - 0.5).abs() < f32::EPSILON);

        // The W1.6d degraded flag reaches the typed client (mock keys it on
        // the query string).
        let (results, degraded) = c
            .recall_with_status("q".into(), None, vec![], 5)
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert!(!degraded, "ordinary recall is not degraded");
        let (_, degraded) = c
            .recall_with_status("degraded".into(), None, vec![], 5)
            .await
            .unwrap();
        assert!(degraded, "the degraded flag must ride the wire");

        let got = c.get(fixed_id.clone()).await.unwrap();
        assert!(got.is_some());

        let listed = c.list(Some(5), 10).await.unwrap();
        assert_eq!(listed.len(), 1);

        let graphed = c.graph(fixed_id.clone(), 2).await.unwrap();
        assert_eq!(graphed.len(), 1);

        c.update(fixed_id.clone(), Default::default())
            .await
            .unwrap();
        c.delete(fixed_id.clone()).await.unwrap();

        let context = c.context().await.unwrap();
        assert_eq!(context.stable.len(), 1);
        assert_eq!(context.stable[0].id, fixed_id);
        assert!(context.stable[0].stale);

        let version = c.ping().await.unwrap();
        assert_eq!(version, CONTRACT_VERSION);

        let (scanned, changed, skipped) = c.run_job(rb_types::JobKind::LinkDecay).await.unwrap();
        assert_eq!((scanned, changed, skipped), (4, 2, 2));

        let (rs, rc, rk) = c.reembed(Some(10)).await.unwrap();
        assert_eq!((rs, rc, rk), (6, 5, 1));

        // The fake server keys `moved` on the merge flag, proving the flag
        // (and both namespaces) ride the wire and the counts come back typed.
        let (moved, vectors) = c
            .rename_namespace(
                Namespace::Project("scratch".into()),
                Namespace::Project("rb".into()),
                false,
            )
            .await
            .unwrap();
        assert_eq!((moved, vectors), (3, 2));
        let (moved, vectors) = c
            .rename_namespace(
                Namespace::Project("scratch".into()),
                Namespace::Project("rb".into()),
                true,
            )
            .await
            .unwrap();
        assert_eq!((moved, vectors), (7, 2));

        let scrubbed = c.scrub_with_checkpoint().await.unwrap();
        assert_eq!(
            (
                scrubbed.scanned,
                scrubbed.redacted,
                scrubbed.reembed_pending
            ),
            (9, 2, 1)
        );
        assert_eq!(
            scrubbed.wal_checkpoint,
            Some(rb_types::WalCheckpointOutcome {
                busy: true,
                log_frames: 7,
                checkpointed_frames: 3,
            })
        );
        assert!(scrubbed.wal_checkpoint_error.is_none());

        let unavailable = c.scrub_with_checkpoint().await.unwrap();
        assert!(unavailable.wal_checkpoint.is_none());
        assert_eq!(
            unavailable.wal_checkpoint_error.as_deref(),
            Some("checkpoint unavailable")
        );

        // The fake server echoes the window into the payload, proving the
        // window rides the wire and the payload comes back typed.
        let (stats, provider_model, writer_alive) = c.stats(Some(7)).await.unwrap();
        assert_eq!(stats.window_days, 7);
        assert_eq!(stats.live, 5);
        assert_eq!(provider_model, "deterministic");
        assert!(writer_alive);
        let (stats, _, _) = c.stats(None).await.unwrap();
        assert_eq!(stats.window_days, 30, "None uses the daemon default");

        // The fake server echoes the id and depth into the payload, proving
        // both ride the wire and the timeline comes back typed.
        let history = c.history(fixed_id.clone(), Some(3)).await.unwrap();
        assert_eq!(history.depth, 3);
        assert_eq!(history.chain.len(), 1);
        assert_eq!(history.chain[0].id, fixed_id);
        assert!(history.chain[0].is_target && history.chain[0].current);
        let history = c.history(fixed_id.clone(), None).await.unwrap();
        assert_eq!(history.depth, 100, "None uses the daemon safety cap");

        drop(c);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn choice_key_is_normalized_and_consumed_by_one_remember_attempt() {
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(serve(listener, MemoryId::new()));
        let mut client = connect(&path).await;
        assert!(matches!(
            client.set_next_choice_key("x".repeat(90)),
            Err(Error::InvalidArgument(_))
        ));
        client.set_next_choice_key(" HTTP_Client ".into()).unwrap();
        for content in ["choice-probe", "unkeyed"] {
            client
                .remember(
                    content.into(),
                    None,
                    MemoryType::Insight,
                    5,
                    vec![],
                    vec![],
                    vec![],
                    None,
                )
                .await
                .unwrap();
        }
        drop(client);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn remember_rejects_invalid_confidence_before_any_io() {
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        // `serve` answers ANY Remember with Remembered, so an Err here can only
        // come from the client-side validation: the frame never hit the wire.
        let server = tokio::spawn(serve(listener, MemoryId::new()));

        let mut c = connect(&path).await;
        for bad in [f32::NAN, 1.5] {
            let err = c
                .remember(
                    "body".into(),
                    None,
                    MemoryType::Insight,
                    5,
                    vec![],
                    vec![],
                    vec![],
                    Some(bad),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(err, Error::InvalidArgument(_)),
                "confidence {bad} must be InvalidArgument, got {err:?}"
            );
        }
        drop(c);
        server.await.unwrap();
    }

    // A responder that always returns a Response::Error, to prove wrappers map
    // wire errors back into rb_types::Error.
    async fn serve_error(listener: UnixListener) {
        let (stream, _addr) = listener.accept().await.unwrap();
        let mut framed: Framed<UnixStream, LengthDelimitedCodec> =
            Framed::new(stream, LengthDelimitedCodec::new());
        let _hs: Handshake = read_frame(&mut framed).await.unwrap();
        write_frame(
            &mut framed,
            &HandshakeAck {
                contract_version: CONTRACT_VERSION,
                ok: true,
                message: None,
                capabilities: vec![],
            },
        )
        .await
        .unwrap();
        let _req: Request = read_frame(&mut framed).await.unwrap();
        let resp = error_to_response(&Error::NotFound(MemoryId::new()));
        write_frame(&mut framed, &resp).await.unwrap();
    }

    #[tokio::test]
    async fn wrapper_maps_wire_error_to_domain_error() {
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(serve_error(listener));

        let mut c = connect(&path).await;
        let err = c.get(MemoryId::new()).await.unwrap_err();
        // NotFound degrades to Storage on the wire (see error.rs), but it is an
        // Err, not a falsely-successful None.
        assert!(matches!(err, Error::Storage(_)), "got {err:?}");
        server.await.unwrap();
    }
}

#[cfg(test)]
mod subscribe_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use crate::{
        read_frame, write_frame, Handshake, HandshakeAck, Request, Response, CONTRACT_VERSION,
    };
    use rb_types::{ChangeKind, MemoryChanged, MemoryId, Namespace};
    use std::path::PathBuf;
    use tokio::net::{UnixListener, UnixStream};
    use tokio_util::codec::{Framed, LengthDelimitedCodec};

    fn socket_path() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub.sock");
        (dir, path)
    }

    // Accept one connection, handshake, read exactly one Subscribe request, then
    // stream a Change frame followed by a Lagged frame, then close.
    async fn serve_stream(listener: UnixListener, change_id: MemoryId) {
        let (stream, _addr) = listener.accept().await.unwrap();
        let mut framed: Framed<UnixStream, LengthDelimitedCodec> =
            Framed::new(stream, LengthDelimitedCodec::new());
        let _hs: Handshake = read_frame(&mut framed).await.unwrap();
        write_frame(
            &mut framed,
            &HandshakeAck {
                contract_version: CONTRACT_VERSION,
                ok: true,
                message: None,
                capabilities: vec![],
            },
        )
        .await
        .unwrap();

        let req: Request = read_frame(&mut framed).await.unwrap();
        assert!(
            matches!(req, Request::Subscribe { since: None }),
            "expected Subscribe"
        );

        // The client's subscribe() blocks on this ack before returning.
        write_frame(&mut framed, &Response::SubscribeAck)
            .await
            .unwrap();

        write_frame(
            &mut framed,
            &Response::Change(MemoryChanged {
                id: change_id,
                namespace: Namespace::Global,
                kind: ChangeKind::Created,
                seq: Some(1),
            }),
        )
        .await
        .unwrap();
        write_frame(&mut framed, &Response::Lagged { dropped: 5 })
            .await
            .unwrap();
        // Drop closes the stream; the client's next recv_change returns Err(Io).
    }

    #[tokio::test]
    async fn subscribe_then_recv_change_and_lagged() {
        let (_dir, path) = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let change_id = MemoryId::new();
        let server = tokio::spawn(serve_stream(listener, change_id.clone()));

        let mut client = Client::connect(&path, Namespace::Global).await.unwrap();
        client.subscribe().await.unwrap();

        match client.recv_change().await.unwrap() {
            SubscribeItem::Change(evt) => {
                assert_eq!(evt.id, change_id);
                assert_eq!(evt.kind, ChangeKind::Created);
            }
            other => panic!("expected Change, got {other:?}"),
        }
        match client.recv_change().await.unwrap() {
            SubscribeItem::Lagged(n) => assert_eq!(n, 5),
            other => panic!("expected Lagged, got {other:?}"),
        }
        // Stream closed -> the next recv is a transport error, not a hang.
        let err = client.recv_change().await.unwrap_err();
        assert!(matches!(err, Error::Io(_)), "closed stream -> Io: {err:?}");

        server.await.unwrap();
    }
}
