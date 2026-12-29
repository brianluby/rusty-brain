//! Read-only observability aggregation (doctor/stats PRD): the queries behind
//! `rusty-brain stats`/`status`. Inherent-impl module like `oplog.rs` — these
//! run on the daemon's READ pool, never through the `Store` trait the engine
//! writes with, so the stats path issues zero writer ops (W1.8) by
//! construction. Counts and ids only — never memory content.

use super::internal::*;
use super::*;
use crate::error::storage_err;
use rb_types::{FeedbackTotals, GrowthBucket, MemoryStats, ProjectCoverage, TopRecalled};
use std::time::Instant;

/// Only comparable site evidence leaves the reader, never the stored identifier.
#[derive(Debug)]
pub struct ProjectSnapshot {
    pub file_identity: (u64, u64),
    pub site_matches: Option<bool>,
    pub db_model: Option<String>,
    pub db_dimension: Option<usize>,
    pub coverage: Option<ProjectCoverage>,
}

struct ProgressGuard<'a> {
    conn: &'a mut rusqlite::Connection,
    installed: bool,
}

impl ProgressGuard<'_> {
    fn clear(&mut self) -> Result<()> {
        self.conn
            .progress_handler(0, None::<fn() -> bool>)
            .map_err(storage_err)?;
        self.installed = false;
        Ok(())
    }
}

impl Drop for ProgressGuard<'_> {
    fn drop(&mut self) {
        if self.installed {
            // Also restore the pooled connection on unwind.
            let _ = self.clear();
        }
    }
}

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

const OPEN_RECALL: &str = "SELECT revision FROM recall_revision WHERE id = 1";
const CLOSE_RECALL: &str = "SELECT (SELECT revision FROM recall_revision WHERE id = 1),
                                  COUNT(*), COALESCE(MAX(updated_at), 0)
                           FROM memories WHERE namespace = ?1";

/// A timed-out blocking task still owns the reader. Never let an optional
/// probe spend the normal busy timeout holding up the next required read.
struct AuditRead<'a>(&'a rusqlite::Connection);

impl<'a> AuditRead<'a> {
    fn begin(conn: &'a rusqlite::Connection) -> Result<Self> {
        if !conn.is_autocommit() {
            return Err(Error::Storage("audit requires a current read".into()));
        }
        conn.busy_timeout(std::time::Duration::ZERO)
            .map_err(storage_err)?;
        Ok(Self(conn))
    }
}

impl Drop for AuditRead<'_> {
    fn drop(&mut self) {
        // Restore the policy installed at open, also on errors and unwind.
        let _ = self.0.busy_timeout(super::lifecycle::OPEN_BUSY_TIMEOUT);
    }
}

fn checked_revision(row: &rusqlite::Row<'_>) -> rusqlite::Result<u64> {
    let revision = row.get::<_, i64>(0)?;
    if !(0..i64::MAX).contains(&revision) {
        return Err(rusqlite::Error::IntegralValueOutOfRange(0, revision));
    }
    Ok(revision as u64)
}

