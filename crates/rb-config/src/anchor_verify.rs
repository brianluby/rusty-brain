//! Client-side anchor hashing and verification (openspec `anchor-drift`).
//!
//! The capture hooks and the CLI run inside the project, so they are the
//! ones that read project files: they hash a file anchor at capture and
//! later compare it with the working tree. The daemon never opens a project
//! file; it stores the hashes and the observations reported to it.

use crate::git_proc::run_git_bounded;
use rb_types::{
    content_hash, range_text_hash, range_text_survives, AnchorKind, AnchorObservation,
    AnchorStatus, MemoryAnchor, MemoryId, ObservedRepoState, RepoSnapshot, ANCHOR_HASH_MAX_BYTES,
};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Read HEAD and tracked changes in one successful, bounded git invocation.
/// Missing/unborn repositories and failed probes remain unknown, never dirty.
/// Untracked files are ignored (see [`RepoSnapshot::clean_worktree`]).
#[must_use]
pub fn repo_snapshot(cwd: &Path, timeout: Duration) -> Option<RepoSnapshot> {
    let status = run_git_bounded(
        cwd,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "--no-ahead-behind",
            "--untracked-files=no",
            "--ignore-submodules=untracked",
        ],
        timeout,
    )?;
    let mut head = None;
    let mut clean_worktree = true;
    // Only the OID needs UTF-8; tracked paths may contain arbitrary bytes.
    for line in status.split(|&byte| byte == b'\n') {
        if let Some(oid) = line.strip_prefix(b"# branch.oid ") {
            head = std::str::from_utf8(oid).ok();
        } else if !line.is_empty() && !line.starts_with(b"# ") {
            clean_worktree = false;
        }
    }
    let head = head?;
    if head.is_empty() || !head.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(RepoSnapshot {
        head: Some(head.to_string()),
        clean_worktree,
    })
}

/// The repository state to attach to a batch of observations. When the state
/// cannot be resolved the result is "no HEAD, not clean": such observations
/// still feed the review queue but are never trusted for recall staleness.
#[must_use]
pub fn observed_repo_state(cwd: &Path, timeout: Duration) -> ObservedRepoState {
    match repo_snapshot(cwd, timeout) {
        Some(snapshot) => ObservedRepoState {
            head_commit: snapshot.head,
            worktree_clean: snapshot.clean_worktree,
        },
        None => ObservedRepoState::default(),
    }
}

/// Largest `git ls-files` listing accepted (64 MiB). A larger one is treated
/// as unknown, never read in part.
const TRACKED_LIST_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// The non-symlink paths git tracks under the worktree `root`, relative to it.
/// `None` when git cannot say (no repository, a failed or timed-out call, a
/// listing over the size limit).
///
/// A repository state (HEAD plus a clean worktree) says nothing about files
/// git does not track. For symlinks (index mode 120000), git tracks the link
/// text, not the target bytes we hash. An observation may be labelled with a state
/// only when its file is in this set; see [`split_state_bound`].
#[must_use]
pub fn tracked_files(root: &Path, timeout: Duration) -> Option<std::collections::HashSet<String>> {
    let listing = crate::git_proc::run_git_bounded_with_output_limit(
        root,
        &["ls-files", "--stage", "-z"],
        timeout,
        Some(TRACKED_LIST_MAX_BYTES),
    )?;
    Some(
        listing
            .split(|&byte| byte == 0)
            .filter(|entry| !entry.starts_with(b"120000 "))
            .filter_map(|entry| std::str::from_utf8(entry).ok())
            .filter_map(|entry| entry.split_once('\t'))
            .map(|(_, path)| path.to_string())
            .collect(),
    )
}

