//! Read-only observability aggregation (doctor/stats PRD): the queries behind
//! `rusty-brain stats`/`status`. Inherent-impl module like `oplog.rs` — these
//! run on the daemon's READ pool, never through the `Store` trait the engine
//! writes with, so the stats path issues zero writer ops (W1.8) by
//! construction. Counts and ids only — never memory content.

use super::internal::*;
use super::*;
use crate::error::storage_err;
use rb_types::{FeedbackTotals, GrowthBucket, MemoryStats, TopRecalled};

/// Read `meta.embedding_model` from `db_path` over a plain READ-ONLY SQLite
/// open — no migrations, no writer, no file creation — so `rusty-brain doctor`
/// can compare the DB's recorded model identity against the configured
/// provider even while a daemon owns the DB, or when the daemon refuses to
/// start on a model mismatch (the W0.2 fail-closed contract this check
/// diagnoses). A missing or unreadable database is an error; a database
/// without the stamp (legacy) is `Ok(None)`.
pub fn read_meta_embedding_model(db_path: &std::path::Path) -> Result<Option<String>> {
    let conn =
        rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| Error::Storage(format!("read-only open {}: {e}", db_path.display())))?;
    meta_value(&conn, "embedding_model")
}

/// Decode one `(count_a, count_b)` aggregate row.
fn two_counts(row: &rusqlite::Row<'_>) -> rusqlite::Result<(u64, u64)> {
    Ok((
        row.get::<_, i64>(0)?.max(0) as u64,
        row.get::<_, i64>(1)?.max(0) as u64,
    ))
}

