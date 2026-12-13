use crate::anchor::MemoryAnchor;
use crate::link::MemoryLink;
use crate::memory_id::MemoryId;
use crate::memory_type::MemoryType;
use crate::namespace::Namespace;
use crate::trust_class::TrustClass;
use serde::{Deserialize, Serialize};

/// A single unit of memory: content plus enrichment, metadata, and links.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryNote {
    pub id: MemoryId,
    pub namespace: Namespace,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub content: String,
    pub summary: String,
    pub keywords: Vec<String>,
    pub tags: Vec<String>,
    /// The normalized choice this memory settles, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice_key: Option<String>,
    /// Explicit human decision to protect this memory from unattended
    /// maintenance. It is independent of provenance, trust, and importance.
    #[serde(default)]
    pub human_curated: bool,
    pub context: String,
    pub memory_type: MemoryType,
    /// 1-10 (validated at storage boundary).
    pub importance: u8,
    /// 0.0..=1.0 (validated at storage boundary).
    pub confidence: f32,
    pub related_files: Vec<String>,
    pub access_count: u64,
    pub last_accessed_at: Option<chrono::DateTime<chrono::Utc>>,
    pub archived_at: Option<chrono::DateTime<chrono::Utc>>,
    pub superseded_by: Option<MemoryId>,
    pub embedding_model: String,
    /// Stamp of the composition that produced this row's vector (P5 Feature A).
    /// Empty until set at write by the engine; the `reembed` batch re-embeds
    /// rows whose `(embedding_model, embedding_input_version)` stamp is stale.
    /// `#[serde(default)]` so pre-P5 payloads (which lack this field) deserialize
    /// to an empty stamp — already the valid "stale, re-embed me" sentinel.
    #[serde(default)]
    pub embedding_input_version: String,
    pub links: Vec<MemoryLink>,
    /// Read-side annotation (P5 Feature C): `true` when this memory has at least
    /// one ACTIVE `contradicts` link (inbound or outbound). NOT persisted —
    /// computed per recall/get/list/context from `memory_links`. Additive and
    /// `#[serde(default)]` so older payloads (and clients) default to `false`.
    #[serde(default)]
    pub contested: bool,
    /// Provenance (W0.5): who/where/what wrote this memory. All optional and
    /// `#[serde(default)]` (the `contested` precedent): rows written before the
    /// 004 migration — and payloads from older clients — carry `None`.
    /// `origin_user`/`origin_host` are filled daemon-side (whoami fallback);
    /// `origin_agent`/`session_id` come from the client's handshake identity.
    #[serde(default)]
    pub origin_user: Option<String>,
    #[serde(default)]
    pub origin_host: Option<String>,
    #[serde(default)]
    pub origin_agent: Option<String>,
    /// Producer surface that declared the write: `hook` | `mcp` | `cli` | `job`.
    #[serde(default)]
    pub origin_source: Option<String>,
    /// Daemon-stamped write channel (Vikunja #69): `hook`/`cli`/`mcp`/`http`.
    /// Stored in its OWN column (migration 013), OUTSIDE the client-writable
    /// record body — the daemon derives it from the connection's handshake
    /// identity (the listener for HTTP), never from a per-REQUEST payload.
    /// Honesty note (PR #89 review): the UDS kernel credential verifies the
    /// peer's UID, not its binary — the surface string is the honest
    /// first-party client's self-report, so the tag separates honest paths
    /// and degrades unknown/old clients to `None`; it is not a defense
    /// against a hostile same-user process (inside the threat boundary).
    /// `None` = pre-migration row, daemon-internal write, or an unrecognized
    /// surface. See `write_gate` module docs and docs/THREAT_MODEL.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_channel: Option<crate::write_gate::WriteChannel>,
    /// Pre-cutover row with no recorded source or channel. Quarantined until
    /// deliberately re-authored; edits and human curation never clear it.
    /// New identity-less writes are unverified, not historical, and use false.
    #[serde(default)]
    pub legacy_unknown: bool,
    #[serde(default)]
    pub session_id: Option<String>,
    /// Typed code anchors (PRD 2026-07-02): structured file/commit/symbol
    /// links, loaded from `memory_anchors` alongside the row (like `links`).
    /// Additive + `#[serde(default, skip_serializing_if)]`: pre-anchor
    /// payloads decode to an empty list, and an anchor-less note serializes
    /// byte-identical to the pre-anchor shape (the `contested` precedent) —
    /// NO CONTRACT_VERSION bump.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchors: Vec<MemoryAnchor>,
    /// Evidence-derived trust tier (Vikunja #63 trust ladder): what backs
    /// this memory, as DERIVED by the daemon from channel-substantiatable
    /// evidence — never a caller-declared field. `#[serde(default)]` so
    /// pre-ladder payloads (and rows read by old clients) decode to
    /// [`TrustClass::AgentAttested`], the same value migration 012 backfills
    /// legacy rows with, so old payloads and old rows agree.
    #[serde(default)]
    pub trust_class: TrustClass,
}