/// Split `observations` into those a repository state covers (see
/// [`tracked_files`]) and the rest, which must be reported with no state. With no
/// tracked set (`None`) nothing is covered.
#[must_use]
pub fn split_state_bound(
    observations: Vec<AnchorObservation>,
    tracked: Option<&std::collections::HashSet<String>>,
) -> (Vec<AnchorObservation>, Vec<AnchorObservation>) {
    observations
        .into_iter()
        .partition(|observation| tracked.is_some_and(|set| set.contains(&observation.path)))
}

/// The directory anchor paths are relative to: the git worktree root when
/// `cwd` is inside one (anchors are repo-relative by convention), otherwise
/// `cwd` itself.
#[must_use]
pub fn project_root(cwd: &Path, timeout: Duration) -> PathBuf {
    run_git_bounded(cwd, &["rev-parse", "--show-toplevel"], timeout)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|text| PathBuf::from(text.trim_end_matches(['\n', '\r'])))
        .filter(|root| root.is_dir())
        .unwrap_or_else(|| cwd.to_path_buf())
}

/// Resolve an anchor path inside `root`. Returns `None` for anything that is
/// not a plain relative path staying inside the project: absolute paths,
/// `..` segments, and paths that leave `root` through a symlink.
fn resolve_in_root(root: &Path, relative: &str) -> Option<PathBuf> {
    let rel = Path::new(relative);
    if rel.as_os_str().is_empty()
        || !rel
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    Some(root.join(rel))
}

/// What reading an anchored file produced.
enum Read {
    Bytes(Vec<u8>),
    Missing,
    /// Unreadable, oversized, not a regular file, or outside the project.
    Unknown,
}

fn read_anchor_file(root: &Path, relative: &str) -> Read {
    let Some(path) = resolve_in_root(root, relative) else {
        return Read::Unknown;
    };
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Read::Missing,
        Err(_) => return Read::Unknown,
    };
    if !metadata.is_file() || metadata.len() > ANCHOR_HASH_MAX_BYTES {
        return Read::Unknown;
    }
    // A symlink may point outside the project; only hash what is really in it.
    match (path.canonicalize(), root.canonicalize()) {
        (Ok(real), Ok(real_root)) if real.starts_with(&real_root) => {}
        _ => return Read::Unknown,
    }
    match std::fs::read(&path) {
        Ok(bytes) if bytes.len() as u64 <= ANCHOR_HASH_MAX_BYTES => Read::Bytes(bytes),
        Ok(_) => Read::Unknown,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Read::Missing,
        Err(_) => Read::Unknown,
    }
}

fn range_hash_of(bytes: &[u8], anchor: &MemoryAnchor) -> Option<String> {
    let start = anchor.start_line?;
    let end = anchor.end_line.unwrap_or(start);
    range_text_hash(std::str::from_utf8(bytes).ok()?, start, end)
}

/// Stamp a file anchor with the hash of its file under `root` (and of its
/// line range, when it has one). Fail-open: a commit/symbol anchor, a file
/// that is missing, unreadable, outside the project or over 5 MB comes back
/// unhashed, never an error. An existing hash is replaced.
#[must_use]
pub fn hash_anchor(root: &Path, anchor: MemoryAnchor) -> MemoryAnchor {
    let mut anchor = anchor.without_hashes();
    if anchor.kind != AnchorKind::File {
        return anchor;
    }
    if let Read::Bytes(bytes) = read_anchor_file(root, &anchor.value) {
        anchor.range_hash = range_hash_of(&bytes, &anchor);
        anchor.file_hash = Some(content_hash(&bytes));
    }
    anchor
}

/// [`hash_anchor`] over a list.
#[must_use]
pub fn hash_anchors(root: &Path, anchors: Vec<MemoryAnchor>) -> Vec<MemoryAnchor> {
    anchors
        .into_iter()
        .map(|anchor| hash_anchor(root, anchor))
        .collect()
}

