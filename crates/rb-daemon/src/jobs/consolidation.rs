//! Consolidation job: collapse proven-equivalent near-neighbors into one
//! deterministically-chosen survivor. Similarity alone never retires a fact.
//! Bounded, idempotent, and namespace-isolated (see `run`).

use crate::jobs::ConsolidationConfig;
use crate::jobs::JobSummary;
use crate::StoreHandle;
// `StoreHandle::get` (the survivor re-read on a guard miss) is a
// `MemoryBackend` trait method.
use rb_engine::MemoryBackend as _;
use rb_types::{MemoryId, Result};
use std::collections::HashSet;

/// The consolidation scan row, re-exported from the store so the daemon read
/// helper and the job share exactly one type.
pub use rb_store::ConsolidationCandidate as Candidate;

/// Choose the survivor of a duplicate cluster deterministically.
///
/// Order of preference (each later key only breaks ties of all earlier keys):
/// 1. human-curated rows,
/// 2. choice holders,
/// 3. highest `importance`,
/// 4. newest `created_at`,
/// 5. lexicographically-smallest id string (total, stable final tiebreak).
///
/// Returns the chosen id. `candidates` must be non-empty; an empty slice is a
/// caller bug and yields `None` so the caller can skip the cluster rather than
/// panic.
pub fn pick_survivor(candidates: &[Candidate]) -> Option<MemoryId> {
    candidates
        .iter()
        .max_by(|a, b| {
            a.human_curated
                .cmp(&b.human_curated)
                .then_with(|| a.choice_key.is_some().cmp(&b.choice_key.is_some()))
                .then_with(|| a.importance.cmp(&b.importance))
                .then_with(|| a.created_at.cmp(&b.created_at))
                // For the FINAL tiebreak we want the SMALLEST id to win. `max_by`
                // returns the greatest element, so invert the id comparison:
                // a "greater" element here is the one with the smaller id.
                .then_with(|| b.id.to_string().cmp(&a.id.to_string()))
        })
        .map(|m| m.id.clone())
}

/// Run ONE bounded, idempotent, namespace-isolated consolidation pass.
///
/// Consider only the globally oldest batch and its bounded, same-namespace
/// neighbors. A successful fold gives the survivor a predecessor, so it must
/// not absorb a second member. Unchanged data beyond the window can remain
/// undiscovered even after repeated passes.
pub async fn run(store: &StoreHandle, config: &ConsolidationConfig) -> Result<JobSummary> {
    let candidates = store
        .candidates_for_consolidation(config.batch_limit)
        .await?;
    consolidate_candidates(store, config, candidates).await
}

