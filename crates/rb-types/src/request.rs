//! Idempotent-write request ids (openspec `idempotent-writes`).
//!
//! A caller may attach a request id to a remember. The store keeps a ledger
//! row per `(namespace, request id)` so a retry returns the first result
//! instead of writing a second memory.

use crate::{Error, MemoryId, Result};
use sha2::{Digest, Sha256};

/// Longest accepted request id, in bytes (the alphabet is ASCII).
pub const REQUEST_ID_MAX_LEN: usize = 64;

/// How long a request id is honored after its first use, in seconds. The
/// spec requires at least 30 days; rows older than this may be pruned.
pub const REQUEST_ID_RETENTION_SECS: i64 = 30 * 86_400;

/// Validate a caller-supplied request id: 1 to 64 characters from
/// `A-Z a-z 0-9 - _ . :`. Fail-closed; the message is caller guidance.
pub fn validate_request_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= REQUEST_ID_MAX_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'));
    if ok {
        Ok(())
    } else {
        Err(Error::InvalidArgument(format!(
            "request id must be 1 to {REQUEST_ID_MAX_LEN} characters from A-Z, a-z, 0-9, '-', '_', '.' and ':'"
        )))
    }
}

/// Derive a request id from stable identity parts, for callers that have no
/// natural id of their own (the session-end hook). The same parts always
/// give the same id; parts are length-prefixed so `["ab", "c"]` and
/// `["a", "bc"]` differ. The result is `d:` plus 32 hex characters.
pub fn derived_request_id(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    let mut id = String::from("d:");
    for byte in hasher.finalize().iter().take(16) {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

/// A validated request id plus the digest of the caller-supplied arguments
/// it was first used with. The digest detects reuse with different arguments
/// without the ledger storing a second copy of the content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestKey {
    pub id: String,
    pub args_digest: String,
}

impl RequestKey {
    /// Build a key from a request id and the canonical bytes of the
    /// caller-supplied arguments. Validates the id.
    pub fn new(id: String, canonical_args: &[u8]) -> Result<Self> {
        validate_request_id(&id)?;
        let digest = Sha256::digest(canonical_args);
        let mut args_digest = String::with_capacity(digest.len() * 2);
        for byte in digest {
            args_digest.push_str(&format!("{byte:02x}"));
        }
        Ok(Self { id, args_digest })
    }
}

/// What the ledger already knows about a request id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestRecord {
    pub memory_id: MemoryId,
    pub args_digest: String,
}

impl RequestRecord {
    /// Resolve a repeat of `key` against this record: the original memory id
    /// when the arguments match, `RequestIdReused` when they differ.
    pub fn replay(&self, key: &RequestKey) -> Result<MemoryId> {
        if self.args_digest == key.args_digest {
            Ok(self.memory_id.clone())
        } else {
            Err(Error::RequestIdReused {
                request_id: key.id.clone(),
                memory_id: Some(self.memory_id.clone()),
            })
        }
    }
}

/// Outcome of a keyed write, decided inside the store's write transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyedWrite {
    /// First use: the memory and its ledger row were stored.
    Stored,
    /// First use retained an existing protected hook memory.
    Collapsed(MemoryId),
    /// The id was already used with identical arguments; nothing was written.
    Replay(MemoryId),
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn accepts_the_documented_alphabet_and_length_bounds() {
        validate_request_id("sess-42:end").unwrap();
        validate_request_id("A.b_c-9").unwrap();
        validate_request_id(&"x".repeat(64)).unwrap();
    }

    #[test]
    fn rejects_empty_overlong_and_foreign_characters() {
        for bad in ["", "has space", "tab\t", "slash/", "é", &"x".repeat(65)] {
            assert!(
                matches!(validate_request_id(bad), Err(Error::InvalidArgument(_))),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn derived_ids_are_stable_valid_and_part_boundary_sensitive() {
        let a = derived_request_id(&["session-1", "session_end", "0"]);
        assert_eq!(a, derived_request_id(&["session-1", "session_end", "0"]));
        validate_request_id(&a).unwrap();
        assert_ne!(a, derived_request_id(&["session-1", "session_end", "1"]));
        assert_ne!(
            derived_request_id(&["ab", "c"]),
            derived_request_id(&["a", "bc"])
        );
    }

    #[test]
    fn digest_separates_different_arguments() {
        let a = RequestKey::new("r1".into(), b"one").unwrap();
        let b = RequestKey::new("r1".into(), b"two").unwrap();
        assert_ne!(a.args_digest, b.args_digest);
        assert_eq!(a.args_digest.len(), 64);
        let record = RequestRecord {
            memory_id: MemoryId::new(),
            args_digest: a.args_digest.clone(),
        };
        assert_eq!(record.replay(&a).unwrap(), record.memory_id);
        assert!(matches!(
            record.replay(&b),
            Err(Error::RequestIdReused { memory_id: Some(id), .. }) if id == record.memory_id
        ));
    }
}