/// Compare a hashed file anchor with the working tree under `root`.
///
/// - `unchanged`: the file hash matches, or the anchored range text still
///   appears verbatim somewhere in the file.
/// - `changed`: the content differs.
/// - `missing`: the file no longer exists.
///
/// Returns `None` when there is nothing to say: the anchor is unhashed, or
/// the file cannot be read (permissions, oversized, outside the project).
/// An unknown must never be reported as drift.
#[must_use]
pub fn verify_anchor(
    root: &Path,
    memory_id: &MemoryId,
    anchor: &MemoryAnchor,
) -> Option<AnchorObservation> {
    if anchor.kind != AnchorKind::File {
        return None;
    }
    let stored = anchor.file_hash.as_deref()?;
    let bytes = match read_anchor_file(root, &anchor.value) {
        Read::Bytes(bytes) => bytes,
        Read::Missing => {
            return Some(AnchorObservation::of(
                memory_id.clone(),
                anchor,
                AnchorStatus::Missing,
                None,
                None,
            ))
        }
        Read::Unknown => return None,
    };
    let current = content_hash(&bytes);
    let current_range = range_hash_of(&bytes, anchor);
    // Cheapest answers first: the file is byte-identical, or the anchored
    // lines are exactly where they were. Only then search for moved text.
    let unchanged = current == stored
        || (anchor.range_hash.is_some() && current_range == anchor.range_hash)
        || match (&anchor.range_hash, anchor.start_line) {
            (Some(range_hash), Some(start)) => {
                let line_count = (anchor.end_line.unwrap_or(start) - start + 1) as usize;
                std::str::from_utf8(&bytes)
                    .is_ok_and(|text| range_text_survives(text, line_count, range_hash))
            }
            _ => false,
        };
    let status = if unchanged {
        AnchorStatus::Unchanged
    } else {
        AnchorStatus::Changed
    };
    Some(AnchorObservation::of(
        memory_id.clone(),
        anchor,
        status,
        Some(current),
        current_range,
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn file_anchor(spec: &str) -> MemoryAnchor {
        MemoryAnchor::parse_file_spec(spec).unwrap()
    }

    #[test]
    fn capture_hashes_a_readable_file_and_its_range() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/db.rs"), "one\ntwo\nthree\n").unwrap();

        let whole = hash_anchor(dir.path(), file_anchor("src/db.rs"));
        assert_eq!(whole.file_hash, Some(content_hash(b"one\ntwo\nthree\n")));
        assert!(whole.range_hash.is_none());
        whole.validate().unwrap();

        let ranged = hash_anchor(dir.path(), file_anchor("src/db.rs:2-3"));
        assert_eq!(ranged.file_hash, whole.file_hash);
        assert_eq!(ranged.range_hash, Some(content_hash(b"two\nthree")));
        ranged.validate().unwrap();

        // A range past the end keeps the file hash and drops the range hash.
        let past = hash_anchor(dir.path(), file_anchor("src/db.rs:9-12"));
        assert!(past.file_hash.is_some() && past.range_hash.is_none());
        past.validate().unwrap();
    }

    #[test]
    fn capture_and_verification_agree_at_the_file_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(dir.path().join("limit.bin")).unwrap();
        file.set_len(ANCHOR_HASH_MAX_BYTES).unwrap();
        let captured = hash_anchor(dir.path(), file_anchor("limit.bin"));
        assert!(captured.is_hashed(), "a file at the limit can be captured");

        let id = MemoryId::new();
        let observed = verify_anchor(dir.path(), &id, &captured).unwrap();
        assert_eq!(observed.status, AnchorStatus::Unchanged);

        file.set_len(ANCHOR_HASH_MAX_BYTES + 1).unwrap();
        assert!(
            verify_anchor(dir.path(), &id, &captured).is_none(),
            "a file over the limit has unknown status, not drift"
        );
        let recaptured = hash_anchor(dir.path(), captured);
        assert!(
            !recaptured.is_hashed(),
            "recapture must discard the old hash"
        );
    }

    #[test]
    fn capture_leaves_unhashable_anchors_unhashed() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.bin");
        let file = std::fs::File::create(&big).unwrap();
        file.set_len(20 * 1024 * 1024).unwrap();
        assert!(!hash_anchor(dir.path(), file_anchor("big.bin")).is_hashed());
        assert!(!hash_anchor(dir.path(), file_anchor("absent.rs")).is_hashed());
        assert!(!hash_anchor(dir.path(), file_anchor("../escape.rs")).is_hashed());
        assert!(!hash_anchor(dir.path(), file_anchor("/etc/hosts")).is_hashed());
        let commit = MemoryAnchor::new(AnchorKind::Commit, "abc123").unwrap();
        assert_eq!(hash_anchor(dir.path(), commit.clone()), commit);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_project_is_not_hashed() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "s").unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), dir.path().join("link")).unwrap();
        assert!(!hash_anchor(dir.path(), file_anchor("link")).is_hashed());
    }

    #[test]
    fn verification_reports_unchanged_changed_and_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.rs");
        std::fs::write(&path, "alpha\nbeta\n").unwrap();
        let anchor = hash_anchor(dir.path(), file_anchor("a.rs"));
        let id = MemoryId::new();

        let unchanged = verify_anchor(dir.path(), &id, &anchor).unwrap();
        assert_eq!(unchanged.status, AnchorStatus::Unchanged);
        assert_eq!(unchanged.current_hash, anchor.file_hash);
        unchanged.validate().unwrap();

        std::fs::write(&path, "alpha\nBETA\n").unwrap();
        let changed = verify_anchor(dir.path(), &id, &anchor).unwrap();
        assert_eq!(changed.status, AnchorStatus::Changed);
        assert_eq!(changed.current_hash, Some(content_hash(b"alpha\nBETA\n")));
        changed.validate().unwrap();

        std::fs::remove_file(&path).unwrap();
        let missing = verify_anchor(dir.path(), &id, &anchor).unwrap();
        assert_eq!(missing.status, AnchorStatus::Missing);
        assert!(missing.current_hash.is_none());
        missing.validate().unwrap();
    }

    #[test]
    fn a_ranged_anchor_survives_an_edit_elsewhere_but_not_to_its_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.rs");
        std::fs::write(&path, "head\nfn keep() {\n    1\n}\ntail\n").unwrap();
        let anchor = hash_anchor(dir.path(), file_anchor("a.rs:2-4"));
        let id = MemoryId::new();

        // Lines added above and below: the anchored text moved but survives.
        std::fs::write(&path, "new\nhead\nfn keep() {\n    1\n}\ntail\nmore\n").unwrap();
        let moved = verify_anchor(dir.path(), &id, &anchor).unwrap();
        assert_eq!(moved.status, AnchorStatus::Unchanged);
        assert_ne!(
            moved.current_hash, anchor.file_hash,
            "the file itself did change"
        );

        // The anchored text was edited.
        std::fs::write(&path, "head\nfn keep() {\n    2\n}\ntail\n").unwrap();
        let edited = verify_anchor(dir.path(), &id, &anchor).unwrap();
        assert_eq!(edited.status, AnchorStatus::Changed);
    }

    #[test]
    fn nothing_is_reported_for_unhashed_or_unreadable_anchors() {
        let dir = tempfile::tempdir().unwrap();
        let id = MemoryId::new();
        assert!(verify_anchor(dir.path(), &id, &file_anchor("a.rs")).is_none());
        let mut escaping = file_anchor("../a.rs");
        escaping.file_hash = Some("a".repeat(64));
        assert!(verify_anchor(dir.path(), &id, &escaping).is_none());
    }

    #[test]
    fn repo_state_is_unknown_outside_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        let state = observed_repo_state(dir.path(), Duration::from_secs(2));
        assert_eq!(state, ObservedRepoState::default());
        assert!(!state.worktree_clean, "unknown is never reported as clean");
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// PR #119 review: the repository state does not cover untracked or
    /// ignored files, so their observations must not be labelled with it.
    #[test]
    fn only_tracked_files_are_covered_by_the_repository_state() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/tracked.rs"), "tracked\n").unwrap();
        std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        git(root, &["init"]);
        git(root, &["add", "src/tracked.rs", ".gitignore"]);
        git(root, &["commit", "-m", "initial"]);
        std::fs::write(root.join("untracked.rs"), "untracked\n").unwrap();
        std::fs::write(root.join("ignored.txt"), "ignored\n").unwrap();
        let timeout = Duration::from_secs(10);

        let tracked = tracked_files(root, timeout).expect("a repository");
        assert!(tracked.contains("src/tracked.rs"));
        assert!(!tracked.contains("untracked.rs") && !tracked.contains("ignored.txt"));

        // The premise of the finding: editing an untracked or ignored file
        // leaves the snapshot exactly as it was.
        let before = repo_snapshot(root, timeout).unwrap();
        assert!(before.clean_worktree);
        std::fs::write(root.join("untracked.rs"), "edited\n").unwrap();
        std::fs::write(root.join("ignored.txt"), "edited\n").unwrap();
        assert_eq!(repo_snapshot(root, timeout).unwrap(), before);

        let id = MemoryId::new();
        let observations: Vec<AnchorObservation> =
            ["src/tracked.rs", "untracked.rs", "ignored.txt"]
                .into_iter()
                .map(|path| {
                    AnchorObservation::of(
                        id.clone(),
                        &file_anchor(path),
                        AnchorStatus::Unchanged,
                        Some(content_hash(b"x")),
                        None,
                    )
                })
                .collect();
        let paths = |list: &[AnchorObservation]| -> Vec<String> {
            list.iter().map(|o| o.path.clone()).collect()
        };
        let (bound, unbound) = split_state_bound(observations.clone(), Some(&tracked));
        assert_eq!(paths(&bound), ["src/tracked.rs"]);
        assert_eq!(paths(&unbound), ["untracked.rs", "ignored.txt"]);
        // When git cannot say what is tracked, nothing is covered.
        let (bound, unbound) = split_state_bound(observations, None);
        assert!(bound.is_empty());
        assert_eq!(unbound.len(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn tracked_symlink_drift_is_reported_without_repository_state() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let target = root.join("ignored.txt");
        std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(root.join("with\ttab"), "tracked\n").unwrap();
        std::fs::write(&target, "before\n").unwrap();
        std::os::unix::fs::symlink("ignored.txt", root.join("link")).unwrap();
        git(root, &["init"]);
        git(root, &["add", ".gitignore", "with\ttab", "link"]);
        git(root, &["commit", "-m", "initial"]);
        let timeout = Duration::from_secs(10);
        let before = repo_snapshot(root, timeout).unwrap();
        assert!(before.clean_worktree);
        let anchor = hash_anchor(root, file_anchor("link"));
        assert_eq!(anchor.file_hash, Some(content_hash(b"before\n")));

        std::fs::write(&target, "after\n").unwrap();
        assert_eq!(repo_snapshot(root, timeout).unwrap(), before);
        let tracked = tracked_files(root, timeout).unwrap();
        assert!(tracked.contains("with\ttab"));
        assert!(!tracked.contains("link"));

        let id = MemoryId::new();
        let changed = verify_anchor(root, &id, &anchor).unwrap();
        assert_eq!(changed.status, AnchorStatus::Changed);
        std::fs::remove_file(target).unwrap();
        let missing = verify_anchor(root, &id, &anchor).unwrap();
        assert_eq!(missing.status, AnchorStatus::Missing);
        let (bound, unbound) = split_state_bound(vec![changed, missing], Some(&tracked));
        assert!(bound.is_empty());
        assert_eq!(unbound.len(), 2);
    }

    #[test]
    fn tracked_files_are_unknown_outside_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        assert!(tracked_files(dir.path(), Duration::from_secs(10)).is_none());
    }
}
