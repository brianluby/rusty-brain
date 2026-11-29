//! Injection-time anchor verification (openspec `anchor-drift`, design D13).
//!
//! Just before memories are injected, the hook compares their hashed file
//! anchors with the working tree so the `[stale]` label on what the agent
//! reads is right at the moment of use. The check has a hard time budget and
//! is all-or-nothing: on overrun or any failure the injection goes out with
//! the daemon's own staleness verdict, on time.

use rb_types::{AnchorObservation, HashedAnchor, MemoryId};
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

/// Time allowed for the whole check: fetching the anchors of stable context
/// entries from the daemon, the worktree-root lookup and the file hashing.
/// Measured on this repository at a 95th percentile well under the cap; see
/// `injection_verification_stays_within_its_budget_on_this_repository`.
pub const INJECTION_VERIFY_BUDGET: Duration = Duration::from_millis(100);

/// What the check established.
#[derive(Debug, Default)]
pub struct InjectionCheck {
    /// Per memory: `true` when one of its hashed anchors is changed or
    /// missing, `false` when every one of them was read and is unchanged.
    /// A memory with an unreadable anchor and no drift has no entry: the
    /// daemon's verdict stands.
    pub verdicts: HashMap<MemoryId, bool>,
    /// One observation per anchor that could be read, to report.
    pub observations: Vec<AnchorObservation>,
}

/// The hashed file anchors carried by recalled memories.
pub fn targets_of(results: &[rb_types::SearchResult]) -> Vec<HashedAnchor> {
    results
        .iter()
        .flat_map(|result| {
            result
                .memory
                .anchors
                .iter()
                .filter(|anchor| anchor.is_hashed())
                .map(|anchor| HashedAnchor {
                    memory_id: result.memory.id.clone(),
                    anchor: anchor.clone(),
                })
        })
        .collect()
}

/// Verify `targets` against the project at `cwd` within `budget`. `None`
/// means "no answer in time": the caller keeps the daemon's verdicts and
/// reports nothing. An empty target list costs nothing.
pub async fn check(
    cwd: &Path,
    targets: Vec<HashedAnchor>,
    budget: Duration,
) -> Option<InjectionCheck> {
    if targets.is_empty() {
        return Some(InjectionCheck::default());
    }
    if budget.is_zero() {
        return None;
    }
    let cwd = cwd.to_path_buf();
    let work = tokio::task::spawn_blocking(move || check_blocking(&cwd, &targets, budget));
    tokio::time::timeout(budget, work).await.ok()?.ok()?
}

