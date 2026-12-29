//! Namespace backup reads use one private, read-only connection. Its explicit
//! transaction is released by closing it, including on cancellation or error.
use super::{
    core::{attach_relations, row_to_bare_note},
    internal::{meta_value, parse_id},
    lifecycle::{register_vec, VECTOR_SCHEMA_VERSION},
    *,
};
use crate::error::storage_err;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

// Purged rows have no current owner to join. Follow only moves that took
// place after the purge; a later reuse of an old project name isn't a move.
pub(super) const PURGE_OWNERS: &str = "WITH RECURSIVE moved(memory_id,namespace,seq,pos) AS (
 SELECT memory_id,namespace,seq,seq FROM memory_oplog WHERE op='purge'
 UNION ALL
 SELECT p.memory_id, r.namespace,p.seq,r.seq FROM moved p JOIN memory_oplog r
 ON r.seq=(SELECT MIN(seq) FROM memory_oplog WHERE op='namespace_rename' AND seq>p.pos AND json_extract(details,'$.old')=p.namespace)
) SELECT memory_id,namespace,seq FROM moved p WHERE NOT EXISTS(SELECT 1 FROM memory_oplog WHERE op='namespace_rename' AND seq>p.pos AND json_extract(details,'$.old')=p.namespace)";

mod archive;
#[cfg(test)]
mod tests;
pub use archive::RecoverySnapshot;

pub struct SnapshotReader {
    store: SqliteStore,
    checksums: Vec<String>,
    model: String,
}

fn invalid(reason: &str) -> Error {
    Error::Storage(format!("invalid recovery snapshot: {reason}"))
}

fn required(conn: &Connection, key: &str) -> Result<String> {
    meta_value(conn, key)?
        .filter(|v| !v.is_empty())
        .ok_or_else(|| invalid(&format!("missing {key}")))
}

/// A lookup by path alone can silently identify a replacement with the same site ID.
pub(super) fn connection_identity(conn: &Connection) -> Result<(u64, u64)> {
    use rusqlite::ffi;
    use std::os::unix::fs::MetadataExt;
    let path = conn
        .path()
        .ok_or_else(|| invalid("missing snapshot path"))?;
    let metadata = std::fs::metadata(path).map_err(|e| Error::from_io(&e))?;
    let mut moved: std::ffi::c_int = 0;
    // SAFETY: the borrowed connection stays open, and HAS_MOVED writes only
    // to the supplied int for the duration of this synchronous call.
    #[allow(unsafe_code)]
    let rc = unsafe {
        ffi::sqlite3_file_control(
            conn.handle(),
            c"main".as_ptr(),
            ffi::SQLITE_FCNTL_HAS_MOVED,
            std::ptr::addr_of_mut!(moved).cast(),
        )
    };
    if rc != ffi::SQLITE_OK || moved != 0 {
        return Err(invalid("cannot verify open snapshot file identity"));
    }
    Ok((metadata.dev(), metadata.ino()))
}

