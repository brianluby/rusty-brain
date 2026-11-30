//! State-bound staleness (Vikunja #63): recall-time evaluation of whether a
//! memory's code-anchor evidence still describes the CURRENT repository
//! state, so anchor- or commit-bound evidence is never silently reused after
//! HEAD or the worktree moves past it.
//!
//! # What can be claimed, and by what
//!
//! Two kinds of evidence bind a memory to a repository state. A content-hashed
//! file anchor that a client has verified at the CURRENT state decides
//! staleness by itself (openspec `anchor-drift`, see [`staleness_reason`]):
//! the memory is stale exactly when a hashed file changed or went missing,
//! whatever unrelated commits did. Without such verification the commit rule
//! below applies.
//!
//! COMMIT-bound memories are state-bound: a typed `commit` anchor
//! (migration 009) pins the memory's evidence to one repository state. Such a
//! memory is CURRENT exactly when the resolvable HEAD equals the anchored
//! commit AND the worktree is clean; if HEAD has moved past the anchored
//! commit, or tracked files carry uncommitted changes, the current state
//! differs from the evidence state and the result is STALE.
//!
//! Unhashed file anchors and symbol anchors alone bind a memory to a PATH, not a state — there is
//! no write-time snapshot to compare against, so staleness is unsubstantiable
//! for them. Claiming it anyway (e.g. flagging every memory anchored to a
//! dirty file) would mark fresh uncommitted session summaries stale on birth
//! and flip them back to current the moment the file is committed without the
//! memory ever being re-verified — a false claim in both directions, so it is
//! deliberately not made.
//!
//! Honesty cuts both ways: when no repository state is resolvable (no git, or
//! the daemon does not sit inside a repository), NOTHING is marked stale — a
//! staleness claim requires substantiation just like a trust-class claim.
//!
//! # Where the state comes from
//!
//! The engine takes the snapshot through a provider seam
//! (`rb_engine::RepoStateProvider`); the daemon wires a git-backed provider
//! over its own working directory, and tests inject fixed snapshots. The
//! snapshot is advisory metadata on the RESULT row (like `contested`), never
//! a mutation of the stored memory.

/// A resolved repository state at recall time.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RepoSnapshot {
    /// The current HEAD commit SHA as printed by `git rev-parse HEAD`, or
    /// `None` when HEAD is unresolvable (not a repository / git failed).
    pub head: Option<String>,
    /// Whether the worktree is clean of tracked modifications (staged or
    /// unstaged). Untracked files are deliberately ignored: they do not
    /// change the tracked state the anchored commit describes, and counting
    /// them would let untracked artifacts (build output, a database living
    /// inside the repo) poison every staleness verdict.
    pub clean_worktree: bool,
}

impl RepoSnapshot {
    /// A snapshot of a repository at `head` with a clean worktree — the state
    /// a commit-bound memory must find to be current (tests).
    #[must_use]
    pub fn at(head: &str) -> Self {
        Self {
            head: Some(head.to_string()),
            clean_worktree: true,
        }
    }
}

/// Whether a memory carrying exactly `anchors` is STALE against `snapshot`
/// (Vikunja #63). `None` snapshot (state unresolvable) or a memory with no
/// commit anchor (no state binding) is never stale — see the module docs for
/// why an unsubstantiated claim is not made. The SHA comparison ignores
/// ASCII case (users paste uppercase hex) and surrounding whitespace, mirroring
/// [`crate::normalize_anchor_value`].
#[must_use]
pub fn evaluate_staleness(
    anchors: &[crate::MemoryAnchor],
    snapshot: Option<&RepoSnapshot>,
) -> bool {
    let Some(snapshot) = snapshot else {
        return false;
    };
    let Some(head) = snapshot.head.as_deref() else {
        return false;
    };
    let head = head.trim();
    let commit_bound = anchors.iter().any(|a| a.kind == crate::AnchorKind::Commit);
    if !commit_bound {
        return false;
    }
    // Current only when EVERY bound commit IS the head and the worktree
    // matches it. Two different commit anchors can never both equal head,
    // so a multi-commit memory is stale the moment head resolves — correct:
    // its evidence spans states, and only one of them can be now.
    let on_head = anchors
        .iter()
        .filter(|a| a.kind == crate::AnchorKind::Commit)
        .all(|a| a.value.trim().eq_ignore_ascii_case(head));
    !(on_head && snapshot.clean_worktree)
}

/// Why a memory is reported stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaleReason {
    /// The commit rule: HEAD moved past the anchored commit, or the worktree
    /// is dirty.
    RepoStateChanged,
    /// A content-hashed file anchor was observed changed or missing at the
    /// current repository state.
    AnchorChanged,
}

impl StaleReason {
    /// Stable string form (mirrors the serde rename).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            StaleReason::RepoStateChanged => "repo_state_changed",
            StaleReason::AnchorChanged => "anchor_changed",
        }
    }
}