fn check_blocking(
    cwd: &Path,
    targets: &[HashedAnchor],
    budget: Duration,
) -> Option<InjectionCheck> {
    let started = Instant::now();
    let root = rb_config::anchor_verify::project_root(cwd, budget);
    // Per memory: (hashed anchors, anchors read, any drift).
    let mut tally: HashMap<MemoryId, (usize, usize, bool)> = HashMap::new();
    let mut observations = Vec::new();
    for target in targets {
        if started.elapsed() >= budget {
            return None;
        }
        let entry = tally.entry(target.memory_id.clone()).or_default();
        entry.0 += 1;
        if let Some(observation) =
            rb_config::anchor_verify::verify_anchor(&root, &target.memory_id, &target.anchor)
        {
            entry.1 += 1;
            entry.2 |= observation.status.is_drift();
            observations.push(observation);
        }
    }
    let verdicts = tally
        .into_iter()
        .filter_map(|(id, (hashed, read, drift))| {
            if drift {
                Some((id, true))
            } else if read == hashed {
                Some((id, false))
            } else {
                None
            }
        })
        .collect();
    Some(InjectionCheck {
        verdicts,
        observations,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use rb_types::{AnchorStatus, MemoryAnchor};

    fn target(root: &Path, id: &MemoryId, name: &str) -> HashedAnchor {
        HashedAnchor {
            memory_id: id.clone(),
            anchor: rb_config::anchor_verify::hash_anchor(
                root,
                MemoryAnchor::parse_file_spec(name).unwrap(),
            ),
        }
    }

    #[tokio::test]
    async fn verdicts_follow_the_working_tree() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["same.rs", "edited.rs", "other.rs"] {
            std::fs::write(dir.path().join(name), "a\n").unwrap();
        }
        let (current, drifted, unknown) = (MemoryId::new(), MemoryId::new(), MemoryId::new());
        let mut unreadable = target(dir.path(), &unknown, "other.rs");
        unreadable.anchor.value = "../outside.rs".into();
        let targets = vec![
            target(dir.path(), &current, "same.rs"),
            target(dir.path(), &drifted, "same.rs"),
            target(dir.path(), &drifted, "edited.rs"),
            target(dir.path(), &unknown, "other.rs"),
            unreadable,
        ];
        std::fs::write(dir.path().join("edited.rs"), "b\n").unwrap();

        let check = check(dir.path(), targets, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(check.verdicts.get(&current), Some(&false));
        assert_eq!(check.verdicts.get(&drifted), Some(&true));
        assert_eq!(
            check.verdicts.get(&unknown),
            None,
            "an unreadable anchor leaves the daemon's verdict in place"
        );
        assert_eq!(check.observations.len(), 4);
        assert_eq!(
            check
                .observations
                .iter()
                .filter(|o| o.status == AnchorStatus::Changed)
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn an_overrun_gives_no_answer_and_no_targets_cost_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "a\n").unwrap();
        let id = MemoryId::new();
        let targets = vec![target(dir.path(), &id, "a.rs")];
        assert!(check(dir.path(), targets, Duration::ZERO).await.is_none());
        let empty = check(dir.path(), Vec::new(), Duration::ZERO).await.unwrap();
        assert!(empty.verdicts.is_empty() && empty.observations.is_empty());
    }

    /// Measurement for the 100 ms cap (openspec task 2.9). Run with
    /// `cargo test -p rb-hooks --release injection_verification_timing -- --ignored --nocapture`.
    ///
    /// The set is deliberately heavier than a real injection: 15 memories
    /// (10 stable context entries plus 5 recalled hits), 3 hashed anchors
    /// each, over the 45 LARGEST Rust source files in this repository. Every
    /// run pays the full path: one git call for the worktree root, then a
    /// read and SHA-256 of every file.
    #[tokio::test]
    #[ignore = "timing measurement; run explicitly in release mode"]
    async fn injection_verification_timing_on_this_repository() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .to_path_buf();
        let mut files = Vec::new();
        let mut stack = vec![repo.join("crates")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n != "target") {
                        stack.push(path);
                    }
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files.push((entry.metadata().unwrap().len(), path));
                }
            }
        }
        files.sort_by_key(|file| std::cmp::Reverse(file.0));
        files.truncate(45);
        let bytes: u64 = files.iter().map(|(len, _)| len).sum();
        let ids: Vec<MemoryId> = (0..15).map(|_| MemoryId::new()).collect();
        let targets: Vec<HashedAnchor> = files
            .iter()
            .enumerate()
            .map(|(i, (_, path))| {
                let relative = path
                    .strip_prefix(&repo)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                target(&repo, &ids[i % ids.len()], &relative)
            })
            .collect();
        assert!(targets.iter().all(|t| t.anchor.is_hashed()));

        // Run from a subdirectory so the worktree-root lookup does real work.
        let cwd = repo.join("crates");
        let mut samples = Vec::new();
        for _ in 0..60 {
            let started = Instant::now();
            let result = check(&cwd, targets.clone(), Duration::from_secs(10)).await;
            samples.push(started.elapsed());
            assert_eq!(result.unwrap().observations.len(), targets.len());
        }
        samples.sort();
        let at = |q: f64| samples[((samples.len() as f64 * q) as usize).min(samples.len() - 1)];
        println!(
            "injection verification: {} anchors, {} KiB, p50 {:?}, p95 {:?}, max {:?}",
            targets.len(),
            bytes / 1024,
            at(0.50),
            at(0.95),
            samples[samples.len() - 1]
        );
        assert!(
            at(0.95) < INJECTION_VERIFY_BUDGET,
            "p95 {:?} exceeds the {:?} cap",
            at(0.95),
            INJECTION_VERIFY_BUDGET
        );
    }
}
