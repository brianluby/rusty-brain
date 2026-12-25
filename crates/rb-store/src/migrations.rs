//! File-discovered, checksummed, transactional migration runner.

use crate::error::migration_err;
use include_dir::{include_dir, Dir};
use rb_types::{Error, Result};
use sha2::{Digest, Sha256};

/// Migrations embedded from `crates/rb-store/migrations` at compile time.
static MIGRATIONS_DIR: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/migrations");

/// A single migration: numeric version, file name, SQL body.
struct Migration {
    version: i64,
    name: String,
    sql: String,
}

/// Hex-encoded sha256 of the SQL body.
fn checksum(sql: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(sql.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Discover `NNN_*.sql` migration files from the embedded directory,
/// ordered ascending by their numeric prefix.
fn discover() -> Result<Vec<Migration>> {
    let mut migs: Vec<Migration> = Vec::new();
    for file in MIGRATIONS_DIR.files() {
        let name = match file.path().file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        if !name.ends_with(".sql") {
            continue;
        }
        let prefix: String = name.chars().take_while(|c| c.is_ascii_digit()).collect();
        if prefix.is_empty() {
            return Err(Error::Migration(format!(
                "migration file has no numeric prefix: {name}"
            )));
        }
        let version: i64 = prefix
            .parse()
            .map_err(|_| Error::Migration(format!("invalid numeric prefix in {name}")))?;
        let sql = file
            .contents_utf8()
            .ok_or_else(|| Error::Migration(format!("migration {name} is not UTF-8")))?
            .to_string();
        migs.push(Migration { version, name, sql });
    }
    migs.sort_by_key(|m| m.version);
    check_no_duplicate_versions(&migs)?;
    Ok(migs)
}

/// Reject any two migrations that share the same numeric version, BEFORE
/// anything is applied. A duplicate version would otherwise surface much later
/// as a confusing checksum mismatch (the second file's body differs from the
/// first's recorded checksum). This is the exact mnemosyne duplicate-`003_` bug.
/// Expects `migs` sorted ascending by version (so duplicates are adjacent).
fn check_no_duplicate_versions(migs: &[Migration]) -> Result<()> {
    let mut dups: Vec<String> = Vec::new();
    for pair in migs.windows(2) {
        if pair[0].version == pair[1].version {
            dups.push(format!(
                "{} (in {} and {})",
                pair[0].version, pair[0].name, pair[1].name
            ));
        }
    }
    if dups.is_empty() {
        Ok(())
    } else {
        Err(Error::Migration(format!(
            "duplicate migration version(s): {}",
            dups.join(", ")
        )))
    }
}

/// Recovery accepts only an exact, contiguous prefix of the embedded schema.
pub(crate) fn snapshot_checksums() -> Result<Vec<String>> {
    discover()?
        .into_iter()
        .enumerate()
        .map(|(index, m)| {
            if m.version != index as i64 + 1 {
                return Err(Error::Migration("non-contiguous migration ledger".into()));
            }
            Ok(checksum(&m.sql))
        })
        .collect()
}

/// Create the `_migrations` ledger if it does not already exist.
fn ensure_migrations_table(conn: &rusqlite::Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS _migrations (\n\
           version    INTEGER PRIMARY KEY,\n\
           name       TEXT NOT NULL,\n\
           checksum   TEXT NOT NULL,\n\
           applied_at INTEGER NOT NULL\n\
         );",
    )
    .map_err(migration_err)
}

/// The recorded checksum for `version`, if any.
fn recorded_checksum(conn: &rusqlite::Connection, version: i64) -> Result<Option<String>> {
    conn.query_row(
        "SELECT checksum FROM _migrations WHERE version = ?1",
        [version],
        |row| row.get::<_, String>(0),
    )
    .map(Some)
    .or_else(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => Ok(None),
        other => Err(migration_err(other)),
    })
}

/// Apply every not-yet-recorded migration; verify checksums of recorded ones.
fn apply_all(conn: &rusqlite::Connection, migs: &[Migration]) -> Result<()> {
    for m in migs {
        match recorded_checksum(conn, m.version)? {
            Some(existing) => verify_recorded_checksum(m, &existing)?,
            None => apply_unseen(conn, m)?,
        }
    }
    Ok(())
}