/// Whether and why a memory carrying `anchors` is stale against `snapshot`,
/// given the latest stored `observations` of its hashed file anchors.
///
/// The observations decide when they cover EVERY hashed anchor of the memory
/// and each was taken at the snapshot's HEAD with a clean worktree, and the
/// worktree is still clean now: stale if any anchor is changed or missing,
/// otherwise current, even when HEAD has moved past a commit anchor. An
/// observation from any other state proves nothing about this one, so in
/// every other case the commit rule ([`evaluate_staleness`]) applies.
#[must_use]
pub fn staleness_reason(
    anchors: &[crate::MemoryAnchor],
    observations: &[crate::RecordedObservation],
    snapshot: Option<&RepoSnapshot>,
) -> Option<StaleReason> {
    if let Some(verdict) = verified_anchor_verdict(anchors, observations, snapshot) {
        return verdict.then_some(StaleReason::AnchorChanged);
    }
    evaluate_staleness(anchors, snapshot).then_some(StaleReason::RepoStateChanged)
}

/// `Some(drifted)` when the observations are trusted for `snapshot` (see
/// [`staleness_reason`]); `None` when the commit rule must decide.
fn verified_anchor_verdict(
    anchors: &[crate::MemoryAnchor],
    observations: &[crate::RecordedObservation],
    snapshot: Option<&RepoSnapshot>,
) -> Option<bool> {
    let snapshot = snapshot?;
    let head = snapshot.head.as_deref()?.trim();
    if !snapshot.clean_worktree {
        return None;
    }
    let mut hashed = anchors.iter().filter(|a| a.is_hashed()).peekable();
    hashed.peek()?;
    let mut drifted = false;
    for anchor in hashed {
        let recorded = observations.iter().find(|o| {
            o.observation.path == anchor.value
                && o.observation.start_line == anchor.start_line
                && o.observation.end_line == anchor.end_line
        })?;
        let at_this_state = recorded.state.worktree_clean
            && recorded
                .state
                .head_commit
                .as_deref()
                .is_some_and(|observed| observed.trim().eq_ignore_ascii_case(head));
        if !at_this_state {
            return None;
        }
        drifted |= recorded.observation.status != crate::AnchorStatus::Unchanged;
    }
    Some(drifted)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::{AnchorKind, MemoryAnchor};

    fn commit(sha: &str) -> MemoryAnchor {
        MemoryAnchor::new(AnchorKind::Commit, sha).unwrap()
    }

    fn file(path: &str) -> MemoryAnchor {
        MemoryAnchor::new(AnchorKind::File, path).unwrap()
    }

    #[test]
    fn no_snapshot_never_stale() {
        assert!(!evaluate_staleness(&[commit("abc")], None));
    }

    #[test]
    fn unresolvable_head_never_stale() {
        let snapshot = RepoSnapshot {
            head: None,
            clean_worktree: true,
        };
        assert!(!evaluate_staleness(&[commit("abc")], Some(&snapshot)));
    }

    #[test]
    fn anchored_commit_at_clean_head_is_current() {
        let snapshot = RepoSnapshot::at("abc123");
        assert!(!evaluate_staleness(&[commit("abc123")], Some(&snapshot)));
        // Case and padding tolerate pasted hex.
        assert!(!evaluate_staleness(&[commit("  ABC123 ")], Some(&snapshot)));
        // Extra non-commit anchors do not unbind the state check.
        assert!(!evaluate_staleness(
            &[commit("abc123"), file("src/lib.rs")],
            Some(&snapshot)
        ));
    }

    #[test]
    fn moved_head_is_stale() {
        let snapshot = RepoSnapshot::at("def456");
        assert!(evaluate_staleness(&[commit("abc123")], Some(&snapshot)));
    }

    #[test]
    fn dirty_worktree_is_stale_even_on_matching_head() {
        let snapshot = RepoSnapshot {
            head: Some("abc123".to_string()),
            clean_worktree: false,
        };
        assert!(evaluate_staleness(&[commit("abc123")], Some(&snapshot)));
    }

    #[test]
    fn conflicting_commit_anchors_are_stale_when_head_resolves() {
        // Two distinct commits cannot both be HEAD: the evidence spans
        // states and only one can be current.
        let snapshot = RepoSnapshot::at("abc123");
        assert!(evaluate_staleness(
            &[commit("abc123"), commit("def456")],
            Some(&snapshot)
        ));
    }

    #[test]
    fn file_or_symbol_anchors_alone_are_not_state_bound() {
        let snapshot = RepoSnapshot {
            head: Some("abc123".to_string()),
            clean_worktree: false,
        };
        assert!(!evaluate_staleness(&[file("src/lib.rs")], Some(&snapshot)));
        assert!(!evaluate_staleness(&[], Some(&snapshot)));
        let symbol = MemoryAnchor::new(AnchorKind::Symbol, "Foo::bar").unwrap();
        assert!(!evaluate_staleness(&[symbol], Some(&snapshot)));
    }

    fn hashed(path: &str) -> MemoryAnchor {
        let mut anchor = file(path);
        anchor.file_hash = Some("a".repeat(64));
        anchor
    }

    fn observed(
        anchor: &MemoryAnchor,
        status: crate::AnchorStatus,
        head: &str,
        clean: bool,
    ) -> crate::RecordedObservation {
        let current = (status != crate::AnchorStatus::Missing).then(|| "b".repeat(64));
        crate::RecordedObservation {
            observation: crate::AnchorObservation::of(
                crate::MemoryId::new(),
                anchor,
                status,
                current,
                None,
            ),
            state: crate::ObservedRepoState {
                head_commit: Some(head.to_string()),
                worktree_clean: clean,
            },
        }
    }

    #[test]
    fn unrelated_commit_does_not_mark_a_verified_memory_stale() {
        // HEAD moved past the commit anchor, but every hashed file was
        // observed unchanged at the new HEAD.
        let a = hashed("src/db.rs");
        let b = hashed("src/api.rs");
        let anchors = [commit("abc123"), a.clone(), b.clone()];
        let snapshot = RepoSnapshot::at("def456");
        let observations = [
            observed(&a, crate::AnchorStatus::Unchanged, "def456", true),
            observed(&b, crate::AnchorStatus::Unchanged, "DEF456 ", true),
        ];
        assert_eq!(
            staleness_reason(&anchors, &observations, Some(&snapshot)),
            None
        );
        // The commit rule alone would have said stale.
        assert!(evaluate_staleness(&anchors, Some(&snapshot)));
    }

    #[test]
    fn changed_or_missing_file_marks_the_memory_stale_as_anchor_changed() {
        let a = hashed("src/db.rs");
        let b = hashed("src/api.rs");
        let snapshot = RepoSnapshot::at("def456");
        for status in [crate::AnchorStatus::Changed, crate::AnchorStatus::Missing] {
            let observations = [
                observed(&a, crate::AnchorStatus::Unchanged, "def456", true),
                observed(&b, status, "def456", true),
            ];
            // With and without a commit anchor: the file evidence decides.
            for anchors in [
                vec![a.clone(), b.clone()],
                vec![commit("def456"), a.clone(), b.clone()],
            ] {
                assert_eq!(
                    staleness_reason(&anchors, &observations, Some(&snapshot)),
                    Some(StaleReason::AnchorChanged),
                    "{status:?}"
                );
            }
        }
    }

    #[test]
    fn outdated_or_incomplete_observations_fall_back_to_the_commit_rule() {
        let a = hashed("src/db.rs");
        let b = hashed("src/api.rs");
        let anchors = [commit("abc123"), a.clone(), b.clone()];
        let snapshot = RepoSnapshot::at("def456");
        let changed_earlier = [
            observed(&a, crate::AnchorStatus::Changed, "abc123", true),
            observed(&b, crate::AnchorStatus::Unchanged, "def456", true),
        ];
        let taken_dirty = [
            observed(&a, crate::AnchorStatus::Unchanged, "def456", false),
            observed(&b, crate::AnchorStatus::Unchanged, "def456", true),
        ];
        let one_missing = [observed(&a, crate::AnchorStatus::Unchanged, "def456", true)];
        for observations in [
            &changed_earlier[..],
            &taken_dirty[..],
            &one_missing[..],
            &[],
        ] {
            assert_eq!(
                staleness_reason(&anchors, observations, Some(&snapshot)),
                Some(StaleReason::RepoStateChanged)
            );
            // No commit anchor: nothing substantiates a claim either way.
            assert_eq!(
                staleness_reason(&anchors[1..], observations, Some(&snapshot)),
                None
            );
        }
    }

    #[test]
    fn a_dirty_worktree_now_distrusts_clean_observations() {
        let a = hashed("src/db.rs");
        let anchors = [commit("def456"), a.clone()];
        let dirty = RepoSnapshot {
            head: Some("def456".to_string()),
            clean_worktree: false,
        };
        let observations = [observed(&a, crate::AnchorStatus::Unchanged, "def456", true)];
        assert_eq!(
            staleness_reason(&anchors, &observations, Some(&dirty)),
            Some(StaleReason::RepoStateChanged)
        );
    }

    #[test]
    fn unhashed_memories_and_unresolved_state_keep_the_commit_rule() {
        let snapshot = RepoSnapshot::at("def456");
        assert_eq!(
            staleness_reason(&[commit("abc123"), file("src/a.rs")], &[], Some(&snapshot)),
            Some(StaleReason::RepoStateChanged)
        );
        assert_eq!(
            staleness_reason(&[commit("def456")], &[], Some(&snapshot)),
            None
        );
        let a = hashed("src/db.rs");
        let observations = [observed(&a, crate::AnchorStatus::Changed, "def456", true)];
        assert_eq!(staleness_reason(&[a], &observations, None), None);
    }
}