async fn consolidate_candidates(
    store: &StoreHandle,
    config: &ConsolidationConfig,
    candidates: Vec<Candidate>,
) -> Result<JobSummary> {
    let mut summary = JobSummary::default();
    let mut consumed: HashSet<String> = HashSet::new();

    for cand in &candidates {
        summary.scanned += 1;

        // Already absorbed into an earlier cluster this pass: skip silently.
        if consumed.contains(&cand.id.to_string()) {
            continue;
        }

        // The store requires exact authored fields and compatible safety metadata,
        // not merely cosine similarity. The write rechecks this under its lock.
        // `limit` is the batch budget — a cluster cannot exceed the scan size.
        let dups = store
            .equivalent_duplicates(
                cand.namespace.clone(),
                cand.id.clone(),
                config.similarity_threshold,
                config.batch_limit,
                rb_store::DuplicateIntent::Consolidation,
            )
            .await?;

        // Drop any dup already consumed this pass (it belongs to an earlier
        // cluster); also drop the anchor if it somehow appears.
        let mut cluster = vec![cand.clone()];
        cluster.extend(
            dups.into_iter()
                .filter(|(dup_id, _)| dup_id != &cand.id && !consumed.contains(&dup_id.to_string()))
                .filter_map(|(dup_id, _)| candidates.iter().find(|c| c.id == dup_id).cloned()),
        );
        if cluster.len() == 1 {
            summary.skipped += 1;
            continue;
        }

        let Some(mut survivor_id) = pick_survivor(&cluster) else {
            // Cluster is non-empty here, so this is unreachable in practice; skip
            // defensively rather than panic.
            summary.skipped += 1;
            continue;
        };

        // Try eligible members until one commits or the survivor goes stale.
        let mut survivor_stale = false;
        for member in &cluster {
            if member.id == survivor_id {
                continue;
            }
            // Two protected neighbors can both match an unprotected anchor,
            // but neither may be retired into the other.
            if member.choice_key.is_some() || member.human_curated {
                summary.skipped += 1;
                continue;
            }
            match supersede_member(
                store,
                &cand.namespace,
                &member.id,
                &survivor_id,
                config.similarity_threshold,
            )
            .await?
            {
                MemberOutcome::Changed(receipt) => {
                    summary.changed += 1;
                    consumed.insert(receipt.archived.to_string());
                    survivor_id = receipt.survivor;
                    break;
                }
                MemberOutcome::Preserved => {
                    summary.skipped += 1;
                }
                // The member was resolved by a concurrent writer: skip it and
                // keep absorbing the rest — the survivor is still valid.
                MemberOutcome::LostRace => {
                    summary.skipped += 1;
                    consumed.insert(member.id.to_string());
                }
                // The GROUP's target is dead (resolved or purged mid-pass):
                // abandon the cluster. Unmerged members (and the anchor) stay
                // UN-consumed so a later anchor in this pass — or the next
                // scheduled pass — re-clusters them around a fresh survivor
                // if the window permits. Distinct warn-level,
                // structured observability (#501 follow-up): a dead survivor
                // is rarer and more surprising than a member race.
                MemberOutcome::StaleSurvivor => {
                    summary.skipped += 1;
                    survivor_stale = true;
                    tracing::warn!(
                        event = "consolidation_stale_survivor",
                        survivor = %survivor_id,
                        member = %member.id,
                        namespace = %cand.namespace.as_db_string(),
                        cluster_size = cluster.len(),
                        "cluster survivor was resolved mid-pass; abandoning the cluster \
                         so its members re-cluster around a fresh survivor"
                    );
                    break;
                }
            }
        }
        // The survivor is always consumed: either it absorbed the cluster, or
        // it is a dead target that must not anchor a later cluster this pass.
        consumed.insert(survivor_id.to_string());
        if !survivor_stale {
            // The anchor is consumed so it is not re-clustered as a fresh
            // anchor later in the same pass. On a stale survivor it stays
            // eligible instead (it may still be active and re-cluster).
            consumed.insert(cand.id.to_string());
        }
    }

    Ok(summary)
}

/// How one member's guarded supersede ended (#501): the job discriminates a
/// benign member-side race loss from a dead GROUP target so `run` can skip
/// one member vs abandon the whole cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MemberOutcome {
    /// The actual direction selected after transactional curation revalidation.
    Changed(rb_store::DuplicateSupersede),
    /// Authored fields or safety metadata changed after candidate selection.
    Preserved,
    /// The member itself was resolved by a concurrent writer; the survivor
    /// is still a valid target for the remaining members.
    LostRace,
    /// The SURVIVOR is no longer a valid target (resolved or purged
    /// mid-pass): every remaining supersede into it would also fail.
    StaleSurvivor,
}

