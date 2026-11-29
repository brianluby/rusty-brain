//! Anchor observations (openspec `anchor-drift`): what a client found when
//! it compared a hashed file anchor with the working tree.
//!
//! Clients hash and verify; the daemon only stores and compares. An
//! observation is trusted for staleness only at the repository state it was
//! taken in, so each report carries the HEAD commit and worktree cleanliness.

use crate::anchor::is_content_hash;
use crate::{Error, MemoryAnchor, MemoryId, Result};
use serde::{Deserialize, Serialize};

/// Largest file a client hashes. Bigger files are anchored unhashed.
pub const ANCHOR_HASH_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Most observations accepted in one report.
pub const ANCHOR_OBSERVATION_BATCH_MAX: usize = 2_000;

/// SHA-256 of `bytes` in the canonical stored form (64 lowercase hex).
#[must_use]
pub fn content_hash(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Hash of a run of lines: the lines joined with `\n`, so the hash does not
/// depend on the file's line-ending style or on a trailing newline.
fn lines_hash(lines: &[&str]) -> String {
    content_hash(lines.join("\n").as_bytes())
}

/// Hash of the text at lines `start..=end` (1-based, inclusive) of `text`, or
/// `None` when the range does not exist in it.
#[must_use]
pub fn range_text_hash(text: &str, start: u32, end: u32) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let (start, end) = (start as usize, end as usize);
    if start == 0 || start > end || end > lines.len() {
        return None;
    }
    Some(lines_hash(&lines[start - 1..end]))
}

/// Whether a run of `line_count` consecutive lines hashing to `range_hash`
/// still appears anywhere in `text`: the anchored text survived, wherever it
/// moved to. Line numbers shift on almost every edit, so the position is
/// deliberately ignored.
#[must_use]
pub fn range_text_survives(text: &str, line_count: usize, range_hash: &str) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    line_count > 0
        && lines
            .windows(line_count)
            .any(|window| lines_hash(window) == range_hash)
}

/// Result of verifying one hashed file anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorStatus {
    /// The file hash matches, or the anchored range text still appears
    /// verbatim in the file.
    Unchanged,
    /// The content differs from what was hashed at capture.
    Changed,
    /// The file no longer exists.
    Missing,
}

impl AnchorStatus {
    /// Canonical db/display string (mirrors the serde rename).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            AnchorStatus::Unchanged => "unchanged",
            AnchorStatus::Changed => "changed",
            AnchorStatus::Missing => "missing",
        }
    }

    /// Parse the canonical string (store decode path).
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "unchanged" => Ok(AnchorStatus::Unchanged),
            "changed" => Ok(AnchorStatus::Changed),
            "missing" => Ok(AnchorStatus::Missing),
            other => Err(Error::InvalidArgument(format!(
                "unknown anchor status '{other}': expected unchanged, changed, or missing"
            ))),
        }
    }

    /// Whether this status means the memory's evidence drifted.
    #[must_use]
    pub fn is_drift(self) -> bool {
        !matches!(self, AnchorStatus::Unchanged)
    }
}

/// One verified anchor. The anchor is named by its memory, path and line
/// range, which is how it is stored; anchors carry no wire id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorObservation {
    pub memory_id: MemoryId,
    /// Normalized file path of the anchor.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    pub status: AnchorStatus,
    /// SHA-256 of the file as it is now. Absent only when `missing`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_hash: Option<String>,
    /// SHA-256 of the text now at the anchored line range, when the anchor
    /// is ranged and the range still exists in the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_range_hash: Option<String>,
}

impl AnchorObservation {
    /// Build the observation of `anchor` on `memory_id`.
    #[must_use]
    pub fn of(
        memory_id: MemoryId,
        anchor: &MemoryAnchor,
        status: AnchorStatus,
        current_hash: Option<String>,
        current_range_hash: Option<String>,
    ) -> Self {
        Self {
            memory_id,
            path: anchor.value.clone(),
            start_line: anchor.start_line,
            end_line: anchor.end_line,
            status,
            current_hash,
            current_range_hash,
        }
    }