impl MemoryNote {
    /// Construct a fresh active memory. Generates an id, sets created_at == updated_at
    /// to now, empties all collections, and applies spine defaults
    /// (summary/context empty, confidence 1.0, access_count 0, embedding_model empty).
    pub fn new(
        namespace: Namespace,
        content: String,
        memory_type: MemoryType,
        importance: u8,
    ) -> Self {
        let now = chrono::Utc::now();
        Self {
            id: MemoryId::new(),
            namespace,
            created_at: now,
            updated_at: now,
            content,
            summary: String::new(),
            keywords: Vec::new(),
            tags: Vec::new(),
            choice_key: None,
            human_curated: false,
            context: String::new(),
            memory_type,
            importance,
            confidence: 1.0,
            related_files: Vec::new(),
            access_count: 0,
            last_accessed_at: None,
            archived_at: None,
            superseded_by: None,
            embedding_model: String::new(),
            embedding_input_version: String::new(),
            links: Vec::new(),
            contested: false,
            origin_user: None,
            origin_host: None,
            origin_agent: None,
            origin_source: None,
            origin_channel: None,
            legacy_unknown: false,
            session_id: None,
            anchors: Vec::new(),
            // The conservative pre-evidence default; the daemon's derivation
            // overwrites it before any durable write.
            trust_class: TrustClass::default(),
        }
    }

    /// Historical unknown provenance and HTTP-origin rows are excluded from
    /// recall/injection, but remain available on audit/detail/export surfaces.
    /// New identity-less writes stay eligible and explicitly unverified; NULL
    /// provenance alone must never classify a row as historical at read time.
    #[must_use]
    pub fn is_quarantined(&self) -> bool {
        if self.legacy_unknown {
            return true;
        }
        match self.origin_channel {
            Some(crate::write_gate::WriteChannel::Http) => true,
            Some(_) => false,
            None => self.origin_source.as_deref() == Some("http"),
        }
    }

    /// Whether accumulated negative feedback has exhausted this memory's
    /// confidence (Vikunja #59). Such rows are excluded from recall and
    /// injection like quarantined ones: the dampener alone still let a
    /// zero-confidence poison rank second behind the correct fact.
    #[must_use]
    pub fn below_recall_confidence_floor(&self) -> bool {
        self.confidence < RECALL_MIN_ELIGIBLE_CONFIDENCE
    }
}

/// Confidence at or below which a memory is withheld from recall/injection
/// (Vikunja #59; rationale and gate evidence in docs/eval/2026-09-26-recall-confidence-floor.md).
/// Two `wrong` verdicts take a 0.7 hook capture here; three take a 1.0 fact.
pub const RECALL_CONFIDENCE_FLOOR: f32 = 0.1;