fn count_query(
    conn: &rusqlite::Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<u64> {
    conn.query_row(sql, params, |r| r.get::<_, i64>(0))
        .map(|n| n.max(0) as u64)
        .map_err(|e| Error::Storage(e.to_string()))
}

impl SqliteStore {
    /// Logical SQLite main-database allocation, including free pages and indexes.
    /// Works in memory; excludes WAL, process RSS and physical filesystem usage.
    pub fn logical_size_bytes(&self) -> Result<u64> {
        self.conn
            .query_row(
                "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()",
                [],
                |row| row.get(0),
            )
            .map_err(storage_err)
    }

    /// Compute the namespace-scoped value/health aggregate for `ns`
    /// (doctor/stats PRD). Pure reads — safe on a read-pool connection; the
    /// caller supplies the bounded `window_days`, the CURRENT
    /// `(model, input_version)` embedding stamp (for the re-embed backlog),
    /// and the `top_limit` bound on the top-recalled list.
    pub fn namespace_stats(
        &self,
        ns: &Namespace,
        window_days: u32,
        model: &str,
        input_version: &str,
        top_limit: usize,
        retention: Option<&rb_types::RetentionPolicy>,
    ) -> Result<MemoryStats> {
        let ns_str = ns.as_db_string();
        let cutoff = chrono::Utc::now().timestamp() - i64::from(window_days) * 86_400;

        let (live, archived) = self
            .conn
            .query_row(
                "SELECT COUNT(*) FILTER (WHERE archived_at IS NULL),
                        COUNT(*) FILTER (WHERE archived_at IS NOT NULL)
                 FROM memories WHERE namespace = ?1",
                rusqlite::params![ns_str],
                two_counts,
            )
            .map_err(|e| Error::Storage(e.to_string()))?;

        // The vec0 index is one table for the whole DB (DOC-1 ops number).
        let vectors = count_query(&self.conn, "SELECT COUNT(*) FROM memory_vectors", [])?;

        let (helpful, wrong, stale) = self
            .conn
            .query_row(
                "SELECT COUNT(*) FILTER (WHERE kind = 'helpful'),
                        COUNT(*) FILTER (WHERE kind = 'wrong'),
                        COUNT(*) FILTER (WHERE kind = 'stale')
                 FROM memory_feedback WHERE namespace = ?1",
                rusqlite::params![ns_str],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?.max(0) as u64,
                        row.get::<_, i64>(1)?.max(0) as u64,
                        row.get::<_, i64>(2)?.max(0) as u64,
                    ))
                },
            )
            .map_err(|e| Error::Storage(e.to_string()))?;

        let (total_accesses, accessed_in_window) = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(access_count), 0),
                        COUNT(*) FILTER (WHERE archived_at IS NULL
                                           AND last_accessed_at >= ?2)
                 FROM memories WHERE namespace = ?1",
                rusqlite::params![ns_str, cutoff],
                two_counts,
            )
            .map_err(|e| Error::Storage(e.to_string()))?;

        let top_recalled = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT memory_id, access_count FROM memories
                     WHERE namespace = ?1 AND archived_at IS NULL AND access_count > 0
                     ORDER BY access_count DESC, memory_id ASC
                     LIMIT ?2",
                )
                .map_err(|e| Error::Storage(e.to_string()))?;
            let mut rows = stmt
                .query(rusqlite::params![
                    ns_str,
                    i64::try_from(top_limit).unwrap_or(i64::MAX)
                ])
                .map_err(|e| Error::Storage(e.to_string()))?;
            let mut out = Vec::new();
            while let Some(row) = rows.next().map_err(|e| Error::Storage(e.to_string()))? {
                let id: String = row.get(0).map_err(|e| Error::Storage(e.to_string()))?;
                let count: i64 = row.get(1).map_err(|e| Error::Storage(e.to_string()))?;
                out.push(TopRecalled {
                    id: parse_id(&id)?,
                    access_count: count.max(0) as u64,
                });
            }
            out
        };

        let never_recalled_live = count_query(
            &self.conn,
            "SELECT COUNT(*) FROM memories
             WHERE namespace = ?1 AND archived_at IS NULL AND access_count = 0",
            rusqlite::params![ns_str],
        )?;

        // Distinct memories with an active contradicts link whose BOTH
        // endpoints are active and in `ns` — the aggregate twin of
        // `active_contradicts` (Feature C), with the same namespace-purity
        // reasoning: `memory_links` carries no namespace and permits
        // cross-namespace edges, so both endpoints are scoped explicitly.
        let contested = count_query(
            &self.conn,
            "SELECT COUNT(*) FROM (
               SELECT l.source_id AS local FROM memory_links l
                 JOIN memories far ON far.memory_id = l.target_id
                 JOIN memories loc ON loc.memory_id = l.source_id
               WHERE l.link_type = 'contradicts'
                 AND far.archived_at IS NULL AND loc.archived_at IS NULL
                 AND far.namespace = ?1 AND loc.namespace = ?1
               UNION
               SELECT l.target_id AS local FROM memory_links l
                 JOIN memories far ON far.memory_id = l.source_id
                 JOIN memories loc ON loc.memory_id = l.target_id
               WHERE l.link_type = 'contradicts'
                 AND far.archived_at IS NULL AND loc.archived_at IS NULL
                 AND far.namespace = ?1 AND loc.namespace = ?1
             )",
            rusqlite::params![ns_str],
        )?;

        // Review-queue tier-3 trend (PRD 2026-07-02 REV-4): live rows below
        // the review bound (exclusive). Shares the constant with the review
        // queue's low-confidence tier; the
        // `low_confidence_gauge_agrees_with_the_review_queue_tier` drift test
        // pins the agreement.
        let low_confidence_live = count_query(
            &self.conn,
            "SELECT COUNT(*) FROM memories
             WHERE namespace = ?1 AND archived_at IS NULL AND confidence < ?2",
            rusqlite::params![ns_str, f64::from(rb_types::REVIEW_LOW_CONFIDENCE_BOUND)],
        )?;

        let created_per_day = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT strftime('%Y-%m-%d', created_at, 'unixepoch') AS day, COUNT(*)
                     FROM memories
                     WHERE namespace = ?1 AND created_at >= ?2
                     GROUP BY day ORDER BY day ASC",
                )
                .map_err(|e| Error::Storage(e.to_string()))?;
            let mut rows = stmt
                .query(rusqlite::params![ns_str, cutoff])
                .map_err(|e| Error::Storage(e.to_string()))?;
            let mut out = Vec::new();
            while let Some(row) = rows.next().map_err(|e| Error::Storage(e.to_string()))? {
                let day: String = row.get(0).map_err(|e| Error::Storage(e.to_string()))?;
                let count: i64 = row.get(1).map_err(|e| Error::Storage(e.to_string()))?;
                out.push(GrowthBucket {
                    day,
                    count: count.max(0) as u64,
                });
            }
            out
        };

        // Namespace-scoped re-embed backlog: same staleness predicate as the
        // cross-namespace `memories_for_reembed` scan (P5 Feature A).
        let reembed_pending = count_query(
            &self.conn,
            "SELECT COUNT(*) FROM memories
             WHERE namespace = ?1 AND archived_at IS NULL
               AND (embedding_model <> ?2 OR embedding_input_version <> ?3)",
            rusqlite::params![ns_str, model, input_version],
        )?;

        let db_path = self.conn.path().unwrap_or("").to_string();
        let wal_bytes = if db_path.is_empty() {
            0
        } else {
            std::fs::metadata(format!("{db_path}-wal"))
                .map(|m| m.len())
                .unwrap_or(0)
        };

        // RET-4 visibility: computed before `ns_str` moves into the struct.
        let retention_eligible = retention
            .map(|policy| self.retention_eligible_count(ns, policy))
            .transpose()?;
        let last_forget_at = last_forget_at(&self.conn, &ns_str)?;

        Ok(MemoryStats {
            namespace: ns_str,
            window_days,
            db_path,
            live,
            archived,
            vectors,
            wal_bytes,
            db_embedding_model: meta_value(&self.conn, "embedding_model")?,
            feedback: FeedbackTotals {
                helpful,
                wrong,
                stale,
            },
            total_accesses,
            accessed_in_window,
            top_recalled,
            never_recalled_live,
            contested,
            low_confidence_live,
            created_per_day,
            reembed_pending,
            // RET-4 visibility: apply-mode eligible count under the daemon's
            // policy (None = no [retention] configured — distinguishable from
            // "0 eligible"), via the SAME candidate WHERE the sweep executes;
            // last-forget is the bulk `retention_sweep` oplog row (reported
            // even without a live policy — history is history).
            retention_eligible,
            last_forget_at,
        })
    }

    /// Read-time corpus snapshot for `ns` (Vikunja #62): ONE aggregate query
    /// deriving the fingerprint a recall outcome was computed against — row
    /// count (all states), MAX(oplog seq) over this namespace plus global admin
    /// mutations, and MAX(updated_at) (unix seconds). Generation uses the
    /// OPLOG, not `MAX(rowid)` (PR #89 review): ranking-input writes —
    /// feedback (confidence), importance recalibration, vector updates —
    /// bump the oplog but deliberately leave `updated_at` alone, so a
    /// rowid+updated_at pair could pin two corpus states that rank
    /// differently to the same fingerprint; every mutating path logs an
    /// oplog row transactionally, and `idx_oplog_ns_seq` keeps the MAX
    /// cheap. Pure read, no schema change: safe on the read pool. See
    /// `rb_types::CorpusSnapshot`.
    pub fn corpus_snapshot(&self, ns: &Namespace) -> Result<rb_types::CorpusSnapshot> {
        let ns_str = ns.as_db_string();
        self.conn
            .query_row(
                "SELECT COUNT(*),
                        COALESCE((SELECT MAX(seq) FROM memory_oplog WHERE namespace IN (?1, '')), 0),
                        COALESCE(MAX(updated_at), 0)
                 FROM memories WHERE namespace = ?1",
                rusqlite::params![ns_str],
                |row| {
                    Ok(rb_types::CorpusSnapshot {
                        memories: row.get::<_, i64>(0)?.max(0) as u64,
                        generation: row.get::<_, i64>(1)?.max(0) as u64,
                        last_write_epoch_s: row.get::<_, i64>(2)?,
                    })
                },
            )
            .map_err(|e| Error::Storage(e.to_string()))
    }
}