fn verify_recorded_checksum(migration: &Migration, recorded: &str) -> Result<()> {
    let current = checksum(&migration.sql);
    if recorded == current {
        Ok(())
    } else {
        Err(Error::Migration(format!(
            "checksum mismatch for migration {} ({}): \
             recorded {recorded}, file {current}",
            migration.version, migration.name
        )))
    }
}

/// Apply one optimistically-unseen migration under a write lock. Re-read the
/// ledger after acquiring the lock because another fresh opener may have
/// applied the migration while this connection waited.
fn apply_unseen(conn: &rusqlite::Connection, migration: &Migration) -> Result<()> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
        .map_err(migration_err)?;

    if let Some(existing) = recorded_checksum(conn, migration.version)? {
        verify_recorded_checksum(migration, &existing)?;
    } else {
        let sum = checksum(&migration.sql);
        conn.execute_batch(&migration.sql).map_err(migration_err)?;
        conn.execute(
            "INSERT INTO _migrations (version, name, checksum, applied_at) \
             VALUES (?1, ?2, ?3, unixepoch())",
            rusqlite::params![migration.version, migration.name, sum],
        )
        .map_err(migration_err)?;
    }

    tx.commit().map_err(migration_err)
}

/// Run all pending migrations against `conn`, transactionally and in order.
///
/// - Creates `_migrations` if absent.
/// - Discovers `NNN_*.sql` files, orders by the numeric prefix.
/// - Applies each unseen version inside its own immediate transaction,
///   rechecking the ledger after locking and recording the sha256 checksum.
/// - Re-applying an already-recorded version is a no-op.
/// - A checksum change on an already-applied version returns `Error::Migration`.
pub fn run_migrations(conn: &rusqlite::Connection) -> Result<()> {
    ensure_migrations_table(conn)?;
    let migs = discover()?;
    apply_all(conn, &migs)
}