/// Smallest confidence still eligible for recall: two ULPs above the floor,
/// so f32 feedback arithmetic landing one ULP above 0.1 still counts as
/// exhausted. Usable directly as a `RecallFilter::min_confidence` bound so
/// backend queries drop exhausted rows before their LIMIT.
pub const RECALL_MIN_ELIGIBLE_CONFIDENCE: f32 =
    f32::from_bits(RECALL_CONFIDENCE_FLOOR.to_bits() + 2);

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::memory_type::MemoryType;
    use crate::namespace::Namespace;

    fn sample() -> MemoryNote {
        MemoryNote::new(
            Namespace::Project("rusty-brain".into()),
            "always use one DB and one transaction".to_string(),
            MemoryType::ArchitectureDecision,
            8,
        )
    }

    #[test]
    fn new_sets_constructor_args() {
        let m = sample();
        assert_eq!(m.namespace, Namespace::Project("rusty-brain".into()));
        assert_eq!(m.content, "always use one DB and one transaction");
        assert_eq!(m.memory_type, MemoryType::ArchitectureDecision);
        assert_eq!(m.importance, 8);
    }

    #[test]
    fn new_applies_spine_defaults() {
        let m = sample();
        assert_eq!(m.summary, "");
        assert_eq!(m.context, "");
        assert!((m.confidence - 1.0).abs() < f32::EPSILON);
        assert_eq!(m.access_count, 0);
        assert_eq!(m.embedding_model, "");
        assert_eq!(m.embedding_input_version, "");
        assert!(m.keywords.is_empty());
        assert!(m.tags.is_empty());
        assert!(m.related_files.is_empty());
        assert!(m.links.is_empty());
        assert!(m.last_accessed_at.is_none());
        assert!(m.archived_at.is_none());
        assert!(m.superseded_by.is_none());
        // `contested` is a computed read-side flag (Feature C), not persisted; a
        // fresh note is never contested.
        assert!(!m.contested);
    }

    #[test]
    fn contested_defaults_to_false_when_absent_from_json() {
        // Backward compatibility: an older payload without `contested` must
        // deserialize with `contested == false` (serde default), keeping old
        // clients/data correct.
        let m = sample();
        let mut value = serde_json::to_value(&m).unwrap();
        value.as_object_mut().unwrap().remove("contested");
        let back: MemoryNote = serde_json::from_value(value).unwrap();
        assert!(!back.contested);
        assert_eq!(back.id, m.id);
    }

    #[test]
    fn new_sets_created_and_updated_equal() {
        let m = sample();
        assert_eq!(m.created_at, m.updated_at);
    }

    #[test]
    fn new_generates_unique_ids() {
        let a = sample();
        let b = sample();
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn serde_json_round_trip_preserves_all_fields() {
        let m = sample();
        let json = serde_json::to_string(&m).unwrap();
        let back: MemoryNote = serde_json::from_str(&json).unwrap();
        assert_eq!(m, back);
    }

    #[test]
    fn deserializes_pre_w05_payload_missing_provenance_fields() {
        // A pre-W0.5 MemoryNote JSON lacks the five provenance fields; they must
        // deserialize to `None` (serde defaults), keeping old payloads valid.
        let m = sample();
        let mut value = serde_json::to_value(&m).unwrap();
        let obj = value.as_object_mut().unwrap();
        for key in [
            "origin_user",
            "origin_host",
            "origin_agent",
            "origin_source",
            "session_id",
        ] {
            obj.remove(key);
        }
        let back: MemoryNote = serde_json::from_value(value).unwrap();
        assert!(back.origin_user.is_none());
        assert!(back.origin_host.is_none());
        assert!(back.origin_agent.is_none());
        assert!(back.origin_source.is_none());
        assert!(back.session_id.is_none());
    }

    #[test]
    fn anchors_default_empty_absent_from_wire_and_round_trip() {
        // Pre-anchor payload (no `anchors` key) decodes to an empty list, and
        // an anchor-less note serializes WITHOUT the key — byte-identical to
        // the pre-anchor shape (the `contested` additive-field precedent).
        let m = sample();
        assert!(m.anchors.is_empty());
        let value = serde_json::to_value(&m).unwrap();
        assert!(
            value.as_object().unwrap().get("anchors").is_none(),
            "empty anchors must not serialize: {value}"
        );
        let back: MemoryNote = serde_json::from_value(value).unwrap();
        assert!(back.anchors.is_empty());

        // A note WITH anchors round-trips them.
        let mut anchored = sample();
        anchored.anchors = vec![
            crate::MemoryAnchor::parse_file_spec("src/a.rs:3-9").unwrap(),
            crate::MemoryAnchor::new(crate::AnchorKind::Commit, "abc123").unwrap(),
        ];
        let json = serde_json::to_string(&anchored).unwrap();
        let back: MemoryNote = serde_json::from_str(&json).unwrap();
        assert_eq!(back, anchored);
    }

    #[test]
    fn deserializes_pre_p5_payload_missing_additive_fields() {
        // A pre-P5 MemoryNote JSON lacks `embedding_input_version` (and
        // `contested`). `#[serde(default)]` must let it deserialize, defaulting
        // the stamp to an empty string — the valid "stale, re-embed me" sentinel.
        let m = sample();
        let mut value = serde_json::to_value(&m).unwrap();
        let obj = value.as_object_mut().unwrap();
        obj.remove("embedding_input_version");
        obj.remove("contested");
        let back: MemoryNote = serde_json::from_value(value).unwrap();
        assert_eq!(back.embedding_input_version, "");
        assert!(!back.contested);
    }

    #[test]
    fn quarantine_derives_from_stamped_channel_with_legacy_http_fallback() {
        use crate::write_gate::WriteChannel;

        // Stamped HTTP channel -> quarantined.
        let mut m = sample();
        m.origin_channel = Some(WriteChannel::Http);
        assert!(m.is_quarantined());

        // Stamped first-party channel -> trusted even if a client also
        // claimed origin_source "http" (the column wins; claims are advisory).
        let mut m = sample();
        m.origin_channel = Some(WriteChannel::Hook);
        m.origin_source = Some("http".to_string());
        assert!(!m.is_quarantined());

        // Legacy pre-column row: daemon-stamped origin_source "http" (only
        // the HTTP listener ever set that value) -> quarantined.
        let mut m = sample();
        m.origin_source = Some("http".to_string());
        assert!(m.is_quarantined());

        // Sourced legacy rows remain eligible; new identity-less rows are
        // explicitly unverified, not inferred historical from NULL provenance.
        let mut m = sample();
        m.origin_source = Some("hook".to_string());
        assert!(!m.is_quarantined());
        let unverified = sample();
        assert!(!unverified.legacy_unknown && !unverified.is_quarantined());
        assert_eq!(
            serde_json::to_value(&unverified).unwrap()["legacy_unknown"],
            false
        );
        let mut job = sample();
        job.origin_source = Some("job".into());
        assert!(!job.is_quarantined());
        m.legacy_unknown = true;
        m.origin_channel = Some(WriteChannel::Cli);
        m.human_curated = true;
        assert!(
            m.is_quarantined(),
            "restoring or curating must never upgrade history"
        );
    }

    #[test]
    fn confidence_floor_boundary_is_point_one_with_one_ulp_tolerance() {
        let at = |c: f32| {
            let mut m = sample();
            m.confidence = c;
            m.below_recall_confidence_floor()
        };
        assert!(at(0.0));
        assert!(at(0.1));
        assert!(at(f32::from_bits(0.1_f32.to_bits() + 1)));
        assert!(at(0.7 - 0.3 - 0.3), "two wrong verdicts on a hook capture");
        assert!(!at(f32::from_bits(0.1_f32.to_bits() + 2)));
        assert!(!at(0.25));
        assert!(!at(0.7));
    }

    #[test]
    fn origin_channel_is_additive_and_skipped_when_absent() {
        // Pre-#69 payloads (no `origin_channel` key) decode to None, and a
        // None note serializes WITHOUT the key — byte-identical to the
        // pre-#69 wire shape (the `contested`/`anchors` additive precedent).
        let m = sample();
        assert!(m.origin_channel.is_none());
        let value = serde_json::to_value(&m).unwrap();
        assert!(
            value.as_object().unwrap().get("origin_channel").is_none(),
            "None channel must not serialize: {value}"
        );

        let mut stamped = sample();
        stamped.origin_channel = Some(crate::write_gate::WriteChannel::Mcp);
        let json = serde_json::to_string(&stamped).unwrap();
        let back: MemoryNote = serde_json::from_str(&json).unwrap();
        assert_eq!(back.origin_channel, stamped.origin_channel);
    }
}
