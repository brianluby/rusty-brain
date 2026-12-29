//! Hashed-anchor listing and observation persistence (openspec
//! `anchor-drift`, migration 017).
//!
//! The store never reads project files. It hands a verifying client the
//! namespace's hashed file anchors and records what that client reports.

use super::core::decode_anchor;
use super::internal::{immediate_tx, parse_id};
use super::*;
use crate::error::storage_err;
use rb_types::{AnchorObservation, AnchorStatus, HashedAnchor, ObservedRepoState};

/// Most memory ids accepted as a listing restriction.
const MAX_ONLY_IDS: usize = 500;

/// The latest stored observation of one anchor, with the state it was taken in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredObservation {
    pub observation: AnchorObservation,
    pub state: ObservedRepoState,
    pub observed_at: i64,
}

impl SqliteStore {
    /// Hashed file anchors of ACTIVE memories in `ns`: one page of at most
    /// `limit` anchors starting at `offset`. This is the work list of a
    /// verification pass, which may stop early, so the order is the order of
    /// need: anchors never observed first, then the longest-unobserved, and
    /// within equal observation age the most recently recalled memory first
    /// (never-recalled last, newest first). Recording an observation moves
    /// its anchor to the back, so passes that each stop early still work
    /// their way through the whole namespace. A non-empty `only` restricts
    /// the list to those memories (the injection hooks verify just what they
    /// are about to inject).
    pub fn hashed_anchors(
        &self,
        ns: &Namespace,
        limit: usize,
        offset: usize,
        only: &[MemoryId],
    ) -> Result<Vec<HashedAnchor>> {
        if only.len() > MAX_ONLY_IDS {
            return Err(Error::InvalidArgument(format!(
                "hashed anchor lookups accept at most {MAX_ONLY_IDS} memory ids"
            )));
        }
        let restrict = if only.is_empty() {
            String::new()
        } else {
            let marks: Vec<String> = (0..only.len()).map(|i| format!("?{}", i + 4)).collect();
            format!(" AND a.memory_id IN ({})", marks.join(", "))
        };
        let sql = format!(
            "SELECT a.memory_id, a.kind, a.path, a.start_line, a.end_line, a.ref,
                    a.file_hash, a.range_hash
             FROM memory_anchors a
             JOIN memories m ON m.memory_id = a.memory_id
             LEFT JOIN anchor_observations o ON o.anchor_id = a.id
             WHERE a.namespace = ?1 AND a.file_hash IS NOT NULL
               AND m.archived_at IS NULL AND m.superseded_by IS NULL{restrict}
             ORDER BY COALESCE(o.observed_at, 0), COALESCE(m.last_accessed_at, 0) DESC,
                      m.created_at DESC, a.id
             LIMIT ?2 OFFSET ?3"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(storage_err)?;
        let mut params: Vec<rusqlite::types::Value> = vec![
            ns.as_db_string().into(),
            (limit as i64).into(),
            (offset as i64).into(),
        ];
        params.extend(only.iter().map(|id| id.to_string().into()));
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ))
            })
            .map_err(storage_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (memory_id, kind, path, start, end, reference, file_hash, range_hash) =
                row.map_err(storage_err)?;
            let mut anchor = decode_anchor(&kind, path, start, end, reference)?;
            anchor.file_hash = file_hash;
            anchor.range_hash = range_hash;
            out.push(HashedAnchor {
                memory_id: parse_id(&memory_id)?,
                anchor,
            });
        }
        Ok(out)
    }

    /// Record `observations` for anchors in `ns`, replacing any earlier
    /// observation of the same anchor. An observation that names no hashed
    /// anchor in this namespace (wrong namespace, unhashed anchor, memory
    /// gone) is skipped, never an error: a client may race an archive.
    /// Returns how many anchors were updated. One transaction.
    pub fn record_anchor_observations(
        &self,
        ns: &Namespace,
        observations: &[AnchorObservation],
        state: &ObservedRepoState,
        now: i64,
    ) -> Result<u64> {
        for observation in observations {
            observation.validate()?;
        }
        let ns_str = ns.as_db_string();
        immediate_tx(&self.conn, || {
            let mut recorded = 0u64;
            for observation in observations {
                let path =
                    rb_types::normalize_anchor_value(rb_types::AnchorKind::File, &observation.path);
                let mut stmt = self
                    .conn
                    .prepare_cached(
                        "SELECT id FROM memory_anchors
                         WHERE namespace = ?1 AND memory_id = ?2 AND kind = 'file'
                           AND path = ?3 AND start_line IS ?4 AND end_line IS ?5
                           AND file_hash IS NOT NULL",
                    )
                    .map_err(storage_err)?;
                let anchor_ids: Vec<i64> = stmt
                    .query_map(
                        rusqlite::params![
                            ns_str,
                            observation.memory_id.to_string(),
                            path,
                            observation.start_line.map(i64::from),
                            observation.end_line.map(i64::from),
                        ],
                        |row| row.get(0),
                    )
                    .map_err(storage_err)?
                    .collect::<std::result::Result<_, _>>()
                    .map_err(storage_err)?;
                for anchor_id in anchor_ids {
                    self.conn
                        .execute(
                            "INSERT INTO anchor_observations
                               (anchor_id, namespace, memory_id, status, current_hash,
                                current_range_hash, head_commit, worktree_clean, observed_at)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                             ON CONFLICT(anchor_id) DO UPDATE SET
                               status = excluded.status,
                               current_hash = excluded.current_hash,
                               current_range_hash = excluded.current_range_hash,
                               head_commit = excluded.head_commit,
                               worktree_clean = excluded.worktree_clean,
                               observed_at = excluded.observed_at",
                            rusqlite::params![
                                anchor_id,
                                ns_str,
                                observation.memory_id.to_string(),
                                observation.status.as_str(),
                                observation.current_hash.as_deref(),
                                observation.current_range_hash.as_deref(),
                                state.head_commit.as_deref(),
                                state.worktree_clean,
                                now,
                            ],
                        )
                        .map_err(storage_err)?;
                    recorded += 1;
                }
            }
            Ok(recorded)
        })
    }

    /// The latest observation of each hashed anchor of `memory_id` in `ns`.
    /// A broken mirror must fail the required path decode, not hide drift or expose another anchor.
    pub fn anchor_observations(
        &self,
        ns: &Namespace,
        memory_id: &MemoryId,
    ) -> Result<Vec<StoredObservation>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT a.path, a.start_line, a.end_line, o.status, o.current_hash,
                        o.current_range_hash, o.head_commit, o.worktree_clean, o.observed_at
                 FROM anchor_observations o
                 LEFT JOIN memory_anchors a ON a.id = o.anchor_id
                   AND a.namespace = o.namespace AND a.memory_id = o.memory_id
                 WHERE o.namespace = ?1 AND o.memory_id = ?2
                 ORDER BY a.id",
            )
            .map_err(storage_err)?;
        let rows = stmt
            .query_map(
                rusqlite::params![ns.as_db_string(), memory_id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, bool>(7)?,
                        row.get::<_, i64>(8)?,
                    ))
                },
            )
            .map_err(storage_err)?;
        let line = |v: Option<i64>| -> Result<Option<u32>> {
            v.map(|n| {
                u32::try_from(n)
                    .map_err(|_| Error::Storage("anchor line out of range in DB".to_string()))
            })
            .transpose()
        };
        let mut out = Vec::new();
        for row in rows {
            let (path, start, end, status, current_hash, current_range_hash, head, clean, at) =
                row.map_err(storage_err)?;
            out.push(StoredObservation {
                observation: AnchorObservation {
                    memory_id: memory_id.clone(),
                    path,
                    start_line: line(start)?,
                    end_line: line(end)?,
                    status: AnchorStatus::parse(&status)?,
                    current_hash,
                    current_range_hash,
                },
                state: ObservedRepoState {
                    head_commit: head,
                    worktree_clean: clean,
                },
                observed_at: at,
            });
        }
        Ok(out)
    }

    /// The latest observation of every hashed anchor of each of `ids` in
    /// `ns`, with the state it was taken in, keyed by memory. Memories with
    /// no observation are absent.
    pub fn anchor_observations_many(
        &self,
        ns: &Namespace,
        ids: &[MemoryId],
    ) -> Result<std::collections::HashMap<MemoryId, Vec<rb_types::RecordedObservation>>> {
        let mut out: std::collections::HashMap<MemoryId, Vec<rb_types::RecordedObservation>> =
            std::collections::HashMap::new();
        for id in ids {
            // Per-memory reads of an indexed table; the id lists here are a
            // recall page or the 50-entry context, never a namespace.
            for stored in self.anchor_observations(ns, id)? {
                out.entry(id.clone())
                    .or_default()
                    .push(rb_types::RecordedObservation {
                        observation: stored.observation,
                        state: stored.state,
                    });
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use rb_types::{AnchorKind, MemoryAnchor, MemoryType};

    const NOW: i64 = 1_800_000_000;

    fn hash(c: char) -> String {
        c.to_string().repeat(64)
    }

    fn hashed(path: &str, h: char) -> MemoryAnchor {
        let mut anchor = MemoryAnchor::new(AnchorKind::File, path).unwrap();
        anchor.file_hash = Some(hash(h));
        anchor
    }

    fn seed(store: &SqliteStore, ns: &Namespace, anchors: Vec<MemoryAnchor>) -> MemoryNote {
        let mut note = MemoryNote::new(ns.clone(), "anchored".into(), MemoryType::Insight, 5);
        note.anchors = anchors;
        store.insert_memory(&note, None).unwrap();
        note
    }

    fn state(head: &str) -> ObservedRepoState {
        ObservedRepoState {
            head_commit: Some(head.to_string()),
            worktree_clean: true,
        }
    }

    #[test]
    fn hashes_round_trip_and_pre_existing_anchors_load_unhashed() {
        let s = SqliteStore::open_in_memory(4).unwrap();
        let ns = Namespace::Project("anc".into());
        let mut ranged = MemoryAnchor::parse_file_spec("src/db.rs:10-20").unwrap();
        ranged.file_hash = Some(hash('a'));
        ranged.range_hash = Some(hash('b'));
        let plain = MemoryAnchor::new(AnchorKind::File, "README.md").unwrap();
        let note = seed(&s, &ns, vec![ranged.clone(), plain.clone()]);
        let loaded = s.get_memory(&note.id).unwrap().unwrap();
        assert_eq!(loaded.anchors, vec![ranged, plain]);
        assert!(
            !loaded.anchors[1].is_hashed(),
            "an anchor stored without a hash is unhashed"
        );

        // A row written before migration 017 has NULL in both hash columns.
        s.conn
            .execute(
                "INSERT INTO memory_anchors (memory_id, namespace, kind, path)
                 VALUES (?1, ?2, 'file', 'legacy.rs')",
                rusqlite::params![note.id.to_string(), ns.as_db_string()],
            )
            .unwrap();
        let loaded = s.get_memory(&note.id).unwrap().unwrap();
        assert!(!loaded.anchors[2].is_hashed());
        assert_eq!(s.hashed_anchors(&ns, 100, 0, &[]).unwrap().len(), 1);
    }

    #[test]
    fn hashed_anchors_lists_active_memories_most_recently_recalled_first() {
        let s = SqliteStore::open_in_memory(4).unwrap();
        let ns = Namespace::Project("anc".into());
        let never = seed(&s, &ns, vec![hashed("never.rs", 'a')]);
        let recalled = seed(&s, &ns, vec![hashed("recalled.rs", 'b')]);
        let archived = seed(&s, &ns, vec![hashed("archived.rs", 'c')]);
        seed(
            &s,
            &Namespace::Project("other".into()),
            vec![hashed("other.rs", 'd')],
        );
        s.archive_memory(&archived.id).unwrap();
        s.conn
            .execute(
                "UPDATE memories SET last_accessed_at = ?1 WHERE memory_id = ?2",
                rusqlite::params![NOW, recalled.id.to_string()],
            )
            .unwrap();

        let listed = s.hashed_anchors(&ns, 100, 0, &[]).unwrap();
        let paths: Vec<_> = listed.iter().map(|h| h.anchor.value.as_str()).collect();
        assert_eq!(paths, vec!["recalled.rs", "never.rs"]);
        assert_eq!(listed[0].memory_id, recalled.id);
        assert_eq!(listed[1].memory_id, never.id);
        assert_eq!(
            s.hashed_anchors(&ns, 1, 0, &[]).unwrap().len(),
            1,
            "limit is honored"
        );
        let only = s
            .hashed_anchors(&ns, 100, 0, std::slice::from_ref(&never.id))
            .unwrap();
        assert_eq!(only.len(), 1, "restricted to the named memories");
        assert_eq!(only[0].memory_id, never.id);
    }

    #[test]
    fn hashed_anchors_rejects_an_oversized_filter_instead_of_listing_every_memory() {
        let s = SqliteStore::open_in_memory(4).unwrap();
        let ns = Namespace::Project("anc".into());
        seed(&s, &ns, vec![hashed("unrelated.rs", 'a')]);
        let mut ids: Vec<_> = (0..500).map(|_| MemoryId::new()).collect();
        assert!(s.hashed_anchors(&ns, 1, 0, &ids).unwrap().is_empty());
        ids.push(MemoryId::new());
        assert!(matches!(
            s.hashed_anchors(&ns, 1, 0, &ids),
            Err(Error::InvalidArgument(_))
        ));
    }

    #[test]
    fn hashed_anchors_page_and_rotate_so_repeated_passes_cover_the_namespace() {
        let s = SqliteStore::open_in_memory(4).unwrap();
        let ns = Namespace::Project("anc".into());
        let anchors: Vec<_> = (0..5).map(|i| hashed(&format!("f{i}.rs"), 'a')).collect();
        let notes: Vec<_> = anchors
            .iter()
            .map(|anchor| seed(&s, &ns, vec![anchor.clone()]))
            .collect();
        let paths = |listed: Vec<HashedAnchor>| -> Vec<String> {
            listed.into_iter().map(|h| h.anchor.value).collect()
        };

        // Pages are disjoint and together list every anchor once.
        let all = paths(s.hashed_anchors(&ns, 100, 0, &[]).unwrap());
        assert_eq!(all.len(), 5);
        let mut paged = Vec::new();
        for offset in [0, 2, 4, 6] {
            paged.extend(paths(s.hashed_anchors(&ns, 2, offset, &[]).unwrap()));
        }
        assert_eq!(paged, all);

        // A pass that stopped after the first two anchors reports them. The
        // next pass starts with the three it never reached.
        let first_two: Vec<_> = s
            .hashed_anchors(&ns, 2, 0, &[])
            .unwrap()
            .into_iter()
            .map(|h| {
                AnchorObservation::of(
                    h.memory_id,
                    &h.anchor,
                    AnchorStatus::Unchanged,
                    Some(hash('a')),
                    None,
                )
            })
            .collect();
        assert_eq!(
            s.record_anchor_observations(&ns, &first_two, &state("h1"), NOW)
                .unwrap(),
            2
        );
        let next = paths(s.hashed_anchors(&ns, 100, 0, &[]).unwrap());
        assert_eq!(next[..3], all[2..]);
        assert_eq!(next[3..], all[..2]);
        assert_eq!(notes.len(), 5);
    }

    #[test]
    fn recall_revision_observation_changes_at_same_head() {
        let s = SqliteStore::open_in_memory(4).unwrap();
        let ns = Namespace::Global;
        let anchor = hashed("src/db.rs", 'a');
        let note = seed(&s, &ns, vec![anchor.clone()]);
        let record = |status, current| {
            let obs = AnchorObservation::of(note.id.clone(), &anchor, status, current, None);
            s.record_anchor_observations(&ns, &[obs], &state("same"), NOW)
                .unwrap();
        };
        record(AnchorStatus::Unchanged, Some(hash('a')));
        let before = s.corpus_snapshot(&ns).unwrap();
        let revision = s.recall_revision().unwrap();
        record(AnchorStatus::Missing, None);
        assert_eq!(
            s.anchor_observations(&ns, &note.id).unwrap()[0]
                .observation
                .status,
            AnchorStatus::Missing
        );
        assert_eq!(s.corpus_snapshot(&ns).unwrap(), before);
        assert!(s.recall_snapshot(&ns).unwrap().generation > revision);
        let mut prior = s.recall_revision().unwrap();
        for sql in [
            "DELETE FROM anchor_observations",
            "UPDATE memory_anchors SET file_hash=NULL",
            "DELETE FROM memory_anchors",
        ] {
            assert_eq!(s.conn.execute(sql, []).unwrap(), 1);
            let next = s.recall_revision().unwrap();
            assert!(next > prior, "{sql}");
            prior = next;
        }
    }

    #[test]
    fn observations_are_recorded_replaced_and_scoped() {
        let s = SqliteStore::open_in_memory(4).unwrap();
        let ns = Namespace::Project("anc".into());
        let anchor = hashed("src/db.rs", 'a');
        let note = seed(&s, &ns, vec![anchor.clone()]);
        let changed = AnchorObservation::of(
            note.id.clone(),
            &anchor,
            AnchorStatus::Changed,
            Some(hash('f')),
            None,
        );
        assert_eq!(
            s.record_anchor_observations(&ns, std::slice::from_ref(&changed), &state("h1"), NOW)
                .unwrap(),
            1
        );
        let stored = s.anchor_observations(&ns, &note.id).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].observation, changed);
        assert_eq!(stored[0].state, state("h1"));

        // A later observation replaces the earlier one.
        let missing =
            AnchorObservation::of(note.id.clone(), &anchor, AnchorStatus::Missing, None, None);
        s.record_anchor_observations(&ns, std::slice::from_ref(&missing), &state("h2"), NOW + 1)
            .unwrap();
        let stored = s.anchor_observations(&ns, &note.id).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].observation.status, AnchorStatus::Missing);
        assert_eq!(stored[0].state.head_commit.as_deref(), Some("h2"));

        // Another namespace cannot write this memory's observations, and an
        // observation naming an unknown or unhashed anchor is skipped.
        let other = Namespace::Project("other".into());
        assert_eq!(
            s.record_anchor_observations(&other, std::slice::from_ref(&changed), &state("h3"), NOW)
                .unwrap(),
            0
        );
        let stray = AnchorObservation {
            path: "nope.rs".into(),
            ..changed.clone()
        };
        assert_eq!(
            s.record_anchor_observations(&ns, &[stray], &state("h3"), NOW)
                .unwrap(),
            0
        );
        assert_eq!(
            s.anchor_observations(&ns, &note.id).unwrap()[0]
                .state
                .head_commit
                .as_deref(),
            Some("h2")
        );
    }

    #[test]
    fn an_invalid_observation_rejects_the_whole_batch() {
        let s = SqliteStore::open_in_memory(4).unwrap();
        let ns = Namespace::Project("anc".into());
        let anchor = hashed("src/db.rs", 'a');
        let note = seed(&s, &ns, vec![anchor.clone()]);
        let good = AnchorObservation::of(
            note.id.clone(),
            &anchor,
            AnchorStatus::Unchanged,
            Some(hash('a')),
            None,
        );
        let bad =
            AnchorObservation::of(note.id.clone(), &anchor, AnchorStatus::Changed, None, None);
        assert!(s
            .record_anchor_observations(&ns, &[good, bad], &state("h"), NOW)
            .is_err());
        assert!(s.anchor_observations(&ns, &note.id).unwrap().is_empty());
    }

    #[test]
    fn a_namespace_rename_carries_observations_and_the_request_ledger() {
        let s = SqliteStore::open_in_memory(4).unwrap();
        let old = Namespace::Project("rename-old".into());
        let new = Namespace::Project("rename-new".into());
        let anchor = hashed("src/db.rs", 'a');
        let mut note = MemoryNote::new(old.clone(), "anchored".into(), MemoryType::Insight, 5);
        note.anchors = vec![anchor.clone()];
        let key = rb_types::RequestKey::new("r1".into(), b"args").unwrap();
        s.insert_memory_keyed(&note, None, None, &key, NOW).unwrap();
        let changed = AnchorObservation::of(
            note.id.clone(),
            &anchor,
            AnchorStatus::Changed,
            Some(hash('f')),
            None,
        );
        s.record_anchor_observations(&old, &[changed], &state("h1"), NOW)
            .unwrap();
        // The destination already used the same request id for another memory.
        let other = MemoryNote::new(new.clone(), "other".into(), MemoryType::Insight, 5);
        let clash = rb_types::RequestKey::new("r1".into(), b"other args").unwrap();
        s.insert_memory_keyed(&other, None, None, &clash, NOW)
            .unwrap();
        let fresh = rb_types::RequestKey::new("r2".into(), b"args").unwrap();
        let second = MemoryNote::new(old.clone(), "second".into(), MemoryType::Insight, 5);
        s.insert_memory_keyed(&second, None, None, &fresh, NOW)
            .unwrap();

        s.rename_namespace(&old, &new, true).unwrap();

        assert_eq!(s.anchor_observations(&new, &note.id).unwrap().len(), 1);
        assert!(s.anchor_observations(&old, &note.id).unwrap().is_empty());
        assert_eq!(s.hashed_anchors(&new, 100, 0, &[]).unwrap().len(), 1);
        // A non-clashing id follows the rename; on a clash the destination's
        // row wins and no row is left under the old namespace.
        assert_eq!(
            s.request_record(&new, "r2", NOW)
                .unwrap()
                .unwrap()
                .memory_id,
            second.id
        );
        assert_eq!(
            s.request_record(&new, "r1", NOW)
                .unwrap()
                .unwrap()
                .memory_id,
            other.id
        );
        let stranded: i64 = s
            .conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM remember_requests WHERE namespace = ?1)
                      + (SELECT COUNT(*) FROM anchor_observations WHERE namespace = ?1)",
                rusqlite::params![old.as_db_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stranded, 0);
    }

    #[test]
    fn a_hard_purge_removes_an_anchored_memory_with_its_anchors_and_observations() {
        let s = SqliteStore::open_in_memory(4).unwrap();
        let ns = Namespace::Project("purge".into());
        let anchor = hashed("src/db.rs", 'a');
        let note = seed(&s, &ns, vec![anchor.clone()]);
        let changed = AnchorObservation::of(
            note.id.clone(),
            &anchor,
            AnchorStatus::Changed,
            Some(hash('f')),
            None,
        );
        s.record_anchor_observations(&ns, &[changed], &state("h1"), NOW)
            .unwrap();

        let policy = rb_types::RetentionPolicy {
            enabled: true,
            max_age_days: Some(1),
            ..Default::default()
        };
        let (out, _) = s
            .retention_sweep(
                &ns,
                &policy,
                rb_types::ForgetMode::Hard,
                note.created_at + chrono::Duration::days(2),
            )
            .unwrap();
        assert_eq!(out.purged, 1);

        assert!(s.get_memory(&note.id).unwrap().is_none());
        let left: i64 = s
            .conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM memory_anchors) + (SELECT COUNT(*) FROM anchor_observations)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0, "no anchor or observation row outlives the memory");
    }

    #[test]
    fn observations_of_many_memories_are_grouped_and_scoped() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let ns = Namespace::Project("many".into());
        let other = Namespace::Project("elsewhere".into());
        let a = seed(
            &store,
            &ns,
            vec![hashed("src/a.rs", 'a'), hashed("src/b.rs", 'b')],
        );
        let b = seed(&store, &ns, vec![hashed("src/c.rs", 'c')]);
        let unobserved = seed(&store, &ns, vec![hashed("src/d.rs", 'd')]);
        let foreign = seed(&store, &other, vec![hashed("src/e.rs", 'e')]);
        let observe = |ns: &Namespace, note: &MemoryNote, status: AnchorStatus| {
            let observations: Vec<AnchorObservation> = note
                .anchors
                .iter()
                .map(|anchor| {
                    let current = (status != AnchorStatus::Missing).then(|| hash('f'));
                    AnchorObservation::of(note.id.clone(), anchor, status, current, None)
                })
                .collect();
            store
                .record_anchor_observations(ns, &observations, &state("head"), NOW)
                .unwrap();
        };
        observe(&ns, &a, AnchorStatus::Changed);
        observe(&ns, &b, AnchorStatus::Missing);
        observe(&other, &foreign, AnchorStatus::Changed);

        let ids = [
            a.id.clone(),
            b.id.clone(),
            unobserved.id.clone(),
            foreign.id.clone(),
        ];
        let many = store.anchor_observations_many(&ns, &ids).unwrap();
        assert_eq!(many.len(), 2, "unobserved and foreign memories are absent");
        assert_eq!(many[&a.id].len(), 2);
        assert!(many[&a.id]
            .iter()
            .all(|o| o.observation.status == AnchorStatus::Changed && o.state == state("head")));
        assert_eq!(many[&b.id].len(), 1);
        assert_eq!(many[&b.id][0].observation.status, AnchorStatus::Missing);
        // The same call scoped to the other namespace sees only its own.
        let elsewhere = store.anchor_observations_many(&other, &ids).unwrap();
        assert_eq!(elsewhere.keys().collect::<Vec<_>>(), vec![&foreign.id]);
        assert!(store.anchor_observations_many(&ns, &[]).unwrap().is_empty());
    }
}