/// Test-only: apply the real, file-discovered migrations up to and including
/// `max_version`, recording checksums as the runner does. Used to build a
/// populated "old schema" fixture and then prove a later migration applies
/// cleanly on top of real rows.
#[cfg(test)]
pub(crate) fn run_migrations_up_to(conn: &rusqlite::Connection, max_version: i64) -> Result<()> {
    ensure_migrations_table(conn)?;
    let migs: Vec<Migration> = discover()?
        .into_iter()
        .filter(|m| m.version <= max_version)
        .collect();
    apply_all(conn, &migs)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::panic)]
    use super::*;

    const M1: &str = "CREATE TABLE widgets (id INTEGER PRIMARY KEY, name TEXT NOT NULL);";

    fn conn() -> rusqlite::Connection {
        rusqlite::Connection::open_in_memory().unwrap()
    }

    fn apply(c: &rusqlite::Connection, migs: &[Migration]) -> Result<()> {
        ensure_migrations_table(c)?;
        apply_all(c, migs)
    }

    fn mig(version: i64, name: &str, sql: &str) -> Migration {
        Migration {
            version,
            name: name.to_string(),
            sql: sql.to_string(),
        }
    }

    #[test]
    fn duplicate_versions_are_rejected_before_applying() {
        // Two files sharing version 3 (the mnemosyne duplicate-003 bug). Sorted
        // ascending so duplicates are adjacent, as discover() guarantees.
        let migs = [
            mig(1, "001_a.sql", "CREATE TABLE a (id INTEGER);"),
            mig(3, "003_b.sql", "CREATE TABLE b (id INTEGER);"),
            mig(3, "003_c.sql", "CREATE TABLE c (id INTEGER);"),
        ];
        let err = check_no_duplicate_versions(&migs).unwrap_err();
        match err {
            Error::Migration(msg) => {
                assert!(
                    msg.contains("duplicate migration version(s)"),
                    "message should name the duplicate class, got {msg:?}"
                );
                assert!(
                    msg.contains('3'),
                    "message should name version 3, got {msg:?}"
                );
                assert!(
                    msg.contains("003_b.sql") && msg.contains("003_c.sql"),
                    "message should name both files, got {msg:?}"
                );
            }
            other => panic!("expected Error::Migration, got {other:?}"),
        }
    }

    #[test]
    fn distinct_versions_pass_duplicate_check() {
        let migs = [
            mig(1, "001_a.sql", "CREATE TABLE a (id INTEGER);"),
            mig(2, "002_b.sql", "CREATE TABLE b (id INTEGER);"),
            mig(10, "010_c.sql", "CREATE TABLE c (id INTEGER);"),
        ];
        assert!(check_no_duplicate_versions(&migs).is_ok());
    }

    #[test]
    fn applies_a_migration_and_records_it() {
        let c = conn();
        apply(&c, &[mig(1, "001_widgets.sql", M1)]).unwrap();

        let cnt: i64 = c
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='widgets'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cnt, 1, "widgets table should exist");

        let rows: i64 = c
            .query_row(
                "SELECT count(*) FROM _migrations WHERE version=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1, "version 1 recorded exactly once");
    }

    #[test]
    fn applying_twice_is_a_no_op() {
        let c = conn();
        let migs = [mig(1, "001_widgets.sql", M1)];
        apply(&c, &migs).unwrap();
        apply(&c, &migs).unwrap();

        let rows: i64 = c
            .query_row("SELECT count(*) FROM _migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            rows, 1,
            "re-run is a no-op: still exactly one recorded version"
        );
    }

    #[test]
    fn tampered_checksum_errors() {
        let c = conn();
        apply(&c, &[mig(1, "001_widgets.sql", M1)]).unwrap();

        let tampered = [mig(
            1,
            "001_widgets.sql",
            "CREATE TABLE other (id INTEGER);",
        )];
        let err = apply(&c, &tampered).unwrap_err();
        assert!(
            matches!(err, Error::Migration(_)),
            "checksum mismatch must be Error::Migration, got {err:?}"
        );
    }

    #[test]
    fn checksum_is_stable_and_distinct() {
        assert_eq!(checksum("abc"), checksum("abc"));
        assert_ne!(checksum("abc"), checksum("abd"));
        assert_eq!(
            checksum("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn versions_apply_in_numeric_order() {
        let c = conn();
        let migs = [
            mig(2, "002_b.sql", "CREATE TABLE b (id INTEGER);"),
            mig(1, "001_a.sql", "CREATE TABLE a (id INTEGER);"),
            mig(10, "010_c.sql", "CREATE TABLE c (id INTEGER);"),
        ];
        apply(&c, &migs).unwrap();

        let table = |name: &str| -> i64 {
            c.query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
                rusqlite::params![name],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(table("a"), 1, "version 1 table applied");
        assert_eq!(table("b"), 1, "version 2 table applied");
        assert_eq!(table("c"), 1, "version 10 table applied");

        let recorded: i64 = c
            .query_row("SELECT count(*) FROM _migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(recorded, 3, "all three versions recorded");
        let max: i64 = c
            .query_row("SELECT max(version) FROM _migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(max, 10, "two-digit version recorded");
    }

    #[test]
    fn embedded_initial_schema_creates_expected_objects() {
        let c = conn();
        // Run the real, file-discovered migrations (001_initial_schema.sql).
        run_migrations(&c).unwrap();

        let exists = |name: &str, kind: &str| -> bool {
            let n: i64 = c
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type=?1 AND name=?2",
                    rusqlite::params![kind, name],
                    |r| r.get(0),
                )
                .unwrap();
            n == 1
        };

        assert!(exists("meta", "table"), "meta table");
        assert!(exists("memories", "table"), "memories table");
        assert!(exists("memory_links", "table"), "memory_links table");
        assert!(
            exists("memories_fts", "table"),
            "memories_fts virtual table"
        );
        assert!(exists("idx_mem_ns", "index"), "idx_mem_ns");
        assert!(
            exists("idx_mem_active", "index"),
            "idx_mem_active partial index"
        );
        assert!(exists("mem_ai", "trigger"), "FTS after-insert trigger");
        assert!(exists("mem_au", "trigger"), "FTS after-update trigger");
        assert!(exists("mem_ad", "trigger"), "FTS after-delete trigger");

        // memory_vectors is created in code at open(), NOT by the migration file.
        assert!(
            !exists("memory_vectors", "table"),
            "memory_vectors must NOT be created by static migrations"
        );

        // archived_at column is present in the BASE schema (no ghost migration).
        let has_archived: i64 = c
            .query_row(
                "SELECT count(*) FROM pragma_table_info('memories') WHERE name='archived_at'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            has_archived, 1,
            "archived_at present in base memories schema"
        );

        // The memory_type CHECK constraint accepts a valid enum value...
        c.execute(
            "INSERT INTO memories (memory_id, namespace, created_at, updated_at, content, \
             summary, keywords, tags, memory_type, importance, confidence, embedding_model) \
             VALUES ('m1','global',0,0,'c','s','[]','[]','insight',5,1.0,'')",
            [],
        )
        .unwrap();
        // ...and the FTS row was synced by the after-insert trigger.
        let fts_rows: i64 = c
            .query_row("SELECT count(*) FROM memories_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_rows, 1, "after-insert trigger populated FTS");

        // ...but rejects an invalid memory_type.
        let bad = c.execute(
            "INSERT INTO memories (memory_id, namespace, created_at, updated_at, content, \
             summary, keywords, tags, memory_type, importance, confidence, embedding_model) \
             VALUES ('m2','global',0,0,'c','s','[]','[]','not_a_type',5,1.0,'')",
            [],
        );
        assert!(bad.is_err(), "CHECK constraint rejects invalid memory_type");
    }

    #[test]
    fn legacy_unknown_classifies_only_historical_unsourced_rows_once() {
        let c = conn();
        run_migrations_up_to(&c, 14).unwrap();
        for (id, source, channel) in [
            ("unknown", None, None),
            ("job", Some("job"), None),
            ("hook", Some("hook"), None),
            ("channel", None, Some("cli")),
        ] {
            c.execute(
                "INSERT INTO memories (memory_id, namespace, created_at, updated_at, content,
                 summary, keywords, tags, memory_type, importance, confidence, embedding_model,
                 origin_source, origin_channel)
                 VALUES (?1,'global',0,0,'zebra','s','[]','[]','insight',5,1.0,'',?2,?3)",
                rusqlite::params![id, source, channel],
            )
            .unwrap();
        }
        run_migrations(&c).unwrap();
        let unknown = |id: &str| -> bool {
            c.query_row(
                "SELECT legacy_unknown FROM memories WHERE memory_id=?1",
                [id],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert!(unknown("unknown"));
        for id in ["job", "hook", "channel"] {
            assert!(
                !unknown(id),
                "recorded provenance must remain unchanged: {id}"
            );
        }
        c.execute(
            "INSERT INTO memories (memory_id, namespace, created_at, updated_at, content,
             summary, keywords, tags, memory_type, importance, confidence, embedding_model)
             VALUES ('new','global',0,0,'zebra','s','[]','[]','insight',5,1.0,'')",
            [],
        )
        .unwrap();
        run_migrations(&c).unwrap();
        assert!(
            !unknown("new"),
            "restart must not reclassify new identity-less writes"
        );
        assert!(unknown("unknown"));
        assert!(c
            .execute(
                "UPDATE memories SET legacy_unknown=2 WHERE memory_id='new'",
                []
            )
            .is_err());
    }

    #[test]
    fn recall_revision_migration_is_atomic_and_preserves_predecessor() {
        let c = conn();
        run_migrations_up_to(&c, 21).unwrap();
        c.execute_batch(
            "INSERT INTO meta VALUES ('embedding_model', 'original');
             INSERT INTO memories (memory_id, namespace, created_at, updated_at, content,
             summary, keywords, tags, memory_type, importance, confidence, embedding_model)
             VALUES ('legacy','global',0,0,'original','s','[]','[]','insight',5,1.0,'original');
             INSERT INTO memory_anchors (memory_id, namespace, kind, path)
             VALUES ('legacy','global','file','src/lib.rs');
             INSERT INTO anchor_observations (anchor_id, namespace, memory_id, status, worktree_clean, observed_at)
             VALUES (1,'global','legacy','missing',1,10);
             INSERT INTO memory_oplog (site_id, op, memory_id, namespace, at)
             VALUES ('site','insert','legacy','global',4);
             CREATE TRIGGER recall_review_state_delete AFTER DELETE ON review_state BEGIN SELECT 1; END;",
        ).unwrap();
        assert!(run_migrations(&c).is_err());
        assert!(c.is_autocommit());
        assert!(recorded_checksum(&c, 22).unwrap().is_none());
        c.execute_batch("DROP TRIGGER recall_review_state_delete")
            .unwrap();
        run_migrations(&c).unwrap();
        let preserved: bool = c.query_row(
            "SELECT m.content='original' AND a.status='missing' AND o.seq=1 AND meta.value='original'
             FROM memories m JOIN anchor_observations a USING(memory_id)
             JOIN memory_oplog o USING(memory_id) JOIN meta ON meta.key='embedding_model'",
            [], |r| r.get(0),
        ).unwrap();
        assert!(preserved);
        c.execute_batch("UPDATE memories SET importance=6").unwrap();
        run_migrations(&c).unwrap();
        assert!(c
            .query_row("SELECT revision > 0 FROM recall_revision", [], |r| r
                .get::<_, bool>(0))
            .unwrap());
    }

    #[test]
    fn request_ledger_and_anchor_hashes_migrate_a_populated_v15_database() {
        let c = conn();
        run_migrations_up_to(&c, 15).unwrap();
        c.execute_batch(
            "INSERT INTO memories (memory_id, namespace, created_at, updated_at, content,
             summary, keywords, tags, memory_type, importance, confidence, embedding_model)
             VALUES ('legacy','global',0,0,'original','s','[]','[]','insight',5,1.0,'');
             INSERT INTO memory_anchors (memory_id, namespace, kind, path, start_line, end_line)
             VALUES ('legacy','global','file','src/lib.rs',4,6);",
        )
        .unwrap();

        run_migrations(&c).unwrap();
        let legacy: (String, String, i64, i64, Option<String>, Option<String>) = c
            .query_row(
                "SELECT m.content, a.path, a.start_line, a.end_line, a.file_hash, a.range_hash
                 FROM memory_anchors a JOIN memories m USING (memory_id)
                 WHERE m.memory_id = 'legacy' AND a.namespace = 'global'",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            legacy,
            ("original".into(), "src/lib.rs".into(), 4, 6, None, None)
        );
        for table in ["remember_requests", "anchor_observations"] {
            let count: i64 = c
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 0, "{table} must start empty on upgrade");
        }
    }

    /// openspec `dependency-review` task 4.1: the links table is rebuilt
    /// with `derived_from` allowed, keeping every existing link, its
    /// strengths and the target-side index.
    #[test]
    fn derived_from_migrates_a_populated_v17_database() {
        let c = conn();
        run_migrations_up_to(&c, 17).unwrap();
        c.execute_batch(
            "INSERT INTO memories (
                 memory_id, namespace, created_at, updated_at, content, summary,
                 keywords, tags, memory_type, importance, confidence, embedding_model
             ) VALUES
                 ('a', 'global', 1, 1, 'a', '', '[]', '[]', 'insight', 5, 1.0, ''),
                 ('b', 'global', 2, 2, 'b', '', '[]', '[]', 'insight', 5, 1.0, ''),
                 ('c', 'global', 3, 3, 'c', '', '[]', '[]', 'insight', 5, 1.0, '');
             INSERT INTO memory_links (
                 source_id, target_id, link_type, strength, reason, created_at, base_strength
             ) VALUES
                 ('a', 'b', 'extends',     0.25, 'because', 10, 0.5),
                 ('a', 'b', 'contradicts', 1.0,  '',        11, 1.0),
                 ('b', 'c', 'implements',  0.75, 'impl',    12, 0.75),
                 ('c', 'a', 'references',  0.5,  '',        13, 1.0),
                 ('c', 'b', 'supersedes',  1.0,  '',        14, 1.0);
             INSERT INTO review_state (item_key, namespace, reviewed_at, snooze_until)
             VALUES ('low_confidence:a', 'global', 5, NULL);",
        )
        .unwrap();
        assert!(
            c.execute(
                "INSERT INTO memory_links (source_id, target_id, link_type, strength,
                 reason, created_at, base_strength) VALUES ('b','a','derived_from',1.0,'',1,1.0)",
                [],
            )
            .is_err(),
            "version 17 rejects the new link type"
        );
        let rows =
            |c: &rusqlite::Connection| -> Vec<(String, String, String, f64, String, i64, f64)> {
                c.prepare(
                    "SELECT source_id, target_id, link_type, strength, reason, created_at,
                        base_strength
                 FROM memory_links ORDER BY created_at",
                )
                .unwrap()
                .query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                })
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap()
            };
        let before = rows(&c);
        assert_eq!(before.len(), 5);

        run_migrations(&c).unwrap();

        assert_eq!(
            rows(&c),
            before,
            "every link survives the rebuild unchanged"
        );
        c.execute(
            "INSERT INTO memory_links (source_id, target_id, link_type, strength,
             reason, created_at, base_strength) VALUES ('b','a','derived_from',1.0,'',20,1.0)",
            [],
        )
        .unwrap();
        // The constraints of the old table still hold.
        use rusqlite::ffi::{SQLITE_CONSTRAINT_CHECK, SQLITE_CONSTRAINT_PRIMARYKEY};
        for (target, kind, strength, expected) in [
            ("c", "depends_on", 1.0, SQLITE_CONSTRAINT_CHECK),
            ("c", "extends", 1.5, SQLITE_CONSTRAINT_CHECK),
            ("b", "extends", 1.0, SQLITE_CONSTRAINT_PRIMARYKEY),
        ] {
            let err = c
                .execute(
                    "INSERT INTO memory_links (source_id, target_id, link_type, strength,
                 reason, created_at, base_strength) VALUES ('a',?1,?2,?3,'',1,1.0)",
                    rusqlite::params![target, kind, strength],
                )
                .unwrap_err();
            assert_eq!(err.sqlite_error().unwrap().extended_code, expected, "{err}");
        }
        let index_columns: Vec<String> = c
            .prepare(
                "SELECT name FROM pragma_index_info('idx_memory_links_target_type')
                 ORDER BY seqno",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(index_columns, ["target_id", "link_type"]);
        let leftovers: i64 = c
            .query_row(
                "SELECT count(*) FROM sqlite_master
                 WHERE name IN ('memory_links_rebuilt', '_links_rebuild_check')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(leftovers, 0);
        // Existing review rows have never been reviewed by sequence.
        let reviewed_seq: Option<i64> = c
            .query_row(
                "SELECT reviewed_seq FROM review_state WHERE item_key = 'low_confidence:a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reviewed_seq, None);
    }

    #[test]
    fn choice_keys_migrate_a_populated_v18_database_without_assigning_keys() {
        let c = conn();
        run_migrations_up_to(&c, 18).unwrap();
        c.execute_batch(
            "INSERT INTO memories (
                 memory_id, namespace, created_at, updated_at, content, summary,
                 keywords, tags, memory_type, importance, confidence, embedding_model
             ) VALUES
                 ('a', 'global', 1, 1, 'first', '', '[]', '[]', 'insight', 5, 1.0, ''),
                 ('b', 'global', 2, 2, 'second', '', '[]', '[]', 'insight', 5, 1.0, '');",
        )
        .unwrap();

        run_migrations(&c).unwrap();

        let rows: Vec<(String, Option<String>)> = c
            .prepare("SELECT content, choice_key FROM memories ORDER BY memory_id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows, [("first".into(), None), ("second".into(), None)]);
    }

    #[test]
    fn choice_keys_are_unique_only_for_active_memories_in_the_same_namespace() {
        let c = conn();
        run_migrations(&c).unwrap();
        let insert = |id: &str, namespace: &str| {
            c.execute(
                "INSERT INTO memories (
                     memory_id, namespace, created_at, updated_at, content, summary,
                     keywords, tags, memory_type, importance, confidence, embedding_model, choice_key
                 ) VALUES (?1, ?2, 1, 1, 'fact', '', '[]', '[]', 'insight', 5, 1.0, '', 'id-format')",
                [id, namespace],
            )
        };
        insert("original", "global").unwrap();
        insert("project", "project:example").unwrap();
        let err = insert("next", "global").unwrap_err();
        assert_eq!(
            err.sqlite_error().unwrap().extended_code,
            rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
        );

        c.execute(
            "UPDATE memories SET archived_at = 2 WHERE memory_id = 'original'",
            [],
        )
        .unwrap();
        insert("next", "global").unwrap();
        c.execute(
            "UPDATE memories SET archived_at = NULL, superseded_by = 'next'
             WHERE memory_id = 'original'",
            [],
        )
        .unwrap();
    }

    #[test]
    fn target_link_index_migrates_a_populated_prior_schema() {
        let c = conn();
        run_migrations_up_to(&c, 10).unwrap();
        c.execute_batch(
            "INSERT INTO memories (
                 memory_id, namespace, created_at, updated_at, content, summary,
                 keywords, tags, memory_type, importance, confidence, embedding_model
             ) VALUES
                 ('source', 'global', 1, 1, 'source', '', '[]', '[]', 'insight', 5, 1.0, ''),
                 ('target', 'global', 2, 2, 'target', '', '[]', '[]', 'insight', 5, 1.0, '');
             INSERT INTO memory_links (
                 source_id, target_id, link_type, strength, reason, created_at, base_strength
             ) VALUES ('source', 'target', 'contradicts', 1.0, '', 2, 1.0);",
        )
        .unwrap();

        let index_before: i64 = c
            .query_row(
                "SELECT count(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_memory_links_target_type'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(index_before, 0, "version 10 fixture must lack the index");

        run_migrations(&c).unwrap();

        let index_columns: Vec<String> = c
            .prepare(
                "SELECT name FROM pragma_index_info('idx_memory_links_target_type')
                 ORDER BY seqno",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(index_columns, ["target_id", "link_type"]);
        let link_count: i64 = c
            .query_row("SELECT count(*) FROM memory_links", [], |row| row.get(0))
            .unwrap();
        assert_eq!(link_count, 1, "migration must preserve existing links");
    }

    #[test]
    fn trust_class_backfills_legacy_rows_to_agent_attested() {
        // Migration 012 (Vikunja #63): a populated pre-012 schema upgrades in
        // place — every legacy row lands on the documented backfill default
        // `agent_attested` (the highest class pre-ladder capture could
        // self-substantiate), the column is NOT NULL, and the SQL CHECK is
        // the storage backstop for the typed enum.
        let c = conn();
        run_migrations_up_to(&c, 11).unwrap();
        c.execute_batch(
            "INSERT INTO memories (
                 memory_id, namespace, created_at, updated_at, content, summary,
                 keywords, tags, memory_type, importance, confidence, embedding_model
             ) VALUES
                 ('legacy1', 'global', 1, 1, 'old fact', '', '[]', '[]', 'insight', 5, 1.0, ''),
                 ('legacy2', 'global', 2, 2, 'older fact', '', '[]', '[]', 'insight', 6, 1.0, '');",
        )
        .unwrap();

        run_migrations(&c).unwrap();

        let backfilled: Vec<(String, String)> = c
            .prepare("SELECT memory_id, trust_class FROM memories ORDER BY memory_id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            backfilled,
            vec![
                ("legacy1".to_string(), "agent_attested".to_string()),
                ("legacy2".to_string(), "agent_attested".to_string()),
            ],
            "legacy rows must backfill to agent_attested"
        );

        // The CHECK rejects any value outside the ladder.
        let bad = c.execute(
            "INSERT INTO memories (
                 memory_id, namespace, created_at, updated_at, content, summary,
                 keywords, tags, memory_type, importance, confidence, embedding_model,
                 trust_class
             ) VALUES ('bad','global',0,0,'c','s','[]','[]','insight',5,1.0,'',
                       'divine_revelation')",
            [],
        );
        assert!(bad.is_err(), "CHECK constraint rejects unknown trust_class");
    }

    #[test]
    fn human_curation_migration_preserves_existing_rows_as_uncurated() {
        let c = conn();
        run_migrations_up_to(&c, 13).unwrap();
        c.execute(
            "INSERT INTO memories (
                 memory_id, namespace, created_at, updated_at, content, summary,
                 keywords, tags, memory_type, importance, confidence, embedding_model
             ) VALUES ('legacy', 'global', 1, 1, 'old fact', '', '[]', '[]',
                       'insight', 5, 1.0, '')",
            [],
        )
        .unwrap();

        run_migrations(&c).unwrap();

        let curated: i64 = c
            .query_row(
                "SELECT human_curated FROM memories WHERE memory_id = 'legacy'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(curated, 0, "legacy memories must remain uncurated");
        assert!(
            c.execute(
                "UPDATE memories SET human_curated = 2 WHERE memory_id = 'legacy'",
                [],
            )
            .is_err(),
            "the SQL CHECK must reject non-boolean marker values"
        );
    }
}