    /// Fail-closed boundary validation.
    pub fn validate(&self) -> Result<()> {
        let invalid = |msg: &str| Error::InvalidArgument(msg.to_string());
        if self.path.trim().is_empty() {
            return Err(invalid("anchor observation path must not be empty"));
        }
        for hash in [&self.current_hash, &self.current_range_hash]
            .into_iter()
            .flatten()
        {
            if !is_content_hash(hash) {
                return Err(invalid(
                    "anchor observation hash must be 64 lowercase hex characters (SHA-256)",
                ));
            }
        }
        match (self.status, &self.current_hash) {
            (AnchorStatus::Missing, Some(_)) => {
                Err(invalid("a missing anchor cannot carry a current hash"))
            }
            (AnchorStatus::Unchanged | AnchorStatus::Changed, None) => Err(invalid(
                "an unchanged or changed anchor observation requires the current hash",
            )),
            _ => Ok(()),
        }
    }
}

/// Repository state an observation batch was taken in. Recall trusts an
/// observation for staleness only when this matches the current state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedRepoState {
    /// HEAD commit at verification time, when it could be resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    /// Whether the worktree was clean. `false` when unknown.
    #[serde(default)]
    pub worktree_clean: bool,
}

/// A hashed file anchor and the memory it belongs to, as handed to a
/// verifying client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HashedAnchor {
    pub memory_id: MemoryId,
    pub anchor: MemoryAnchor,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::AnchorKind;

    fn obs(status: AnchorStatus, hash: Option<&str>) -> AnchorObservation {
        let anchor = MemoryAnchor::new(AnchorKind::File, "src/a.rs").unwrap();
        AnchorObservation::of(
            MemoryId::new(),
            &anchor,
            status,
            hash.map(str::to_string),
            None,
        )
    }

    #[test]
    fn status_strings_round_trip_and_match_serde() {
        for status in [
            AnchorStatus::Unchanged,
            AnchorStatus::Changed,
            AnchorStatus::Missing,
        ] {
            assert_eq!(AnchorStatus::parse(status.as_str()).unwrap(), status);
            assert_eq!(
                serde_json::to_string(&status).unwrap(),
                format!("\"{}\"", status.as_str())
            );
        }
        assert!(AnchorStatus::parse("gone").is_err());
        assert!(AnchorStatus::Changed.is_drift() && AnchorStatus::Missing.is_drift());
        assert!(!AnchorStatus::Unchanged.is_drift());
    }

    #[test]
    fn range_hash_ignores_line_endings_and_finds_moved_text() {
        let original = "a\nb\nc\nd\n";
        let hash = range_text_hash(original, 2, 3).unwrap();
        assert_eq!(range_text_hash("a\r\nb\r\nc\r\nd", 2, 3).unwrap(), hash);
        assert!(
            range_text_hash(original, 4, 5).is_none(),
            "range past the end"
        );
        assert!(range_text_hash(original, 0, 1).is_none());
        // Two lines inserted above: the text moved but survives.
        assert!(range_text_survives("x\ny\na\nb\nc\nd\n", 2, &hash));
        // The anchored text itself was edited.
        assert!(!range_text_survives("a\nb\nC\nd\n", 2, &hash));
        assert!(!range_text_survives(original, 0, &hash));
        assert_eq!(content_hash(b"").len(), 64);
    }

    #[test]
    fn validation_ties_the_hash_to_the_status() {
        let hash = "a".repeat(64);
        obs(AnchorStatus::Unchanged, Some(&hash))
            .validate()
            .unwrap();
        obs(AnchorStatus::Changed, Some(&hash)).validate().unwrap();
        obs(AnchorStatus::Missing, None).validate().unwrap();
        assert!(obs(AnchorStatus::Changed, None).validate().is_err());
        assert!(obs(AnchorStatus::Missing, Some(&hash)).validate().is_err());
        assert!(obs(AnchorStatus::Changed, Some("ABC")).validate().is_err());
    }
}