/// Supersede one cluster member into the survivor, tolerating the read/write
/// race (#501 caller compatibility): the candidate window and near-dup lookup
/// are reads, so a live daemon can resolve a member OR the survivor (remember
/// --supersedes, a review merge, another writer) before this job's write
/// lands. The store's supersede guard turns both into a refusal; this helper
/// discriminates them for `run`:
///
/// - [`MemberOutcome::LostRace`] — `StalePlan` where the survivor is still
///   current: only this member was claimed; skip it and continue (the review
///   policy-sweep discipline). The winner's pointer stays exactly as written.
/// - [`MemberOutcome::StaleSurvivor`] — `StalePlan` where the survivor itself
///   is archived/superseded, or `NotFound` naming the survivor (purged):
///   the group's target is dead and the cluster must be abandoned.
///
/// A vanished member loses only its own race. Other failures propagate.
async fn supersede_member(
    store: &StoreHandle,
    namespace: &rb_types::Namespace,
    member: &MemoryId,
    survivor: &MemoryId,
    threshold: f32,
) -> Result<MemberOutcome> {
    match store
        .supersede_duplicate_planned(
            namespace.clone(),
            member.clone(),
            survivor.clone(),
            threshold,
        )
        .await
    {
        Ok(Some(receipt)) => Ok(MemberOutcome::Changed(receipt)),
        Ok(None) => Ok(MemberOutcome::Preserved),
        Err(rb_types::Error::StalePlan(reason)) => {
            // Disambiguate WHICH side went stale by re-reading the survivor:
            // still current => the member lost a benign race; otherwise the
            // group's target is dead. (`get` through the read pool; the tiny
            // read only happens on the rare guard-miss path.)
            let survivor_current = store
                .get(namespace.clone(), survivor.clone())
                .await?
                .is_some_and(|s| s.archived_at.is_none() && s.superseded_by.is_none());
            if survivor_current {
                tracing::debug!(
                    member = %member,
                    survivor = %survivor,
                    %reason,
                    "consolidation lost a member supersede race; skipping the member"
                );
                Ok(MemberOutcome::LostRace)
            } else {
                Ok(MemberOutcome::StaleSurvivor)
            }
        }
        // A missing SURVIVOR surfaces as NotFound carrying ITS id (the
        // daemon namespace pre-check and the store both name the offending
        // side): a purged target is the same dead-end group state, not a
        // pass-fatal error.
        Err(rb_types::Error::NotFound(id)) if id == *survivor => Ok(MemberOutcome::StaleSurvivor),
        Err(rb_types::Error::NotFound(id)) if id == *member => Ok(MemberOutcome::LostRace),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use rb_types::MemoryId;

    fn meta(importance: u8, created_secs: i64) -> Candidate {
        Candidate {
            id: MemoryId::new(),
            namespace: Namespace::Global,
            choice_key: None,
            importance,
            created_at: chrono::DateTime::<chrono::Utc>::from_timestamp(created_secs, 0)
                .expect("valid timestamp"),
            human_curated: false,
        }
    }

    #[test]
    fn empty_cluster_returns_none() {
        assert!(pick_survivor(&[]).is_none());
    }

    #[test]
    fn single_candidate_is_the_survivor() {
        let only = meta(5, 100);
        assert_eq!(
            pick_survivor(std::slice::from_ref(&only)),
            Some(only.id.clone())
        );
    }

    #[test]
    fn higher_importance_wins() {
        // b has higher importance even though a is newer.
        let a = meta(3, 200);
        let b = meta(9, 100);
        assert_eq!(
            pick_survivor(&[a, b.clone()]),
            Some(b.id),
            "highest importance must win regardless of recency"
        );
    }

    #[test]
    fn curated_row_beats_higher_priority_and_newer_distractor() {
        let mut curated = meta(3, 100);
        curated.human_curated = true;
        let distractor = meta(10, 500);
        assert_eq!(
            pick_survivor(&[curated.clone(), distractor]),
            Some(curated.id)
        );
    }

    #[test]
    fn equal_importance_newest_created_wins() {
        // Same importance; b is newer (larger created_at) -> b wins.
        let a = meta(7, 100);
        let b = meta(7, 500);
        assert_eq!(
            pick_survivor(&[a, b.clone()]),
            Some(b.id),
            "with equal importance the newest created_at wins"
        );
    }

    #[test]
    fn equal_importance_and_time_smallest_id_wins() {
        // Identical importance + created_at: the lexicographically-smallest id wins.
        let ts = 300;
        let one = meta(5, ts);
        let two = meta(5, ts);
        let mut both = vec![one.clone(), two.clone()];
        let expected = if one.id.to_string() < two.id.to_string() {
            one.id.clone()
        } else {
            two.id.clone()
        };
        assert_eq!(pick_survivor(&both), Some(expected.clone()));
        // Order-independence: reversing the input yields the SAME survivor.
        both.reverse();
        assert_eq!(
            pick_survivor(&both),
            Some(expected),
            "survivor must not depend on input order"
        );
    }

    use crate::jobs::ConsolidationConfig;
    use crate::StoreHandle;
    use rb_engine::MemoryBackend;
    use rb_types::{MemoryNote, MemoryType, Namespace};

    const DIM: usize = 8;

    fn vnote(ns: &Namespace, body: &str, importance: u8) -> MemoryNote {
        MemoryNote::new(
            ns.clone(),
            body.to_string(),
            MemoryType::Insight,
            importance,
        )
    }

    fn cfg(threshold: f32, batch_limit: usize) -> ConsolidationConfig {
        ConsolidationConfig {
            enabled: true,
            interval_secs: 86_400,
            similarity_threshold: threshold,
            batch_limit,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn choice_key_consolidation_preserves_holders_and_merges_safe_neighbors() {
        let dir = tempfile::tempdir().unwrap();
        let handle = StoreHandle::start(dir.path().join("choices.db"), DIM, 2).unwrap();
        let ns = Namespace::Global;
        let mut plain = vnote(&ns, "same", 10);
        plain.created_at -= chrono::Duration::seconds(2);
        let mut holder = vnote(&ns, "same", 2);
        holder.choice_key = Some("http".into());
        let mut other = vnote(&ns, "same", 1);
        other.choice_key = Some("transport".into());
        for note in [&plain, &holder, &other] {
            handle
                .write(note.clone(), Some(vec![1.0; DIM]))
                .await
                .unwrap();
        }
        let before = handle.writer_ops_count();
        let summary = run(&handle, &cfg(0.95, 10)).await.unwrap();
        assert_eq!(summary.changed, 1);
        assert_eq!(
            handle.writer_ops_count() - before,
            1,
            "unsafe pair never sent to writer"
        );
        let retired = handle.get(ns.clone(), plain.id).await.unwrap().unwrap();
        assert!(retired
            .superseded_by
            .as_ref()
            .is_some_and(|id| id == &holder.id || id == &other.id));
        for id in [holder.id, other.id] {
            let live = handle.get(ns.clone(), id).await.unwrap().unwrap();
            assert!(live.archived_at.is_none());
        }
        handle.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn choice_key_after_consolidation_scan_skips_that_retirement_and_continues() {
        let dir = tempfile::tempdir().unwrap();
        let handle = StoreHandle::start(dir.path().join("race.db"), DIM, 2).unwrap();
        let ns = Namespace::Global;
        let loser = vnote(&ns, "same", 2);
        let winner = vnote(&ns, "same", 10);
        let safe = vnote(&ns, "same", 1);
        for note in [&loser, &winner, &safe] {
            handle
                .write(note.clone(), Some(vec![1.0; DIM]))
                .await
                .unwrap();
        }
        let candidates = handle.candidates_for_consolidation(10).await.unwrap();
        handle
            .update(
                ns.clone(),
                loser.id.clone(),
                rb_types::MemoryUpdates {
                    choice_key: Some(Some("http".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let summary = consolidate_candidates(&handle, &cfg(0.95, 10), candidates)
            .await
            .unwrap();
        assert_eq!(summary.changed, 1);
        assert_eq!(summary.skipped, 1);
        let retired = handle.get(ns.clone(), safe.id).await.unwrap().unwrap();
        assert_eq!(retired.superseded_by, Some(winner.id.clone()));
        assert!(matches!(
            handle
                .supersede(ns.clone(), loser.id.clone(), winner.id.clone())
                .await,
            Err(rb_types::Error::InvalidArgument(_))
        ));
        for id in [loser.id, winner.id] {
            assert!(handle
                .get(ns.clone(), id)
                .await
                .unwrap()
                .unwrap()
                .archived_at
                .is_none());
        }
        handle.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn consolidation_rechecks_actual_distance_and_late_predecessors() {
        let dir = tempfile::tempdir().unwrap();
        let handle = StoreHandle::start(dir.path().join("pair.db"), DIM, 2).unwrap();
        let ns = Namespace::Global;
        let a = vnote(&ns, "same", 3);
        let b = vnote(&ns, "same", 9);
        let anchor = vnote(&ns, "same", 5);
        for (n, y) in [(&a, 0.2), (&b, -0.2), (&anchor, 0.0)] {
            let mut vector = vec![0.; DIM];
            vector[0] = 1.;
            vector[1] = y;
            handle.write(n.clone(), Some(vector)).await.unwrap();
        }
        // Both clear .97 against the anchor but only .923 against one another.
        assert_eq!(
            handle
                .near_duplicates(ns.clone(), anchor.id.clone(), 0.97, 8)
                .await
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            supersede_member(&handle, &ns, &a.id, &b.id, 0.97)
                .await
                .unwrap(),
            MemberOutcome::Preserved
        );
        assert!(matches!(
            supersede_member(&handle, &ns, &a.id, &b.id, 0.90)
                .await
                .unwrap(),
            MemberOutcome::Changed(_)
        ));
        assert_eq!(
            supersede_member(&handle, &ns, &anchor.id, &b.id, 0.97)
                .await
                .unwrap(),
            MemberOutcome::Preserved
        );
        for _ in 0..2 {
            handle
                .write(vnote(&ns, "unrelated safe pair", 5), Some(vec![1.; DIM]))
                .await
                .unwrap();
        }
        assert_eq!(run(&handle, &cfg(0.97, 10)).await.unwrap().changed, 1);
        assert_eq!(run(&handle, &cfg(0.97, 10)).await.unwrap().changed, 0);
        handle.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn supersede_member_reports_changed_on_the_happy_path() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("rb.db");
        let handle = StoreHandle::start(db, DIM, 2).unwrap();
        let ns = Namespace::Project("tolerant".to_string());

        let member = vnote(&ns, "member", 3);
        let survivor = vnote(&ns, "member", 9);
        let (member_id, survivor_id) = (member.id.clone(), survivor.id.clone());
        handle
            .write(
                member,
                Some(vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            )
            .await
            .unwrap();
        handle
            .write(
                survivor,
                Some(vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            )
            .await
            .unwrap();

        let outcome = supersede_member(&handle, &ns, &member_id, &survivor_id, 0.95)
            .await
            .unwrap();
        assert!(
            matches!(outcome, MemberOutcome::Changed(_)),
            "an unresolved member is superseded"
        );
        let got = handle
            .get(ns.clone(), member_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.superseded_by.as_ref(), Some(&survivor_id));

        handle.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn curation_after_candidate_scan_redirects_once_then_protects_the_tip() {
        let dir = tempfile::tempdir().unwrap();
        let handle = StoreHandle::start(dir.path().join("curated-cluster.db"), DIM, 2).unwrap();
        let ns = Namespace::Project("curated-cluster".into());
        let mut protected = vnote(
            &ns,
            "Production uses PostgreSQL; SQLite is only for tests.",
            4,
        );
        protected.created_at -= chrono::Duration::seconds(2);
        let mut planned = vnote(&ns, &protected.content, 9);
        planned.created_at -= chrono::Duration::seconds(1);
        let remaining = vnote(&ns, &protected.content, 6);
        let (protected_id, planned_id, remaining_id) = (
            protected.id.clone(),
            planned.id.clone(),
            remaining.id.clone(),
        );
        for memory in [protected, planned, remaining] {
            handle.write(memory, Some(vec![1.0; DIM])).await.unwrap();
        }
        let candidates = handle.candidates_for_consolidation(10).await.unwrap();
        handle
            .update(
                ns.clone(),
                protected_id.clone(),
                rb_types::MemoryUpdates {
                    human_curated: Some(true),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let expected = handle
            .get(ns.clone(), protected_id.clone())
            .await
            .unwrap()
            .unwrap();
        let summary = consolidate_candidates(&handle, &cfg(0.95, 10), candidates)
            .await
            .unwrap();
        assert_eq!(summary.changed, 1);
        let current = handle
            .get(ns.clone(), protected_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            current, expected,
            "the curated authored row must stay unchanged"
        );
        let archived = handle.get(ns.clone(), planned_id).await.unwrap().unwrap();
        assert_eq!(archived.superseded_by.as_ref(), Some(&protected_id));
        assert!(archived.archived_at.is_some());
        let separate = handle.get(ns.clone(), remaining_id).await.unwrap().unwrap();
        assert!(separate.archived_at.is_none() && separate.superseded_by.is_none());
        assert_eq!(run(&handle, &cfg(0.95, 10)).await.unwrap().changed, 0);
        handle.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn supersede_member_skips_a_concurrently_resolved_member() {
        // #501 caller-compatibility: the job reads its candidate window, then
        // writes one supersede per member — a live daemon can resolve a
        // member in between (remember --supersedes, a review merge, another
        // job). The store guard turns that race into StalePlan; the job must
        // treat it as skip-and-continue (the review policy-sweep discipline),
        // NOT abort the pass, and must never rewrite the winner's pointer.
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("rb.db");
        let handle = StoreHandle::start(db, DIM, 2).unwrap();
        let ns = Namespace::Project("tolerant".to_string());

        let member = vnote(&ns, "member", 3);
        let winner = vnote(&ns, "concurrent winner", 5);
        let survivor = vnote(&ns, "member", 9);
        let (member_id, winner_id, survivor_id) =
            (member.id.clone(), winner.id.clone(), survivor.id.clone());
        for (n, v) in [
            (member, vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            (winner, vec![0.0f32, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            (survivor, vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
        ] {
            handle.write(n, Some(v)).await.unwrap();
        }

        // The "concurrent" resolution lands first: member -> winner.
        handle
            .supersede(ns.clone(), member_id.clone(), winner_id.clone())
            .await
            .unwrap();

        // The job's write loses the race: a benign member-side skip
        // (the survivor is still a valid target), never an Err.
        let outcome = supersede_member(&handle, &ns, &member_id, &survivor_id, 0.95)
            .await
            .unwrap();
        assert!(
            matches!(outcome, MemberOutcome::LostRace),
            "a lost member race is a benign skip, not a change"
        );
        let got = handle
            .get(ns.clone(), member_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            got.superseded_by.as_ref(),
            Some(&winner_id),
            "the winner's pointer must never be rewritten"
        );

        // A purged member cannot invalidate the next independent cluster.
        let missing =
            supersede_member(&handle, &ns, &rb_types::MemoryId::new(), &survivor_id, 0.95)
                .await
                .unwrap();
        assert_eq!(missing, MemberOutcome::LostRace);

        handle.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn supersede_member_reports_a_stale_survivor_distinctly() {
        // #501 review follow-up (Copilot): a StalePlan caused by the
        // SURVIVOR — the group's target was itself resolved mid-pass — is
        // NOT a benign member skip: every remaining supersede into it would
        // also fail, and lineage would aim at a dead end. The job must
        // discriminate it (abandon the cluster; members re-cluster around a
        // fresh survivor on a later anchor or pass) instead of burning one
        // guarded write per member on a target known to be dead.
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("rb.db");
        let handle = StoreHandle::start(db, DIM, 2).unwrap();
        let ns = Namespace::Project("tolerant".to_string());

        let member = vnote(&ns, "member", 3);
        let survivor = vnote(&ns, "member", 9);
        let replacement = vnote(&ns, "replacement truth", 9);
        let (member_id, survivor_id, replacement_id) = (
            member.id.clone(),
            survivor.id.clone(),
            replacement.id.clone(),
        );
        for (n, v) in [
            (member, vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            (survivor, vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            (replacement, vec![0.0f32, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
        ] {
            handle.write(n, Some(v)).await.unwrap();
        }

        // The "concurrent" resolution takes out the SURVIVOR itself.
        handle
            .supersede(ns.clone(), survivor_id.clone(), replacement_id.clone())
            .await
            .unwrap();

        let outcome = supersede_member(&handle, &ns, &member_id, &survivor_id, 0.95)
            .await
            .unwrap();
        assert!(
            matches!(outcome, MemberOutcome::StaleSurvivor),
            "a resolved survivor must be reported distinctly, got {outcome:?}"
        );
        // The member is untouched: it stays eligible for re-clustering.
        let got = handle
            .get(ns.clone(), member_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert!(got.superseded_by.is_none() && got.archived_at.is_none());

        // A PURGED survivor (NotFound on the new side) is the same dead-end
        // group state, not a pass-fatal error.
        let outcome = supersede_member(&handle, &ns, &member_id, &rb_types::MemoryId::new(), 0.95)
            .await
            .unwrap();
        assert!(
            matches!(outcome, MemberOutcome::StaleSurvivor),
            "a vanished survivor is a stale group target, got {outcome:?}"
        );

        handle.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn merges_twins_in_same_namespace_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("rb.db");
        let handle = StoreHandle::start(db, DIM, 2).unwrap();
        let ns_a = Namespace::Project("a".to_string());
        let ns_b = Namespace::Project("b".to_string());

        // Two genuine duplicates in A (the survivor has higher importance).
        let survivor = vnote(&ns_a, "twin", 9);
        let dup = vnote(&ns_a, "twin", 3);
        let (survivor_id, dup_id) = (survivor.id.clone(), dup.id.clone());
        handle
            .write(
                survivor,
                Some(vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            )
            .await
            .unwrap();
        handle
            .write(dup, Some(vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]))
            .await
            .unwrap();

        // A near-identical memory in B: must NOT be merged with A's cluster.
        let foreign = vnote(&ns_b, "twin", 9);
        let foreign_id = foreign.id.clone();
        handle
            .write(
                foreign,
                Some(vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            )
            .await
            .unwrap();

        let summary = run(&handle, &cfg(0.95, 200)).await.unwrap();
        assert_eq!(summary.changed, 1, "exactly one duplicate superseded");

        // The lower-importance dup is archived and points at the survivor.
        let got_dup = handle
            .get(ns_a.clone(), dup_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert!(got_dup.archived_at.is_some(), "dup archived");
        assert_eq!(got_dup.superseded_by.as_ref(), Some(&survivor_id));

        // The survivor stays active and is NOT superseded.
        let got_survivor = handle
            .get(ns_a.clone(), survivor_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert!(got_survivor.archived_at.is_none());
        assert!(got_survivor.superseded_by.is_none());

        // The foreign memory in B is completely untouched (namespace isolation).
        let got_foreign = handle
            .get(ns_b.clone(), foreign_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert!(
            got_foreign.archived_at.is_none(),
            "ns-B memory never merged"
        );
        assert!(got_foreign.superseded_by.is_none());

        handle.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn is_idempotent_second_run_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("rb.db");
        let handle = StoreHandle::start(db, DIM, 2).unwrap();
        let ns = Namespace::Project("a".to_string());

        let a = vnote(&ns, "twin", 9);
        let b = vnote(&ns, "twin", 3);
        handle
            .write(a, Some(vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]))
            .await
            .unwrap();
        handle
            .write(b, Some(vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]))
            .await
            .unwrap();

        let first = run(&handle, &cfg(0.95, 200)).await.unwrap();
        assert_eq!(first.changed, 1, "first run merges the duplicate");

        // Second run: the duplicate is now archived/superseded and excluded, so
        // there is nothing left to merge.
        let second = run(&handle, &cfg(0.95, 200)).await.unwrap();
        assert_eq!(second.changed, 0, "second run must be a no-op (idempotent)");

        handle.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn distinct_memories_are_not_merged_and_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("rb.db");
        let handle = StoreHandle::start(db, DIM, 2).unwrap();
        let ns = Namespace::Project("a".to_string());

        // Two orthogonal vectors: raw cosine similarity ~0.0, far below 0.95 threshold.
        let x = vnote(&ns, "topic x", 5);
        let y = vnote(&ns, "topic y", 5);
        let (x_id, y_id) = (x.id.clone(), y.id.clone());
        handle
            .write(x, Some(vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]))
            .await
            .unwrap();
        handle
            .write(y, Some(vec![0.0f32, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]))
            .await
            .unwrap();

        let summary = run(&handle, &cfg(0.95, 200)).await.unwrap();
        assert_eq!(summary.changed, 0, "distinct memories are never merged");
        assert!(
            summary.skipped >= 2,
            "both memories counted as skipped (no dup)"
        );

        // Both remain active.
        assert!(handle
            .get(ns.clone(), x_id)
            .await
            .unwrap()
            .unwrap()
            .archived_at
            .is_none());
        assert!(handle
            .get(ns.clone(), y_id)
            .await
            .unwrap()
            .unwrap()
            .archived_at
            .is_none());

        handle.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_once_consolidation_arm_returns_summary() {
        use crate::jobs::{run_once, JobKind, JobsConfig};
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("rb.db");
        let handle = StoreHandle::start(db, DIM, 2).unwrap();
        let ns = Namespace::Project("a".to_string());

        let a = vnote(&ns, "twin", 9);
        let b = vnote(&ns, "twin", 3);
        handle
            .write(a, Some(vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]))
            .await
            .unwrap();
        handle
            .write(b, Some(vec![1.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]))
            .await
            .unwrap();

        // Drive through the shared run_once entry point with the Consolidation kind.
        let config = JobsConfig {
            consolidation: cfg(0.95, 200),
            ..Default::default()
        };
        let summary = run_once(JobKind::Consolidation, &handle, &config, None)
            .await
            .unwrap();
        assert_eq!(
            summary.changed, 1,
            "run_once(Consolidation) must merge via the same path"
        );

        handle.shutdown().await;
    }
}
