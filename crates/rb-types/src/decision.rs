//! Exact, namespace-bound decisions. A write receipt is not an ownership read.
use crate::{
    normalize_anchor_value, normalize_choice_key, validate_request_id, AnchorKind,
    AnchorObservation, DependencyEventKind, Error, HistorySourceStatus, MemoryAnchor, MemoryId,
    MemoryType, ObservedRepoState, RequestKey, Result, TrustClass, WriteChannel,
};
use serde::{Deserialize, Deserializer, Serialize};

#[cfg(test)]
#[path = "decision_tests.rs"]
mod tests;

// A present null must never turn a replacement into a create or restart a cursor.
fn present_id<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<MemoryId>, D::Error> {
    MemoryId::deserialize(d).map(Some)
}

pub const DECISION_DEFAULT_LIMIT: usize = 50;
pub const DECISION_MAX_LIMIT: usize = 500;
fn default_limit() -> usize {
    DECISION_DEFAULT_LIMIT
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Decision {
    Write(#[serde(deserialize_with = "decode_write")] DecisionWrite),
    Get {
        choice_key: String,
    },
    Impact {
        source_id: MemoryId,
        #[serde(
            default,
            deserialize_with = "present_id",
            skip_serializing_if = "Option::is_none"
        )]
        after: Option<MemoryId>,
        #[serde(default = "default_limit")]
        limit: usize,
    },
}

/// Clients start with a locator string. Only a materialized anchor goes on the wire.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DecisionWrite<F = MemoryAnchor> {
    pub choice_key: String,
    pub content: String,
    pub rationale: String,
    pub file: F,
    pub request_id: String,
    #[serde(
        default,
        deserialize_with = "present_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub supersedes: Option<MemoryId>,
}

// Keep the legacy MemoryAnchor decoder forward-compatible outside this closed operation.
#[derive(Deserialize)]
#[serde(remote = "MemoryAnchor", deny_unknown_fields)]
struct DecisionFile {
    kind: AnchorKind,
    value: String,
    start_line: Option<u32>,
    end_line: Option<u32>,
    file_hash: Option<String>,
    range_hash: Option<String>,
}

fn decode_write<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<DecisionWrite, D::Error> {
    #[derive(Deserialize)]
    struct File(#[serde(with = "DecisionFile")] MemoryAnchor);
    Ok(DecisionWrite::<File>::deserialize(d)?.map_file(|f| f.0))
}

impl<F> DecisionWrite<F> {
    fn map_file(self, f: impl FnOnce(F) -> MemoryAnchor) -> DecisionWrite {
        DecisionWrite {
            choice_key: self.choice_key,
            content: self.content,
            rationale: self.rationale,
            file: f(self.file),
            request_id: self.request_id,
            supersedes: self.supersedes,
        }
    }
}

impl DecisionWrite<String> {
    /// Pure argument validation before any filesystem access.
    pub fn parse_file(self) -> Result<DecisionWrite> {
        let anchor = MemoryAnchor::parse_file_spec(&self.file)
            .map_err(|_| Error::InvalidArgument("invalid decision file or line range".into()))?;
        let mut write = self.map_file(|_| anchor);
        write.normalize_args()?;
        Ok(write)
    }
}

impl DecisionWrite {
    fn normalize_args(&mut self) -> Result<()> {
        self.choice_key = normalize_choice_key(&self.choice_key)?;
        validate_request_id(&self.request_id)?;
        if self.content.trim().is_empty() || self.rationale.trim().is_empty() {
            return Err(Error::InvalidArgument(
                "decision content and rationale must be nonblank".into(),
            ));
        }
        self.file.normalize_decision_file()
    }

    /// After normalization, bind every authored field except the ledger ID to a distinct intent.
    pub fn request_key(&self) -> Result<RequestKey> {
        let args = serde_json::to_vec(&(
            "decision_write",
            &self.choice_key,
            &self.content,
            &self.rationale,
            &self.file,
            &self.supersedes,
        ))
        .map_err(|e| Error::Serialization(e.to_string()))?;
        RequestKey::new(self.request_id.clone(), &args)
    }
}

impl MemoryAnchor {
    /// Validate the locator both before client hashing and at daemon admission.
    pub fn normalize_decision_file(&mut self) -> Result<()> {
        self.value = normalize_anchor_value(self.kind, &self.value);
        if self.kind != AnchorKind::File
            || self.value.contains(['\0', '\\'])
            || self.value.as_bytes().get(1) == Some(&b':')
            || self.value.split('/').any(|p| matches!(p, "" | "." | ".."))
            || self.start_line.is_some() != self.end_line.is_some()
        {
            return Err(Error::InvalidArgument(
                "expected one project-relative file, optionally with a complete range".into(),
            ));
        }
        self.validate()
    }
}
impl Decision {
    /// Validate again at daemon admission, without resolving any client paths.
    pub fn normalize(&mut self) -> Result<()> {
        match self {
            Self::Write(write) => {
                write.normalize_args()?;
                if write.file.file_hash.is_none()
                    || write.file.start_line.is_some() != write.file.range_hash.is_some()
                {
                    return Err(Error::InvalidArgument(
                        "decision evidence requires a file hash and a hash for any range".into(),
                    ));
                }
            }
            Self::Get { choice_key } => *choice_key = normalize_choice_key(choice_key)?,
            Self::Impact { limit, .. } if !(1..=DECISION_MAX_LIMIT).contains(limit) => {
                return Err(Error::InvalidArgument(format!(
                    "decision impact limit must be 1..={DECISION_MAX_LIMIT}"
                )));
            }
            Self::Impact { .. } => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStatus {
    Available,
    Restricted,
    Absent,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DecisionCurrent {
    pub status: DecisionStatus,
    pub choice_key: String,
    #[serde(default, deserialize_with = "decode_holder")]
    pub holder: Option<DecisionHolder>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

// A positional array can deserialize as a struct. Forward only named fields
// directly to the derived decoder so duplicate keys are still rejected.
fn decode_holder<'de, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<DecisionHolder>, D::Error> {
    struct Holder;
    impl<'de> serde::de::Visitor<'de> for Holder {
        type Value = Option<DecisionHolder>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a decision holder object or null")
        }

        fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            map: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            DecisionHolder::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Some)
        }
    }
    d.deserialize_any(Holder)
}

/// A scoped view; deliberately excludes raw links, foreign IDs and access counters.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DecisionHolder {
    pub id: MemoryId,
    pub choice_key: String,
    pub memory_type: MemoryType,
    pub content: String,
    pub context: String,
    pub confidence: f32,
    pub trust_class: TrustClass,
    pub human_curated: bool,
    // Absence means truncated evidence; an unknown origin is an explicit null.
    #[serde(deserialize_with = "Option::deserialize")]
    pub origin_user: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub origin_host: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub origin_agent: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub origin_source: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub origin_channel: Option<WriteChannel>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub session_id: Option<String>,
    pub anchors: Vec<MemoryAnchor>,
    pub source_status: HistorySourceStatus,
    pub observations: Vec<DecisionObservation>,
    pub contested: bool,
    pub dependency_review: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionObservation {
    pub observation: AnchorObservation,
    pub state: ObservedRepoState,
    pub observed_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionImpact {
    pub source_id: MemoryId,
    pub items: Vec<DecisionDependent>,
    pub truncated: bool,
    pub next_after: Option<MemoryId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionDependent {
    pub id: MemoryId,
    pub events: Vec<DecisionEvent>,
    pub snoozed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DecisionEvent {
    pub event: DependencyEventKind,
    pub purged: bool,
    pub seq: u64,
    pub at: i64,
}
