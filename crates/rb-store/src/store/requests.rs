//! Request-id ledger for idempotent remembers (openspec `idempotent-writes`,
//! migration 016).
//!
//! The ledger maps `(namespace, request id)` to the memory the first request
//! stored and a digest of its arguments. The decision (first use, replay, or
//! reuse with different arguments) is made INSIDE the write transaction, so
//! two concurrent writers with the same id can never both store a memory.

use super::internal::{immediate_tx, parse_id};
use super::*;
use crate::error::storage_err;
use rb_types::{KeyedWrite, RequestKey, RequestRecord, REQUEST_ID_RETENTION_SECS};
use rusqlite::OptionalExtension;

/// Oplog sequences of a stored keyed write: the insert, and the supersede's
/// archive when one ran, and hook collapses. `None` for a replay.
pub type KeyedWriteSeqs = Option<(u64, Option<u64>, Vec<DuplicateSupersede>)>;

#[derive(Clone, Copy)]
enum Intent<'a> {
    Remember(Option<(&'a MemoryId, bool)>),
    Decision(Option<&'a MemoryId>),
}

impl SqliteStore {
    /// Bound candidates for both keyed and ordinary hook writes.
    pub const HOOK_NEAR_DUP_THRESHOLD: f32 = 0.97;
    pub const HOOK_NEAR_DUP_LIMIT: usize = 8;

    /// The ledger row for `request_id` in `ns`, if the id is still remembered
    /// at `now`. A row past the retention window is treated as forgotten even
    /// before a prune removes it, so an expired id behaves the same whether
    /// or not maintenance has run.
    pub fn request_record(
        &self,
        ns: &Namespace,
        request_id: &str,
        now: i64,
    ) -> Result<Option<RequestRecord>> {
        let row: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT memory_id, args_digest FROM remember_requests
                 WHERE namespace = ?1 AND request_id = ?2 AND created_at >= ?3",
                rusqlite::params![
                    ns.as_db_string(),
                    request_id,
                    now - REQUEST_ID_RETENTION_SECS
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(storage_err)?;
        row.map(|(memory_id, args_digest)| {
            Ok(RequestRecord {
                memory_id: parse_id(&memory_id)?,
                args_digest,
            })
        })
        .transpose()
    }

    /// Insert `note` under a request id, optionally superseding `supersedes`,
    /// all in ONE transaction with the ledger row.
    ///
    /// - First use: the memory (and supersede) is written and the ledger row
    ///   recorded with `now` as its first-use time → [`KeyedWrite::Stored`]
    ///   or [`KeyedWrite::Collapsed`] with the surviving hook memory's id.
    ///   The receipt lists the insert, optional supersede, then any duplicate
    ///   retirements in oplog order. No separate ledger update is needed.
    /// - The id is already recorded with the same argument digest: nothing is
    ///   written → [`KeyedWrite::Replay`] naming the original memory.
    /// - The id is recorded with a different digest: nothing is written →
    ///   `Error::RequestIdReused`.
    ///
    /// Any failure rolls the whole transaction back, so a rejected or failed
    /// write never consumes its id. Rows past the retention window are pruned
    /// first, so an id that has aged out is treated as a first use.
    pub fn insert_memory_keyed(
        &self,
        note: &MemoryNote,
        embedding: Option<&[f32]>,
        supersedes: Option<(&MemoryId, bool)>,
        key: &RequestKey,
        now: i64,
    ) -> Result<(KeyedWrite, KeyedWriteSeqs)> {
        rb_types::validate_request_id(&key.id)?;
        self.insert_with_receipt(
            note,
            embedding,
            Intent::Remember(supersedes),
            Some((key, now)),
        )
    }

    /// Compare the expected holder under the receipt lock. Unlike a session fold,
    /// a decision can never degrade to an independent insert on a stale target.
    pub fn insert_decision(
        &self,
        note: &MemoryNote,
        embedding: Option<&[f32]>,
        supersedes: Option<&MemoryId>,
        key: &RequestKey,
        now: i64,
    ) -> Result<(KeyedWrite, KeyedWriteSeqs)> {
        rb_types::validate_request_id(&key.id)?;
        self.insert_with_receipt(
            note,
            embedding,
            Intent::Decision(supersedes),
            Some((key, now)),
        )
    }

    /// Commit an ordinary hook insert and its actual survivor in one transaction.
    pub fn insert_hook(
        &self,
        note: &MemoryNote,
        embedding: Option<&[f32]>,
        supersedes: Option<(&MemoryId, bool)>,
    ) -> Result<(KeyedWrite, KeyedWriteSeqs)> {
        self.insert_with_receipt(note, embedding, Intent::Remember(supersedes), None)
    }

    fn insert_with_receipt(
        &self,
        note: &MemoryNote,
        embedding: Option<&[f32]>,
        intent: Intent<'_>,
        request: Option<(&RequestKey, i64)>,
    ) -> Result<(KeyedWrite, KeyedWriteSeqs)> {
        if let Intent::Remember(Some((old, _))) | Intent::Decision(Some(old)) = intent {
            if note.id == *old {
                return Err(Error::InvalidArgument(
                    "a memory cannot supersede itself".to_string(),
                ));
            }
        }
        rb_types::validate_importance(note.importance)?;
        rb_types::validate_confidence(note.confidence)?;
        for anchor in &note.anchors {
            anchor.validate()?;
        }
        immediate_tx(&self.conn, || {
            if let Some((key, now)) = request {
                let record = self.request_record(&note.namespace, &key.id, now)?;
                // A raced decision replay is read-only, even for unrelated expired IDs.
                if record.is_none() || matches!(intent, Intent::Remember(_)) {
                    self.prune_request_ledger_in_tx(now)?;
                }
                if let Some(record) = record {
                    return Ok((KeyedWrite::Replay(record.replay(key)?), None));
                }
            }
            let seqs = match intent {
                Intent::Remember(Some((old, allow))) => {
                    self.insert_superseding_tx_body(note, embedding, old, allow, true)?
                }
                Intent::Remember(None) => {
                    self.insert_replacement_tx_body(note, embedding, None, true)?
                }
                Intent::Decision(expected) => {
                    let key =
                        rb_types::normalize_choice_key(note.choice_key.as_deref().ok_or_else(
                            || Error::InvalidArgument("decision requires a choice key".into()),
                        )?)?;
                    let holder = self.choice_holder(&note.namespace, &key)?;
                    match (expected, &holder) {
                        (None, None) => {}
                        (None, Some(n)) => {
                            return Err(Error::ChoiceKeyConflict {
                                key,
                                holder: n.id.clone(),
                            })
                        }
                        (Some(id), Some(n))
                            if *id == n.id
                                && !n.human_curated
                                && !n.is_quarantined()
                                && !n.below_recall_confidence_floor() => {}
                        _ => {
                            return Err(Error::StalePlan(
                                "decision holder changed or is protected".into(),
                            ))
                        }
                    }
                    self.insert_replacement_tx_body(note, embedding, holder.as_ref(), true)?
                }
            };
            // Readers can answer replays immediately after commit. Never expose an
            // intermediate id, even if the first caller loses its response.
            let mut survivor = note.id.clone();
            let mut collapses = Vec::new();
            if matches!(intent, Intent::Remember(_))
                && note.origin_source.as_deref() == Some("hook")
                && embedding.is_some()
            {
                let ns = &note.namespace;
                for (candidate, _) in self.equivalent_duplicates(
                    ns,
                    &note.id,
                    Self::HOOK_NEAR_DUP_THRESHOLD,
                    Self::HOOK_NEAR_DUP_LIMIT,
                    DuplicateIntent::Hook,
                )? {
                    if let Some(receipt) = self.supersede_duplicate_tx_body(
                        ns,
                        &candidate,
                        &survivor,
                        DuplicateIntent::Hook,
                        Self::HOOK_NEAR_DUP_THRESHOLD,
                    )? {
                        survivor = receipt.survivor.clone();
                        collapses.push(receipt);
                        break; // The survivor now has a predecessor.
                    }
                }
            }
            if let Some((key, now)) = request {
                let inserted = self
                    .conn
                    .execute(
                        "INSERT INTO remember_requests
                       (namespace, request_id, memory_id, args_digest, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                        rusqlite::params![
                            note.namespace.as_db_string(),
                            key.id,
                            survivor.to_string(),
                            key.args_digest,
                            now
                        ],
                    )
                    .map_err(storage_err)?;
                if inserted != 1 {
                    return Err(Error::Storage("write did not record its receipt".into()));
                }
            }
            let outcome = if survivor == note.id {
                KeyedWrite::Stored
            } else {
                KeyedWrite::Collapsed(survivor)
            };
            Ok((outcome, Some((seqs.0, seqs.1, collapses))))
        })
    }

    /// Forget request ids first used more than the retention window before
    /// `now`. Returns how many rows were dropped. Never touches a memory.
    pub fn prune_request_ledger(&self, now: i64) -> Result<u64> {
        immediate_tx(&self.conn, || self.prune_request_ledger_in_tx(now))
    }

    fn prune_request_ledger_in_tx(&self, now: i64) -> Result<u64> {
        let dropped = self
            .conn
            .execute(
                "DELETE FROM remember_requests WHERE created_at < ?1",
                rusqlite::params![now - REQUEST_ID_RETENTION_SECS],
            )
            .map_err(storage_err)?;
        Ok(dropped as u64)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use rb_types::MemoryType;

    const DAY: i64 = 86_400;
    const NOW: i64 = 1_800_000_000;

    fn store() -> SqliteStore {
        SqliteStore::open_in_memory(4).unwrap()
    }

    fn note(ns: &Namespace, content: &str) -> MemoryNote {
        MemoryNote::new(ns.clone(), content.to_string(), MemoryType::Insight, 5)
    }

    fn key(id: &str, args: &str) -> RequestKey {
        RequestKey::new(id.to_string(), args.as_bytes()).unwrap()
    }

    fn count(store: &SqliteStore, ns: &Namespace) -> i64 {
        store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE namespace = ?1",
                rusqlite::params![ns.as_db_string()],
                |r| r.get(0),
            )
            .unwrap()
    }

    #[test]
    fn keyed_writes_stamp_membership_at_insert_and_handoff() {
        let s = store();
        let ns = Namespace::Project("req".into());
        let mut old = note(&ns, "old");
        old.created_at = chrono::Utc::now() - chrono::Duration::days(1);
        let mut new = note(&ns, "new");
        new.created_at = old.created_at;
        let before = chrono::Utc::now().timestamp();
        s.insert_memory_keyed(&old, None, None, &key("first", "a"), before)
            .unwrap();
        s.insert_memory_keyed(
            &new,
            None,
            Some((&old.id, false)),
            &key("next", "b"),
            before,
        )
        .unwrap();
        let stored = s.get_memory(&old.id).unwrap().unwrap();
        assert!(stored.created_at.timestamp() >= before);
        assert_eq!(
            stored.archived_at,
            Some(s.get_memory(&new.id).unwrap().unwrap().created_at)
        );
    }

    #[test]
    fn first_use_stores_and_an_identical_repeat_replays() {
        let s = store();
        let ns = Namespace::Project("req".into());
        let first = note(&ns, "the decision");
        let (outcome, seqs) = s
            .insert_memory_keyed(&first, None, None, &key("r1", "a"), NOW)
            .unwrap();
        assert_eq!(outcome, KeyedWrite::Stored);
        assert!(seqs.is_some());

        let second = note(&ns, "the decision");
        let (outcome, seqs) = s
            .insert_memory_keyed(&second, None, None, &key("r1", "a"), NOW + 5)
            .unwrap();
        assert_eq!(outcome, KeyedWrite::Replay(first.id.clone()));
        assert!(seqs.is_none());
        assert_eq!(count(&s, &ns), 1);
        assert!(s.get_memory(&second.id).unwrap().is_none());
    }

    #[test]
    fn ledger_insert_failure_rolls_back_the_memory_supersede_and_oplog() {
        let s = store();
        let ns = Namespace::Project("req".into());
        let old = note(&ns, "original");
        let replacement = note(&ns, "replacement");
        let k = key("sup", "replacement arguments");
        s.insert_memory(&old, None).unwrap();
        let original_seq = s.latest_oplog_seq_for(&old.id).unwrap().unwrap();

        // Fail at the last write, after the insert and supersede have run.
        s.conn
            .execute_batch(
                "CREATE TEMP TRIGGER fail_ledger_insert BEFORE INSERT ON remember_requests
                 BEGIN SELECT RAISE(ABORT, 'injected ledger failure'); END;",
            )
            .unwrap();
        let err = s
            .insert_memory_keyed(&replacement, None, Some((&old.id, false)), &k, NOW)
            .unwrap_err();
        assert!(
            matches!(err, Error::Storage(ref msg) if msg.contains("injected ledger failure")),
            "unexpected failure: {err:?}"
        );
        assert!(s.get_memory(&replacement.id).unwrap().is_none());
        assert!(s.latest_oplog_seq_for(&replacement.id).unwrap().is_none());
        let original = s.get_memory(&old.id).unwrap().unwrap();
        assert!(original.archived_at.is_none());
        assert!(original.superseded_by.is_none());
        assert_eq!(s.latest_oplog_seq_for(&old.id).unwrap(), Some(original_seq));
        assert!(s.request_record(&ns, &k.id, NOW).unwrap().is_none());

        s.conn
            .execute_batch("DROP TRIGGER fail_ledger_insert")
            .unwrap();
        let (outcome, _) = s
            .insert_memory_keyed(&replacement, None, Some((&old.id, false)), &k, NOW)
            .unwrap();
        assert_eq!(outcome, KeyedWrite::Stored);
    }

    #[test]
    fn replay_at_the_retention_boundary_does_not_extend_the_window() {
        let s = store();
        let ns = Namespace::Project("req".into());
        let original = note(&ns, "original");
        let retry = note(&ns, "original");
        let k = key("r1", "original arguments");
        let boundary = NOW + 30 * DAY;
        s.insert_memory_keyed(&original, None, None, &k, NOW)
            .unwrap();

        assert_eq!(s.prune_request_ledger(boundary).unwrap(), 0);
        let (outcome, _) = s
            .insert_memory_keyed(&retry, None, None, &k, boundary)
            .unwrap();
        assert_eq!(outcome, KeyedWrite::Replay(original.id.clone()));

        let (outcome, _) = s
            .insert_memory_keyed(&retry, None, None, &k, boundary + 1)
            .unwrap();
        assert_eq!(outcome, KeyedWrite::Stored);
        assert_eq!(count(&s, &ns), 2);
    }

    #[test]
    fn decision_expiry_rechecks_ownership_and_replay_does_not_extend_the_window() {
        let s = store();
        let ns = Namespace::Global;
        let mut a = note(&ns, "old");
        a.choice_key = Some("runtime".into());
        let mut b = note(&ns, "new");
        b.choice_key.clone_from(&a.choice_key);
        let create = key("a", "create");
        let replace = key("b", "replace");
        let boundary = NOW + 30 * DAY;
        s.insert_memory_keyed(
            &note(&ns, "earlier"),
            None,
            None,
            &key("aged", "prior"),
            NOW - 1,
        )
        .unwrap();
        s.insert_decision(&a, None, None, &create, NOW).unwrap();
        s.insert_decision(&b, None, Some(&a.id), &replace, NOW)
            .unwrap();
        let seq = s.last_oplog_seq().unwrap();
        for (note, old, k) in [(&a, None, &create), (&b, Some(&a.id), &replace)] {
            assert_eq!(
                s.insert_decision(note, None, old, k, boundary).unwrap(),
                (KeyedWrite::Replay(note.id.clone()), None)
            );
            assert!(s
                .request_record(&ns, &k.id, boundary + 1)
                .unwrap()
                .is_none());
        }
        assert!(
            matches!(s.insert_decision(&a, None, None, &create, boundary + 1),
            Err(Error::ChoiceKeyConflict { holder, .. }) if holder == b.id)
        );
        assert!(matches!(
            s.insert_decision(&b, None, Some(&a.id), &replace, boundary + 1),
            Err(Error::StalePlan(_))
        ));
        assert_eq!(s.last_oplog_seq().unwrap(), seq);
        // Replays and refusals must not even prune another receipt under lock.
        assert_eq!(s.prune_request_ledger(boundary).unwrap(), 1);
    }

    #[test]
    fn different_arguments_under_the_same_id_are_rejected_and_store_nothing() {
        let s = store();
        let ns = Namespace::Project("req".into());
        let first = note(&ns, "original");
        s.insert_memory_keyed(&first, None, None, &key("r1", "a"), NOW)
            .unwrap();
        let err = s
            .insert_memory_keyed(&note(&ns, "changed"), None, None, &key("r1", "b"), NOW)
            .unwrap_err();
        assert!(matches!(
            err,
            Error::RequestIdReused { request_id, memory_id }
                if request_id == "r1" && memory_id.as_ref() == Some(&first.id)
        ));
        assert_eq!(count(&s, &ns), 1);
        assert_eq!(
            s.get_memory(&first.id).unwrap().unwrap().content,
            "original"
        );
    }

    #[test]
    fn the_same_id_is_independent_across_namespaces() {
        let s = store();
        let a = Namespace::Project("a".into());
        let b = Namespace::Project("b".into());
        for ns in [&a, &b] {
            let (outcome, _) = s
                .insert_memory_keyed(&note(ns, "x"), None, None, &key("r1", "a"), NOW)
                .unwrap();
            assert_eq!(outcome, KeyedWrite::Stored);
        }
        assert_eq!(count(&s, &a), 1);
        assert_eq!(count(&s, &b), 1);
    }

    #[test]
    fn a_replayed_supersede_archives_the_target_once() {
        let s = store();
        let ns = Namespace::Project("req".into());
        let old = note(&ns, "old truth");
        s.insert_memory(&old, None).unwrap();
        let new = note(&ns, "new truth");
        let k = key("sup", "a");
        let (outcome, seqs) = s
            .insert_memory_keyed(&new, None, Some((&old.id, false)), &k, NOW)
            .unwrap();
        assert_eq!(outcome, KeyedWrite::Stored);
        assert!(seqs.unwrap().1.is_some(), "the supersede was logged");
        let oplog_rows = |s: &SqliteStore| -> i64 {
            s.conn
                .query_row("SELECT COUNT(*) FROM memory_oplog", [], |r| r.get(0))
                .unwrap()
        };
        let before = oplog_rows(&s);

        let (outcome, _) = s
            .insert_memory_keyed(
                &note(&ns, "new truth"),
                None,
                Some((&old.id, false)),
                &k,
                NOW,
            )
            .unwrap();
        assert_eq!(outcome, KeyedWrite::Replay(new.id.clone()));
        assert_eq!(count(&s, &ns), 2, "one target and one replacement");
        let archived = s.get_memory(&old.id).unwrap().unwrap();
        assert_eq!(archived.superseded_by, Some(new.id.clone()));
        assert_eq!(
            oplog_rows(&s),
            before,
            "a replay appends nothing to the oplog"
        );
    }

    #[test]
    fn a_replay_after_the_memory_was_archived_names_the_original() {
        let s = store();
        let ns = Namespace::Project("req".into());
        let first = note(&ns, "kept then archived");
        let k = key("r1", "a");
        s.insert_memory_keyed(&first, None, None, &k, NOW).unwrap();
        s.archive_memory(&first.id).unwrap();
        let (outcome, _) = s
            .insert_memory_keyed(&note(&ns, "kept then archived"), None, None, &k, NOW)
            .unwrap();
        assert_eq!(outcome, KeyedWrite::Replay(first.id));
        assert_eq!(count(&s, &ns), 1);
    }

    #[test]
    fn a_failed_first_attempt_leaves_the_id_unused() {
        let s = store();
        let ns = Namespace::Project("req".into());
        let mut bad = note(&ns, "bad importance");
        bad.importance = 0;
        let k = key("r2", "a");
        assert!(s.insert_memory_keyed(&bad, None, None, &k, NOW).is_err());
        assert!(s.request_record(&ns, "r2", NOW).unwrap().is_none());

        // A supersede refused inside the transaction rolls the ledger row back too.
        let mut curated = note(&ns, "curated");
        curated.human_curated = true;
        s.insert_memory(&curated, None).unwrap();
        let refused = s.insert_memory_keyed(
            &note(&ns, "replacement"),
            None,
            Some((&curated.id, false)),
            &k,
            NOW,
        );
        assert!(matches!(refused, Err(Error::StalePlan(_))));
        assert!(s.request_record(&ns, "r2", NOW).unwrap().is_none());

        let good = note(&ns, "corrected");
        let (outcome, _) = s
            .insert_memory_keyed(&good, None, None, &key("r2", "b"), NOW)
            .unwrap();
        assert_eq!(outcome, KeyedWrite::Stored);
    }

    #[test]
    fn an_expired_id_is_forgotten_by_lookup_before_any_prune_runs() {
        let s = store();
        let ns = Namespace::Project("req".into());
        let aged = note(&ns, "old");
        s.insert_memory_keyed(&aged, None, None, &key("aged", "a"), NOW - 31 * DAY)
            .unwrap();
        // No prune has run: the row is still in the table.
        let rows: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM remember_requests", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        assert!(s.request_record(&ns, "aged", NOW).unwrap().is_none());
        assert!(
            s.request_record(&ns, "aged", NOW - 2 * DAY)
                .unwrap()
                .is_some(),
            "still honored inside its window"
        );
    }

    #[test]
    fn keyed_hook_and_ordinary_hook_keep_guarded_pairs_in_both_orders() {
        for keyed in [false, true] {
            for reverse in [false, true] {
                for case in 0..5 {
                    let s = store();
                    let ns = Namespace::Project("matrix".into());
                    let v = [1., 0., 0., 0.];
                    let mut left = note(&ns, "retry checkout at most three times");
                    left.origin_source = Some("hook".into());
                    left.session_id = Some("dev".into());
                    let mut right = left.clone();
                    right.id = MemoryId::new();
                    match case {
                        0 => right.session_id = Some("prod".into()),
                        1 => right.content = "never retry checkout".into(),
                        2 => {
                            left.tags.push("confirmed-decision".into());
                            right.tags = left.tags.clone();
                        }
                        3 => right.confidence = 0.6,
                        _ => {}
                    }
                    let (a, b) = if reverse {
                        (&right, &left)
                    } else {
                        (&left, &right)
                    };
                    s.insert_memory(a, Some(&v)).unwrap();
                    if case == 4 {
                        let x = note(&ns, "external dispute");
                        s.insert_memory(&x, None).unwrap();
                        s.add_link(&MemoryLink {
                            source_id: a.id.clone(),
                            target_id: x.id,
                            link_type: rb_types::LinkType::Contradicts,
                            strength: 1.,
                            reason: "similar".into(),
                            created_at: chrono::Utc::now(),
                        })
                        .unwrap();
                    }
                    let before = s.last_oplog_seq().unwrap();
                    if keyed {
                        let key = key("guarded", "args");
                        let write = || s.insert_memory_keyed(b, Some(&v), None, &key, NOW);
                        let (outcome, receipt) = write().unwrap();
                        assert_eq!(outcome, KeyedWrite::Stored);
                        assert!(receipt.unwrap().2.is_empty());
                        assert_eq!(write().unwrap(), (KeyedWrite::Replay(b.id.clone()), None));
                    } else {
                        let (outcome, receipt) = s.insert_hook(b, Some(&v), None).unwrap();
                        assert_eq!(outcome, KeyedWrite::Stored);
                        assert!(receipt.unwrap().2.is_empty());
                    }
                    assert_eq!(s.last_oplog_seq().unwrap(), before + 1);
                    assert_eq!(s.near_duplicates(&ns, &a.id, 0.97, 8).unwrap()[0].0, b.id);
                    let both = [a.id.clone(), b.id.clone()];
                    let contested = s.active_contradicts(&ns, &both).unwrap();
                    assert_eq!(contested.contains(&a.id), case == 4);
                    let hits = s.keyword_search(&ns, "checkout", 8).unwrap();
                    for id in both {
                        let current = s.get_memory(&id).unwrap().unwrap();
                        assert!(current.archived_at.is_none() && current.superseded_by.is_none());
                        assert!(hits.contains(&id));
                    }
                }
            }
        }
    }
    #[test]
    fn keyed_hook_survivor_is_committed_with_the_ledger() {
        let s = store();
        let ns = Namespace::Project("req".into());
        let mut written = note(&ns, "kept");
        written.origin_source = Some("hook".into());
        let mut survivor = written.clone();
        survivor.id = MemoryId::new();
        survivor.human_curated = true;
        let vector = [1., 0., 0., 0.];
        s.insert_memory(&survivor, Some(&vector)).unwrap();
        let k = key("r1", "a");
        let write = || s.insert_memory_keyed(&written, Some(&vector), None, &k, NOW);
        let before = s.last_oplog_seq().unwrap();
        s.conn.execute_batch("CREATE TEMP TRIGGER fail_ledger BEFORE INSERT ON remember_requests BEGIN SELECT RAISE(ABORT, 'ledger failed'); END").unwrap();
        assert!(write().is_err());
        assert_eq!(s.last_oplog_seq().unwrap(), before);
        assert!(s.request_record(&ns, "r1", NOW).unwrap().is_none());
        assert!(s.get_memory(&written.id).unwrap().is_none());
        s.conn.execute_batch("DROP TRIGGER fail_ledger").unwrap();
        let (outcome, seqs) = write().unwrap();
        assert_eq!(outcome, KeyedWrite::Collapsed(survivor.id.clone()));
        let (created, superseded, collapses) = seqs.unwrap();
        assert!(superseded.is_none());
        assert_eq!(collapses.len(), 1);
        assert_eq!(collapses[0].archived, written.id);
        assert_eq!(collapses[0].survivor, survivor.id);
        assert!(collapses[0].seq > created);
        assert_eq!(
            s.get_memory(&written.id).unwrap().unwrap().superseded_by,
            Some(survivor.id.clone())
        );
        let after = s.last_oplog_seq().unwrap();
        assert_eq!(write().unwrap(), (KeyedWrite::Replay(survivor.id), None));
        assert_eq!(s.last_oplog_seq().unwrap(), after);
        let mut third = written.clone();
        third.id = MemoryId::new();
        let write_third =
            || s.insert_memory_keyed(&third, Some(&vector), None, &key("r2", "a"), NOW);
        let (outcome, seqs) = write_third().unwrap();
        assert_eq!(outcome, KeyedWrite::Stored);
        assert!(seqs.unwrap().2.is_empty());
        assert_eq!(
            write_third().unwrap(),
            (KeyedWrite::Replay(third.id.clone()), None)
        );
    }

    #[test]
    fn prune_keeps_a_ten_day_row_drops_a_thirty_one_day_row_and_keeps_memories() {
        let s = store();
        let ns = Namespace::Project("req".into());
        let recent = note(&ns, "ten days old");
        let aged = note(&ns, "thirty-one days old");
        s.insert_memory_keyed(&recent, None, None, &key("recent", "a"), NOW - 10 * DAY)
            .unwrap();
        s.insert_memory_keyed(&aged, None, None, &key("aged", "a"), NOW - 31 * DAY)
            .unwrap();

        assert_eq!(s.prune_request_ledger(NOW).unwrap(), 1);
        assert!(s.request_record(&ns, "recent", NOW).unwrap().is_some());
        assert!(s.request_record(&ns, "aged", NOW).unwrap().is_none());
        assert!(
            s.get_memory(&aged.id).unwrap().is_some(),
            "memory outlives its id"
        );

        // Within the window the id still replays; once forgotten it is a first use.
        let (outcome, _) = s
            .insert_memory_keyed(
                &note(&ns, "ten days old"),
                None,
                None,
                &key("recent", "a"),
                NOW,
            )
            .unwrap();
        assert_eq!(outcome, KeyedWrite::Replay(recent.id));
        let (outcome, _) = s
            .insert_memory_keyed(&note(&ns, "again"), None, None, &key("aged", "z"), NOW)
            .unwrap();
        assert_eq!(outcome, KeyedWrite::Stored);
    }
}