impl SnapshotReader {
    /// Read the store identity before acquiring the rotation lock. Callers
    /// compare it with the identity in the subsequently pinned snapshot.
    pub fn source_id(path: &Path) -> Result<String> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(storage_err)?;
        let site = required(&conn, "site_id")?;
        parse_id(&site)?;
        Ok(site)
    }

    pub fn open(path: &Path) -> Result<Self> {
        register_vec()?;
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(storage_err)?;
        conn.execute_batch("BEGIN").map_err(storage_err)?;
        let site_id = required(&conn, "site_id")?;
        parse_id(&site_id)?;
        let embedding_dim = required(&conn, "embedding_dim")?
            .parse::<usize>()
            .map_err(|_| invalid("bad dimension"))?;
        let model = required(&conn, "embedding_model")?;
        if embedding_dim == 0
            || required(&conn, "vector_schema_version")? != VECTOR_SCHEMA_VERSION
            || required(&conn, "vector_metric")? != "cosine"
        {
            return Err(invalid("unsupported vector layout"));
        }
        let mut checksums = Vec::new();
        {
            let mut stmt = conn
                .prepare("SELECT version,checksum FROM _migrations ORDER BY version")
                .map_err(storage_err)?;
            let mut rows = stmt.query([]).map_err(storage_err)?;
            while let Some(row) = rows.next().map_err(storage_err)? {
                if row.get::<_, i64>(0).map_err(storage_err)? != checksums.len() as i64 + 1 {
                    return Err(invalid("migration gap"));
                }
                checksums.push(row.get::<_, String>(1).map_err(storage_err)?);
            }
        }
        check_schema(&checksums)?;
        archive::check_inventory(&conn, checksums.len())?;
        Ok(Self {
            store: SqliteStore {
                conn,
                embedding_dim,
                site_id,
            },
            checksums,
            model,
        })
    }

    /// Verify that the named file still identifies this SQLite connection.
    /// A path lookup alone can point at a replacement with the same site ID.
    pub fn file_identity(&self) -> Result<(u64, u64)> {
        connection_identity(&self.store.conn)
    }

    pub fn site_id(&self) -> &str {
        self.store.site_id()
    }

    /// A single ordered cursor and bounded relation batches, not list pages
    /// from different connections. No foreign link identifiers leave the store.
    pub fn visit_active(
        &self,
        ns: &Namespace,
        mut visitor: impl FnMut(MemoryNote, bool) -> Result<()>,
    ) -> Result<usize> {
        let store = &self.store;
        let scope = ns.as_db_string();
        check_edges(&store.conn, &scope)?;
        let expected:i64=store.conn.query_row("SELECT count(*) FROM memories WHERE namespace=?1 AND archived_at IS NULL AND superseded_by IS NULL",[&scope],|r|r.get(0)).map_err(storage_err)?;
        let mut stmt=store.conn.prepare("SELECT m.*, EXISTS (SELECT 1 FROM anchor_observations o WHERE o.memory_id=m.memory_id AND o.namespace=?1 AND o.status IN ('changed','missing')) FROM memories m WHERE namespace=?1 AND archived_at IS NULL AND superseded_by IS NULL ORDER BY memory_id").map_err(storage_err)?;
        let drift_col = stmt.column_count() - 1;
        let mut rows = stmt.query([&scope]).map_err(storage_err)?;
        let mut count = 0;
        let mut batch = Vec::with_capacity(64);
        let mut drift = Vec::with_capacity(64);
        loop {
            while batch.len() < 64 {
                let Some(row) = rows.next().map_err(storage_err)? else {
                    break;
                };
                batch.push(row_to_bare_note(row)?);
                drift.push(row.get::<_, bool>(drift_col).map_err(storage_err)?);
            }
            if batch.is_empty() {
                break;
            }
            attach_relations(&store.conn, &mut batch)?;
            let ids: Vec<_> = batch.iter().map(|m| m.id.clone()).collect();
            let contested = store.active_contradicts(ns, &ids)?;
            let pending = if self.checksums.len() >= 21 {
                store.pending_dependency_reviews(ns, &ids)?
            } else {
                // Older stores lack purge warnings. Without those tables a
                // dependency cannot safely be certified as reviewed.
                batch
                    .iter()
                    .filter(|m| m.links.iter().any(|l| l.link_type.is_dependency()))
                    .map(|m| m.id.clone())
                    .collect()
            };
            for (mut note, changed) in batch.drain(..).zip(drift.drain(..)) {
                note.contested = contested.contains(&note.id);
                let review = changed || pending.contains(&note.id);
                visitor(note, review)?;
                count += 1;
            }
        }
        if expected != count as i64 {
            return Err(invalid("incomplete portable read"));
        }
        Ok(count)
    }
}

fn check_schema(checksums: &[String]) -> Result<()> {
    let known = crate::migrations::snapshot_checksums()?;
    if !(19..=22).contains(&checksums.len()) || !known.starts_with(checksums) {
        return Err(invalid(
            "unsupported schema or migration checksums; upgrade the store first",
        ));
    }
    Ok(())
}

fn check_edges(conn: &Connection, ns: &str) -> Result<()> {
    let cross:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM memory_links l JOIN memories a ON a.memory_id=l.source_id JOIN memories b ON b.memory_id=l.target_id WHERE (a.namespace=?1) != (b.namespace=?1)) OR EXISTS(SELECT 1 FROM memories a JOIN memories b ON b.memory_id=a.superseded_by WHERE (a.namespace=?1) != (b.namespace=?1))", [ns], |r|r.get(0)).map_err(storage_err)?;
    if cross {
        return Err(invalid("cross-namespace relationship cannot be exported"));
    }
    Ok(())
}