impl SqliteStore {
    /// Sample fresh metadata and disjoint live-vector counts in one WAL view.
    /// A dropped async caller must also cancel the blocking SQLite scan.
    pub fn project_readiness(
        &mut self,
        ns: &Namespace,
        model: &str,
        input_version: &str,
        deadline: Instant,
        mut cancelled: impl FnMut() -> bool + Send + 'static,
    ) -> Result<ProjectSnapshot> {
        let expired = || Error::Storage("project readiness cancelled".into());
        if Instant::now() >= deadline {
            return Err(expired());
        }
        let file_identity = super::snapshot::connection_identity(&self.conn)?;
        // Only the interrupted statement should stop: leave rollback unimpeded.
        let mut interrupted = false;
        self.conn
            .progress_handler(
                1000,
                Some(move || {
                    if !interrupted && (Instant::now() >= deadline || cancelled()) {
                        interrupted = true;
                        return true;
                    }
                    false
                }),
            )
            .map_err(storage_err)?;
        let mut progress = ProgressGuard {
            conn: &mut self.conn,
            installed: true,
        };
        let conn = &*progress.conn;
        let audit = AuditRead::begin(conn)?;
        let snapshot = super::core::in_read_snapshot(conn, || {
            // Keep the column bare so SQLite checks byte length without fetching overflow pages.
            let stamp = |key: &str| -> Result<Option<String>> {
                conn.query_row(
                    "SELECT (SELECT value FROM meta WHERE key=?1 AND typeof(value)='text'
                             AND octet_length(value) BETWEEN 1 AND 4096)",
                    [key],
                    |r| r.get::<_, Option<String>>(0),
                )
                .map(|s| s.filter(|v| !v.trim().is_empty()))
                .map_err(storage_err)
            };
            let site_matches = stamp("site_id")?.and_then(|site| {
                if site != self.site_id {
                    Some(false)
                } else {
                    uuid::Uuid::parse_str(&site).ok().map(|_| true)
                }
            });
            let db_model = stamp("embedding_model")?;
            let db_dimension = stamp("embedding_dim")?
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|&d| d > 0);
            let mut sample = ProjectSnapshot {
                file_identity,
                site_matches,
                db_model,
                db_dimension,
                coverage: None,
            };
            if Instant::now() >= deadline {
                return Err(expired());
            }
            if site_matches != Some(true)
                || sample.db_model.as_deref() != Some(model)
                || db_dimension != Some(self.embedding_dim)
            {
                return Ok(sample);
            }
            let (live,missing,stale,current) = conn.query_row(
                "SELECT COUNT(*),
                        COUNT(*) FILTER (WHERE v.memory_id IS NULL),
                        COUNT(*) FILTER (WHERE v.memory_id IS NOT NULL AND (m.embedding_model IS NOT ?2 OR m.embedding_input_version IS NOT ?3)),
                        COUNT(*) FILTER (WHERE v.memory_id IS NOT NULL AND m.embedding_model IS ?2 AND m.embedding_input_version IS ?3)
                 FROM memories m LEFT JOIN memory_vectors v
                   ON v.memory_id = m.memory_id AND v.namespace = m.namespace
                 WHERE m.namespace = ?1 AND m.archived_at IS NULL",
                rusqlite::params![ns.as_db_string(),model,input_version],
                |r| Ok((r.get(0)?,r.get::<_,u64>(1)?,r.get(2)?,r.get(3)?)),
            ).map_err(storage_err)?;
            let inconsistent = || Error::Storage("inconsistent project coverage".into());
            let pending = missing.checked_add(stale).ok_or_else(inconsistent)?;
            let coverage = ProjectCoverage {
                live,
                missing,
                stale,
                current,
                pending,
            };
            if !coverage.is_consistent() {
                return Err(inconsistent());
            }
            sample.coverage = Some(coverage);
            Ok(sample)
        });
        drop(audit);
        progress.clear()?;
        let sample = snapshot?;
        if super::snapshot::connection_identity(progress.conn)? != file_identity {
            return Err(Error::Storage(
                "project database changed during probe".into(),
            ));
        }
        if Instant::now() >= deadline {
            return Err(expired());
        }
        Ok(sample)
    }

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
               AND (embedding_model <> ?2 OR embedding_input_version <> ?3
                    OR NOT EXISTS(SELECT 1 FROM memory_vectors v WHERE v.memory_id=memories.memory_id))",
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
            db_file_identity: None,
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

    /// Opening ranked audit: a keyed read of the store-wide revision.
    pub fn recall_revision(&self) -> Result<u64> {
        let _audit = AuditRead::begin(&self.conn)?;
        self.revision_in_view()
    }

    pub(super) fn revision_in_view(&self) -> Result<u64> {
        self.conn
            .prepare_cached(OPEN_RECALL)
            .map_err(storage_err)?
            .query_row([], checked_revision)
            .map_err(storage_err)
    }

    /// Closing ranked audit. One statement samples global revision and scoped
    /// metadata in the same view, including archived memories in the count.
    pub fn recall_snapshot(&self, ns: &Namespace) -> Result<rb_types::CorpusSnapshot> {
        let _audit = AuditRead::begin(&self.conn)?;
        self.conn
            .prepare_cached(CLOSE_RECALL)
            .map_err(storage_err)?
            .query_row([ns.as_db_string()], |row| {
                Ok(rb_types::CorpusSnapshot {
                    generation: checked_revision(row)?,
                    memories: row.get(1)?,
                    last_write_epoch_s: row.get(2)?,
                })
            })
            .map_err(storage_err)
    }

    /// Stable context, not ranked recall: the namespace and global-admin
    /// oplog watermark excludes ordinary foreign writes. It cannot cover
    /// shared FTS ranking, vector-only maintenance or anchor observations.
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

    fn project_sample(store: &mut SqliteStore, ns: &Namespace) -> super::ProjectSnapshot {
        store
            .project_readiness(
                ns,
                MODEL,
                INPUT_VERSION,
                std::time::Instant::now() + std::time::Duration::from_secs(2),
                || false,
            )
            .unwrap()
    }

    #[test]
    fn project_readiness_disjoint_live_counts_require_the_right_partition() {
        use rb_types::ProjectCoverage;
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir.path().join("scope.db"));
        let ns = Namespace::Project("global".into());
        let empty = project_sample(&mut store, &ns);
        assert_eq!(empty.site_matches, Some(true));
        assert_eq!(empty.db_model.as_deref(), Some(MODEL));
        assert_eq!(empty.db_dimension, Some(DIM));
        assert_eq!(
            empty.coverage.unwrap(),
            ProjectCoverage {
                live: 0,
                missing: 0,
                stale: 0,
                current: 0,
                pending: 0
            }
        );

        let current = seed(&store, &ns, "current");
        let stale = seed(&store, &ns, "stale");
        store
            .conn
            .execute(
                "UPDATE memories SET embedding_input_version='' WHERE memory_id=?1",
                [stale.to_string()],
            )
            .unwrap();
        let missing = MemoryNote::new(ns.clone(), "unstamped".into(), MemoryType::Insight, 5);
        store.insert_memory(&missing, None).unwrap();
        seed(&store, &Namespace::Global, "unrelated");
        let archived = seed(&store, &ns, "archived");
        store.archive_memory(&archived).unwrap();
        for (id, partition) in [
            (&missing.id, Namespace::Global),
            (&archived, ns.clone()),
            (&rb_types::MemoryId::new(), ns.clone()),
        ] {
            store.conn.execute("INSERT INTO memory_vectors(memory_id,namespace,embedding) VALUES (?1,?2,'[1,0,0,0,0,0,0,0]')",
                rusqlite::params![id.to_string(),partition.as_db_string()]).unwrap();
        }
        let before = store.recall_snapshot(&ns).unwrap();
        let untouched = store.get_memory(&current).unwrap().unwrap();
        let expected = ProjectCoverage {
            live: 3,
            missing: 1,
            stale: 1,
            current: 1,
            pending: 2,
        };
        assert_eq!(project_sample(&mut store, &ns).coverage, Some(expected));
        assert_eq!(store.recall_snapshot(&ns).unwrap(), before);
        let after = store.get_memory(&current).unwrap().unwrap();
        assert_eq!(
            (after.access_count, after.last_accessed_at),
            (untouched.access_count, untouched.last_accessed_at)
        );
        store.conn.execute("UPDATE memories SET embedding_model='previous', embedding_input_version=?1 WHERE memory_id=?2", rusqlite::params![INPUT_VERSION, stale.to_string()]).unwrap();
        assert_eq!(project_sample(&mut store, &ns).coverage, Some(expected));
    }

    #[test]
    fn project_readiness_site_drift_and_missing_or_invalid_stamps_are_not_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir.path().join("drift.db"));
        let ns = Namespace::Project("site".into());
        store
            .conn
            .execute("UPDATE meta SET value='different' WHERE key='site_id'", [])
            .unwrap();
        let drifted = project_sample(&mut store, &ns);
        assert_eq!(drifted.site_matches, Some(false));
        assert_eq!(drifted.coverage, None);
        store
            .conn
            .execute_batch(
                "DELETE FROM meta WHERE key IN ('site_id', 'embedding_dim', 'embedding_model')",
            )
            .unwrap();
        let missing = project_sample(&mut store, &ns);
        assert_eq!(
            (
                missing.site_matches,
                missing.db_dimension,
                missing.db_model,
                missing.coverage
            ),
            (None, None, None, None)
        );
        store
            .conn
            .execute("INSERT INTO meta VALUES ('site_id', ?1)", [store.site_id()])
            .unwrap();
        store
            .conn
            .execute_batch(
                "INSERT INTO meta VALUES ('embedding_dim', '0'), ('embedding_model', '  ')",
            )
            .unwrap();
        let invalid = project_sample(&mut store, &ns);
        assert_eq!(
            (invalid.db_dimension, invalid.db_model, invalid.coverage),
            (None, None, None)
        );
    }

    #[test]
    fn project_readiness_bounds_stamp_bytes_before_loading_overflow_pages() {
        use rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH;

        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir.path().join("stamps.db"));
        let ns = Namespace::Project("stamps".into());
        let set_model = "UPDATE meta SET value=?1 WHERE key='embedding_model'";
        let mut model = "é".repeat(2048);
        store.conn.execute(set_model, [&model]).unwrap();
        assert_eq!(
            project_sample(&mut store, &ns).db_model.as_ref(),
            Some(&model)
        );
        model.push('x');
        store.conn.execute(set_model, [&model]).unwrap();
        assert_eq!(project_sample(&mut store, &ns).db_model, None);

        // Loading the damaged value would fail the whole probe with SQLITE_TOOBIG.
        store.conn.execute(set_model, ["x".repeat(65536)]).unwrap();
        store.conn.set_limit(SQLITE_LIMIT_LENGTH, 8192).unwrap();
        let sample = project_sample(&mut store, &ns);
        assert_eq!(sample.site_matches, Some(true));
        assert_eq!(sample.db_dimension, Some(DIM));
        assert_eq!((sample.db_model, sample.coverage), (None, None));
    }

    #[test]
    fn project_readiness_refuses_replaced_file_even_with_copied_site() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opened.db");
        let mut store = open(&path);
        let ns = Namespace::Project("replaced".into());
        seed(&store, &ns, "held");
        store.checkpoint_truncate().unwrap();
        let replacement = dir.path().join("copy.db");
        std::fs::copy(&path, &replacement).unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        assert!(store
            .project_readiness(
                &ns,
                MODEL,
                INPUT_VERSION,
                std::time::Instant::now() + std::time::Duration::from_secs(2),
                || false
            )
            .is_err());
    }

    #[test]
    fn project_readiness_busy_view_does_not_wait_or_leave_busy_policy_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("busy.db");
        let mut store = open(&path);
        store
            .conn
            .execute_batch("PRAGMA journal_mode=DELETE")
            .unwrap();
        let writer = rusqlite::Connection::open(&path).unwrap();
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let (send, recv) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || {
            let ns = Namespace::Project("busy".into());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            let result = store.project_readiness(&ns, MODEL, INPUT_VERSION, deadline, || false);
            send.send(result).unwrap();
            store
        });
        let result = recv.recv_timeout(std::time::Duration::from_millis(500));
        writer.execute_batch("ROLLBACK").unwrap();
        let store = task.join().unwrap();
        assert!(result.unwrap().is_err());
        assert!(store.is_autocommit());
        assert!(
            store
                .conn
                .query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))
                .unwrap()
                > 0
        );
    }

    #[test]
    fn project_readiness_snapshot_survives_concurrent_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snapshot.db");
        let mut store = open(&path);
        let writer = open(&path);
        let ns = Namespace::Project("snapshot".into());
        let id = seed(&store, &ns, "before");
        for _ in 1..100 {
            seed(&store, &ns, "scan");
        }
        let mut replaced = false;
        let sample = store.project_readiness(&ns, MODEL, INPUT_VERSION,
            std::time::Instant::now() + std::time::Duration::from_secs(2), move || {
                if !replaced {
                    writer.conn.execute_batch("BEGIN IMMEDIATE; UPDATE meta SET value='new' WHERE key='embedding_model';").unwrap();
                    writer.conn.execute("DELETE FROM memory_vectors WHERE memory_id=?1", [id.to_string()]).unwrap();
                    writer.conn.execute_batch("COMMIT").unwrap();
                    replaced = true;
                }
                false
            }).unwrap();
        assert_eq!(sample.db_model.as_deref(), Some(MODEL));
        assert_eq!(sample.coverage.unwrap().current, 100);
        assert_eq!(
            project_sample(&mut store, &ns).db_model.as_deref(),
            Some("new")
        );
    }

    #[test]
    fn project_readiness_cancellation_and_deadline_restore_reader() {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir.path().join("cancel.db"));
        let ns = Namespace::Project("cancel".into());
        for _ in 0..100 {
            seed(&store, &ns, "scan");
        }
        assert!(store
            .project_readiness(&ns, MODEL, INPUT_VERSION, Instant::now(), || false)
            .is_err());
        let mut calls = 0;
        assert!(store
            .project_readiness(
                &ns,
                MODEL,
                INPUT_VERSION,
                Instant::now() + Duration::from_secs(2),
                move || {
                    calls += 1;
                    calls > 1
                }
            )
            .is_err());
        assert!(store.is_autocommit());
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT sum(a.importance) FROM memories a CROSS JOIN memories b",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            50_000
        );
        assert_eq!(
            project_sample(&mut store, &ns).coverage.unwrap().current,
            100
        );
    }

    #[test]
    fn recall_revision_busy_probes_release_reader_and_restore_normal_timeout() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("locked.db");
        let store = open(&path);
        let ns = Namespace::Global;
        let id = seed(&store, &ns, "checkpoint");
        // Force a real SQLITE_BUSY on reads: a WAL writer alone does not
        // exclude readers. Hold the lock until BOTH probes have returned.
        store
            .conn
            .execute_batch("PRAGMA journal_mode=DELETE")
            .unwrap();
        let writer = rusqlite::Connection::open(&path).unwrap();
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let (finished, rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let timeout = || {
                store
                    .conn
                    .query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
                    .unwrap()
            };
            let normal = timeout();
            assert!(normal > 0);
            assert!(store.recall_revision().is_err());
            assert_eq!(timeout(), normal);
            assert!(store.recall_snapshot(&ns).is_err());
            assert_eq!(timeout(), normal);
            finished.send(()).unwrap();
            (store, normal)
        });
        let bounded = rx.recv_timeout(Duration::from_millis(500));
        writer.execute_batch("ROLLBACK").unwrap();
        let (store, normal) = reader.join().unwrap();
        bounded.expect("optional probes waited on the normal SQLite busy timeout");
        assert_eq!(
            store
                .keyword_search(&Namespace::Global, "checkpoint", 1)
                .unwrap(),
            vec![id]
        );
        assert_eq!(
            store
                .recall_snapshot(&Namespace::Global)
                .unwrap()
                .generation,
            store.recall_revision().unwrap()
        );
        assert_eq!(
            store
                .conn
                .query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            normal
        );
    }

    #[test]
    fn recall_revision_rejects_invalid_missing_exhausted_and_pinned_views() {
        let s = SqliteStore::open_in_memory(DIM).unwrap();
        let ns = Namespace::Global;
        let invalid = || {
            assert!(s.recall_revision().is_err());
            assert!(s.recall_snapshot(&ns).is_err());
        };
        let before = s.recall_snapshot(&ns).unwrap();
        assert_eq!(before.fingerprint(), "0:0:0");
        s.conn
            .execute_batch("BEGIN; INSERT INTO review_state VALUES ('a','global',0,NULL,NULL)")
            .unwrap();
        invalid();
        s.conn.execute_batch("ROLLBACK").unwrap();
        assert_eq!(s.recall_snapshot(&ns).unwrap(), before);
        for damaged in ["-1", "'bad'", "1.5"] {
            s.conn.execute_batch(&format!("PRAGMA ignore_check_constraints=ON;
                UPDATE recall_revision SET revision={damaged}; PRAGMA ignore_check_constraints=OFF;")).unwrap();
            invalid();
            seed(&s, &ns, "ordinary edit");
            invalid();
        }
        s.conn
            .execute("UPDATE recall_revision SET revision=?1", [i64::MAX - 1])
            .unwrap();
        seed(&s, &ns, "saturates");
        seed(&s, &ns, "still writable");
        invalid();
        assert_eq!(
            s.conn
                .query_row("SELECT revision FROM recall_revision", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            i64::MAX
        );
        s.conn.execute("DELETE FROM recall_revision", []).unwrap();
        seed(&s, &ns, "not reseeded");
        invalid();
    }

    #[test]
    fn recall_revision_recovery_preserves_target_lineage() {
        let dir = tempfile::tempdir().unwrap();
        let source = open(&dir.path().join("source.db"));
        let target = open(&dir.path().join("target.db"));
        let ns = Namespace::Project("audit-recovery".into());
        let id = seed(&source, &ns, "recovered content");
        source
            .conn
            .execute("UPDATE recall_revision SET revision=1000000", [])
            .unwrap();
        let before = target.recall_revision().unwrap();
        target.recover_namespace(&source, &ns, true).unwrap();
        assert_eq!(target.recall_revision().unwrap(), before);
        target.recover_namespace(&source, &ns, false).unwrap();
        assert_eq!(
            target.keyword_search(&ns, "recovered", 1).unwrap(),
            vec![id.clone()]
        );
        let after = target.recall_snapshot(&ns).unwrap();
        assert!(after.generation > before);
        assert!(after.generation < source.recall_revision().unwrap());
        assert_eq!(after.memories, 1);

        // Simulate a missing derived row, with the authored row and replay
        // history already installed. Recovery must invalidate old rankings.
        target
            .conn
            .execute("DELETE FROM memory_vectors", [])
            .unwrap();
        let query = [0.1f32; DIM];
        assert!(target.vector_search(&ns, &query, 1).unwrap().is_empty());
        let before_repair = target.recall_revision().unwrap();
        target.recover_namespace(&source, &ns, false).unwrap();
        assert_eq!(target.vector_search(&ns, &query, 1).unwrap()[0].0, id);
        assert!(target.recall_revision().unwrap() > before_repair);
    }

    #[test]
    fn recall_revision_probes_use_key_and_one_scoped_aggregate() {
        let s = SqliteStore::open_in_memory(DIM).unwrap();
        for (sql, scans) in [(super::OPEN_RECALL, 0), (super::CLOSE_RECALL, 1)] {
            let mut stmt = s
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let steps: Vec<String> = stmt
                .raw_query()
                .mapped(|row| row.get(3))
                .collect::<Result<_, _>>()
                .unwrap();
            assert!(
                steps
                    .iter()
                    .any(|s| s.contains("recall_revision USING INTEGER PRIMARY KEY")),
                "{steps:?}"
            );
            assert_eq!(
                steps.iter().filter(|s| s.contains("idx_mem_ns")).count(),
                scans,
                "{steps:?}"
            );
            assert!(
                !steps.iter().any(|s| s.contains("SCAN memories")),
                "{steps:?}"
            );
        }
    }

    #[test]
    fn recall_revision_tracks_assignments_except_access_and_covers_related_rows() {
        let s = SqliteStore::open_in_memory(DIM).unwrap();
        let ns = Namespace::Global;
        let id = seed(&s, &ns, "first");
        let revision = || s.recall_revision().unwrap();
        let mut columns = s
            .conn
            .prepare("SELECT name FROM pragma_table_info('memories')")
            .unwrap();
        for name in columns.query_map([], |r| r.get::<_, String>(0)).unwrap() {
            let name = name.unwrap();
            let before = revision();
            s.conn
                .execute(&format!("UPDATE memories SET {name}={name}"), [])
                .unwrap();
            assert_eq!(
                revision() > before,
                !matches!(name.as_str(), "access_count" | "last_accessed_at"),
                "{name}"
            );
        }
        let context = s.corpus_snapshot(&ns).unwrap();
        let mut last = revision();
        s.record_access(&id).unwrap();
        assert_eq!(revision(), last);
        assert_eq!(s.corpus_snapshot(&ns).unwrap(), context);
        let mut changed = || {
            let next = revision();
            assert!(next > last);
            last = next;
        };
        s.record_feedback(&id, FeedbackKind::Helpful, None).unwrap();
        changed();
        s.set_recalibrated_importance(&ns, &id, 7).unwrap();
        changed();
        let second = seed(&s, &ns, "second");
        changed();
        let third = seed(&s, &ns, "third");
        changed();
        s.add_link(&MemoryLink {
            source_id: second.clone(),
            target_id: third.clone(),
            link_type: LinkType::Contradicts,
            strength: 1.0,
            reason: String::new(),
            created_at: chrono::Utc::now(),
        })
        .unwrap();
        changed();
        s.supersede(&id, &second).unwrap();
        changed();
        s.archive_memory(&third).unwrap();
        changed();
        assert_eq!(s.recall_snapshot(&ns).unwrap().memories, 3);
        for sql in [
            "INSERT INTO review_state (item_key, namespace, reviewed_at) VALUES ('item', 'global', 1)",
            "UPDATE review_state SET reviewed_seq=1",
            "DELETE FROM review_state",
            "INSERT INTO purged_dependencies SELECT memory_id, 'source', 1, 1 FROM memories",
            "UPDATE purged_dependencies SET purge_seq=2",
            "DELETE FROM purged_dependencies",
            "UPDATE memory_oplog SET details='{}'",
            "DELETE FROM memory_oplog",
            "UPDATE memory_links SET reason='changed'",
            "DELETE FROM memory_links",
        ] {
            assert!(s.conn.execute(sql, []).unwrap() > 0, "{sql}");
            changed();
        }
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
            "Exception: recovery uses credential AKIAIOSFODNN7EXAMPLE only in the isolated legacy bridge.");
        let before = store.corpus_snapshot(&ns).unwrap();
        let original = store.get_memory(&id).unwrap().unwrap();
        seed(&store, &other, "unrelated activity");
        assert_eq!(
            store.corpus_snapshot(&ns).unwrap(),
            before,
            "ordinary other-namespace writes must not invalidate this corpus"
        );
        let pre_scrub = store.recall_revision().unwrap();
        store.scrub().unwrap();
        let post_scrub = store.recall_revision().unwrap();
        assert!(post_scrub > pre_scrub);
        let after = store.corpus_snapshot(&ns).unwrap();
        let scrubbed = store.get_memory(&id).unwrap().unwrap();
        assert!(!scrubbed.content.contains("AKIAIOSFODNN7EXAMPLE"));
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
        assert!(store.recall_revision().unwrap() > post_scrub);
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
                    evidence_items: false,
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