/// Unix seconds of the namespace's most recent bulk `retention_sweep` oplog
/// row; `None` when no sweep ever ran (retention PRD RET-4).
fn last_forget_at(conn: &rusqlite::Connection, ns_str: &str) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT MAX(at) FROM memory_oplog WHERE op = 'retention_sweep' AND namespace = ?1",
        rusqlite::params![ns_str],
        |r| r.get::<_, Option<i64>>(0),
    )
    .map_err(|e| Error::Storage(e.to_string()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use crate::store::Store as _;
    use crate::SqliteStore;
    use rb_types::{FeedbackKind, LinkType, MemoryLink, MemoryNote, MemoryType, Namespace};

    const DIM: usize = 8;
    const MODEL: &str = "deterministic";
    const INPUT_VERSION: &str = "v2-composite";

    fn open(path: &std::path::Path) -> SqliteStore {
        SqliteStore::open_with_model(path, DIM, MODEL).unwrap()
    }

    /// Insert one active memory stamped with the CURRENT (model, input
    /// version) pair, returning its id.
    fn seed(store: &SqliteStore, ns: &Namespace, content: &str) -> rb_types::MemoryId {
        let mut note = MemoryNote::new(ns.clone(), content.to_string(), MemoryType::Insight, 5);
        note.embedding_model = MODEL.to_string();
        note.embedding_input_version = INPUT_VERSION.to_string();
        let id = note.id.clone();
        store.insert_memory(&note, Some(&[0.1f32; DIM])).unwrap();
        id
    }

    #[test]
    fn logical_size_bytes_counts_whole_pages_and_grows_with_writes() {
        let store = SqliteStore::open_in_memory(DIM).unwrap();
        let page_size: u64 = store
            .conn
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .unwrap();
        let empty = store.logical_size_bytes().unwrap();
        assert!(empty > 0, "schema pages are allocated even in memory");
        assert_eq!(
            empty % page_size,
            0,
            "allocation is reported in whole pages"
        );

        let ns = Namespace::Project("size".to_string());
        for index in 0..200 {
            seed(
                &store,
                &ns,
                &format!("logical size fixture {index} {}", "x".repeat(200)),
            );
        }
        let grown = store.logical_size_bytes().unwrap();
        assert!(
            grown > empty,
            "inserted rows must allocate more pages: {empty} -> {grown}"
        );
        assert_eq!(grown % page_size, 0);
    }

    #[test]
    fn corpus_snapshot_pins_namespace_state_and_moves_on_every_write() {
        // Vikunja #62: the fingerprint must (a) stay namespace-scoped,
        // (b) move on insert (generation), and (c) move on a same-count
        // update (last write time) — the three components each catch a
        // different mutation class.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rb.db");
        let store = open(&path);
        let ns = Namespace::Project("snap".to_string());
        let other = Namespace::Project("elsewhere".to_string());

        let empty = store.corpus_snapshot(&ns).unwrap();
        assert_eq!(empty.fingerprint(), "0:0:0");

        let a = seed(&store, &ns, "first");
        seed(&store, &other, "other namespace");
        let one = store.corpus_snapshot(&ns).unwrap();
        assert_eq!(one.memories, 1, "namespace-scoped, not whole-DB");
        assert_eq!(one.generation, 1, "rowid-derived generation");
        assert!(one.last_write_epoch_s > 0);
        assert_ne!(empty.fingerprint(), one.fingerprint());

        // Same count, new write: only last_write moves — still a new
        // fingerprint, so same-count rewrites cannot masquerade as the same
        // corpus.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        store
            .update_memory(
                &a,
                &rb_types::MemoryUpdates {
                    importance: Some(6),
                    ..Default::default()
                },
            )
            .unwrap();
        let bumped = store.corpus_snapshot(&ns).unwrap();
        assert_eq!(bumped.memories, 1);
        assert!(
            bumped.last_write_epoch_s > one.last_write_epoch_s,
            "an update must advance last_write ({} -> {})",
            one.last_write_epoch_s,
            bumped.last_write_epoch_s
        );
        assert_ne!(one.fingerprint(), bumped.fingerprint());

        // PR #89 review: ranking-input writes that deliberately leave
        // `updated_at` alone (feedback → confidence) must STILL move the
        // fingerprint — the oplog-based generation catches them now.
        let before = store.corpus_snapshot(&ns).unwrap();
        store
            .record_feedback(&a, rb_types::FeedbackKind::Helpful, None)
            .unwrap();
        let after = store.corpus_snapshot(&ns).unwrap();
        assert!(
            after.generation > before.generation,
            "feedback (confidence) bumps the oplog generation: {} -> {}",
            before.generation,
            after.generation
        );
        assert_ne!(before.fingerprint(), after.fingerprint());
    }

    #[test]
    fn corpus_generation_tracks_global_scrub_and_namespace_rename_without_age_churn() {
        let store = SqliteStore::open_in_memory(DIM).unwrap();
        let ns = Namespace::Project("current".into());
        let other = Namespace::Project("unrelated".into());
        let moved = Namespace::Project("renamed".into());
        let id = seed(&store, &ns,
            "Exception: recovery uses credential AKIAABCDEFGHIJKLMNOP only in the isolated legacy bridge.");
        let before = store.corpus_snapshot(&ns).unwrap();
        let original = store.get_memory(&id).unwrap().unwrap();
        seed(&store, &other, "unrelated activity");
        assert_eq!(
            store.corpus_snapshot(&ns).unwrap(),
            before,
            "ordinary other-namespace writes must not invalidate this corpus"
        );
        store.scrub().unwrap();
        let after = store.corpus_snapshot(&ns).unwrap();
        let scrubbed = store.get_memory(&id).unwrap().unwrap();
        assert!(!scrubbed.content.contains("AKIAABCDEFGHIJKLMNOP"));
        assert_eq!(scrubbed.updated_at, original.updated_at);
        assert_eq!(after.last_write_epoch_s, before.last_write_epoch_s);
        assert_eq!(after.memories, before.memories);
        assert!(
            after.generation > before.generation,
            "global scrub must invalidate pre/post consistency without authored age changes"
        );
        store.rename_namespace(&ns, &moved, false).unwrap();
        assert_eq!(store.corpus_snapshot(&ns).unwrap().memories, 0);
        assert_eq!(store.corpus_snapshot(&moved).unwrap().memories, 1);
        store.rename_namespace(&moved, &ns, false).unwrap();
        let restored = store.corpus_snapshot(&ns).unwrap();
        assert_eq!(restored.memories, after.memories);
        assert_eq!(restored.last_write_epoch_s, after.last_write_epoch_s);
        assert!(
            restored.generation > after.generation,
            "a round-trip rename cannot masquerade as an unchanged read"
        );
    }

    #[test]
    fn namespace_stats_aggregates_counts_feedback_and_recall_signals() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rb.db");
        let store = open(&path);
        let ns = Namespace::Project("stats".to_string());
        let other = Namespace::Project("other".to_string());

        // Three live rows + one archived in `ns`.
        let a = seed(&store, &ns, "a");
        let b = seed(&store, &ns, "b");
        let _c = seed(&store, &ns, "c");
        let dead = seed(&store, &ns, "dead");
        store.archive_memory(&dead).unwrap();
        // A stale-stamped live row (re-embed backlog of 1).
        let mut stale = MemoryNote::new(ns.clone(), "stale".to_string(), MemoryType::Insight, 5);
        stale.embedding_model = MODEL.to_string();
        stale.embedding_input_version = "v1-content".to_string();
        store.insert_memory(&stale, Some(&[0.2f32; DIM])).unwrap();

        // Cross-namespace noise that must NOT leak into `ns` aggregates.
        let x = seed(&store, &other, "x");
        let y = seed(&store, &other, "y");
        store
            .record_feedback(&x, FeedbackKind::Helpful, Some("mallory"))
            .unwrap();
        store
            .add_link(&MemoryLink {
                source_id: x.clone(),
                target_id: y,
                link_type: LinkType::Contradicts,
                strength: 1.0,
                reason: String::new(),
                created_at: chrono::Utc::now(),
            })
            .unwrap();

        // Feedback in `ns`: 2 helpful, 1 wrong, 1 stale.
        store
            .record_feedback(&a, FeedbackKind::Helpful, Some("alice"))
            .unwrap();
        store
            .record_feedback(&a, FeedbackKind::Helpful, None)
            .unwrap();
        store
            .record_feedback(&b, FeedbackKind::Wrong, Some("bob"))
            .unwrap();
        store
            .record_feedback(&b, FeedbackKind::Stale, None)
            .unwrap();

        // Access signal: a recalled 5x, b recalled 2x; c/stale never.
        let now = chrono::Utc::now().timestamp();
        store
            .record_access_bumps(&[
                crate::AccessBump {
                    id: a.clone(),
                    count: 5,
                    last_accessed_at: now,
                },
                crate::AccessBump {
                    id: b.clone(),
                    count: 2,
                    last_accessed_at: now,
                },
            ])
            .unwrap();

        // One active contradicts pair in `ns` -> both endpoints contested.
        store
            .add_link(&MemoryLink {
                source_id: a.clone(),
                target_id: b.clone(),
                link_type: LinkType::Contradicts,
                strength: 1.0,
                reason: "team reversed".to_string(),
                created_at: chrono::Utc::now(),
            })
            .unwrap();

        let stats = store
            .namespace_stats(&ns, 30, MODEL, INPUT_VERSION, 10, None)
            .unwrap();

        assert_eq!(stats.namespace, ns.as_db_string());
        assert_eq!(stats.window_days, 30);
        assert_eq!(stats.live, 4, "3 seeded + 1 stale-stamped live rows");
        assert_eq!(stats.archived, 1);
        // Vector index is one table: 5 ns rows + 2 other-ns rows, minus the
        // archived row's pruned vector.
        assert_eq!(stats.vectors, 6);
        // SQLite reports the resolved path (macOS: /var -> /private/var), so
        // compare canonicalized forms.
        assert_eq!(
            std::path::Path::new(&stats.db_path).canonicalize().unwrap(),
            path.canonicalize().unwrap()
        );
        assert_eq!(stats.db_embedding_model.as_deref(), Some(MODEL));
        assert!(
            stats.wal_bytes > 0,
            "writes leave a non-empty -wal sidecar under WAL mode"
        );

        assert_eq!(stats.feedback.helpful, 2);
        assert_eq!(stats.feedback.wrong, 1);
        assert_eq!(stats.feedback.stale, 1);

        assert_eq!(stats.total_accesses, 7);
        assert_eq!(stats.accessed_in_window, 2);
        assert_eq!(stats.top_recalled.len(), 2);
        assert_eq!(stats.top_recalled[0].id, a);
        assert_eq!(stats.top_recalled[0].access_count, 5);
        assert_eq!(stats.top_recalled[1].id, b);
        assert_eq!(stats.top_recalled[1].access_count, 2);
        assert_eq!(stats.never_recalled_live, 2, "c and the stale row");

        assert_eq!(stats.contested, 2, "both endpoints of the active pair");
        assert_eq!(stats.reembed_pending, 1, "the stale-stamped row only");

        // Growth: everything was created today; buckets stay in-window.
        assert_eq!(stats.created_per_day.len(), 1);
        assert_eq!(
            stats.created_per_day[0].count, 5,
            "all 5 ns rows (incl. archived) were created today"
        );

        // The other namespace sees only its own signals.
        let other_stats = store
            .namespace_stats(&other, 30, MODEL, INPUT_VERSION, 10, None)
            .unwrap();
        assert_eq!(other_stats.live, 2);
        assert_eq!(other_stats.feedback.helpful, 1);
        assert_eq!(other_stats.feedback.wrong, 0);
        assert_eq!(other_stats.contested, 2);
        assert_eq!(other_stats.total_accesses, 0);
    }

    #[test]
    fn namespace_stats_windows_bound_growth_and_access_recency() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rb.db");
        let store = open(&path);
        let ns = Namespace::Project("windowed".to_string());

        // One row created now, one 10 days ago.
        let fresh = seed(&store, &ns, "fresh");
        let mut old = MemoryNote::new(ns.clone(), "old".to_string(), MemoryType::Insight, 5);
        old.embedding_model = MODEL.to_string();
        old.embedding_input_version = INPUT_VERSION.to_string();
        old.created_at = chrono::Utc::now() - chrono::Duration::days(10);
        old.updated_at = old.created_at;
        let old_id = old.id.clone();
        store.insert_memory(&old, Some(&[0.3f32; DIM])).unwrap();

        // `old` was last accessed 10 days ago, `fresh` today.
        let now = chrono::Utc::now().timestamp();
        store
            .record_access_bumps(&[
                crate::AccessBump {
                    id: fresh.clone(),
                    count: 1,
                    last_accessed_at: now,
                },
                crate::AccessBump {
                    id: old_id,
                    count: 3,
                    last_accessed_at: now - 10 * 86_400,
                },
            ])
            .unwrap();

        let stats = store
            .namespace_stats(&ns, 7, MODEL, INPUT_VERSION, 10, None)
            .unwrap();
        assert_eq!(stats.window_days, 7);
        // Growth buckets only cover the 7-day window: the 10-day-old row is out.
        assert_eq!(stats.created_per_day.len(), 1);
        assert_eq!(stats.created_per_day[0].count, 1);
        // Cumulative volume counts everything; the windowed count only `fresh`.
        assert_eq!(stats.total_accesses, 4);
        assert_eq!(stats.accessed_in_window, 1);

        // A wider window sees both buckets, oldest first.
        let wide = store
            .namespace_stats(&ns, 30, MODEL, INPUT_VERSION, 10, None)
            .unwrap();
        assert_eq!(wide.created_per_day.len(), 2);
        assert!(wide.created_per_day[0].day < wide.created_per_day[1].day);
        assert_eq!(wide.accessed_in_window, 2);
    }

    #[test]
    fn namespace_stats_top_recalled_is_bounded_by_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rb.db");
        let store = open(&path);
        let ns = Namespace::Project("bounded".to_string());

        let now = chrono::Utc::now().timestamp();
        let bumps: Vec<crate::AccessBump> = (1..=3)
            .map(|i| crate::AccessBump {
                id: seed(&store, &ns, &format!("m{i}")),
                count: i,
                last_accessed_at: now,
            })
            .collect();
        store.record_access_bumps(&bumps).unwrap();

        let stats = store
            .namespace_stats(&ns, 30, MODEL, INPUT_VERSION, 2, None)
            .unwrap();
        assert_eq!(stats.top_recalled.len(), 2, "LIMIT bounds the list");
        assert_eq!(stats.top_recalled[0].access_count, 3);
        assert_eq!(stats.top_recalled[1].access_count, 2);
    }

    #[test]
    fn read_meta_embedding_model_reads_without_a_writable_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rb.db");
        {
            let store = open(&path);
            let ns = Namespace::Project("meta".to_string());
            seed(&store, &ns, "seed");
        }

        // Doctor's daemon-down path: a plain read-only open, no migrations, no
        // writer — usable while another process owns the DB.
        let model = crate::read_meta_embedding_model(&path).unwrap();
        assert_eq!(model.as_deref(), Some(MODEL));

        // A missing database is an error (doctor checks existence first).
        assert!(crate::read_meta_embedding_model(&dir.path().join("absent.db")).is_err());
    }

    #[test]
    fn read_meta_embedding_model_does_not_create_or_modify_the_db() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rb.db");
        {
            let store = open(&path);
            seed(&store, &Namespace::Global, "seed");
        }
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        let _ = crate::read_meta_embedding_model(&path).unwrap();
        let after = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(before, after, "a read-only open must not touch the file");
    }

    /// DRIFT TEST: the stats `low_confidence_live` gauge (the review-queue
    /// tier-3 trend, PRD 2026-07-02 REV-4) must count exactly what the
    /// review queue's low-confidence tier reports.
    #[test]
    fn low_confidence_gauge_agrees_with_the_review_queue_tier() {
        let store = SqliteStore::open_in_memory(DIM).unwrap();
        let ns = Namespace::Project("stats-low-conf".to_string());

        let mut low = MemoryNote::new(ns.clone(), "shaky".into(), MemoryType::Insight, 5);
        low.confidence = 0.2;
        store.insert_memory(&low, None).unwrap();
        let mut edge = MemoryNote::new(
            ns.clone(),
            "exactly at bound".into(),
            MemoryType::Insight,
            5,
        );
        edge.confidence = 0.4; // the bound is EXCLUSIVE (< 0.4)
        store.insert_memory(&edge, None).unwrap();
        let mut dead = MemoryNote::new(ns.clone(), "archived shaky".into(), MemoryType::Insight, 5);
        dead.confidence = 0.1;
        let dead_id = dead.id.clone();
        store.insert_memory(&dead, None).unwrap();
        store.archive_memory(&dead_id).unwrap();

        let stats = store
            .namespace_stats(&ns, 30, MODEL, INPUT_VERSION, 10, None)
            .unwrap();
        assert_eq!(stats.low_confidence_live, 1, "one live row below the bound");

        let plan = store
            .review_queue(
                &ns,
                &crate::ReviewQueueParams {
                    threshold: 0.95,
                    limit: 50,
                    since: None,
                    extended_reasons: false,
                },
                chrono::Utc::now(),
            )
            .unwrap();
        assert_eq!(
            stats.low_confidence_live, plan.totals.low_confidence,
            "the stats gauge and the review tier share one predicate"
        );
    }
}
