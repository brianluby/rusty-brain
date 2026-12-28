//! Eval-only ranked expansion. Neither the general graph walk nor `get_many`
//! is suitable here: they follow other edge types or load unbounded links.

use super::core::{build_recall_predicate, load_anchors_batch, row_to_bare_note};
use super::internal::WHITESPACE;
use super::*;
use crate::error::storage_err;
use rb_types::{GraphBatch, GraphRequest, GraphTarget};
use rusqlite::{params_from_iter, StatementStatus};

// The linker only authors `similar`; an unset hint bit alone proves nothing
// on pre-020 rows. Merge copies have no link event. Match the latest event by
// global IDs and type, not namespace (renames leave the log untouched).
macro_rules! authored {
    () => {
        "l.link_type = 'references' AND l.is_similarity_hint = 0
         AND typeof(l.reason) = 'text' AND instr(l.reason, char(0)) = 0
         AND lower(trim(l.reason, ?3)) NOT IN ('', 'similar', 'unknown')
         AND (SELECT o.op FROM memory_oplog o WHERE o.memory_id = l.source_id
              AND CASE WHEN o.op IN ('link', 'unlink') THEN
                  json_extract(o.details, '$.target') = l.target_id
                  AND json_extract(o.details, '$.type') = l.link_type END
              ORDER BY o.seq DESC LIMIT 1) = 'link'"
    };
}

pub(super) const PREFIX: &str = concat!(
    "SELECT 1 FROM memory_links l WHERE l.source_id = ?1 AND l.target_id = ?2 AND ",
    authored!()
);

// Return the shorter-path flag rather than filtering on it: visited targets
// still consume ranking slots. Full windows are conservatively truncated.
pub(super) const WINDOW: &str = concat!(
    "SELECT l.target_id, EXISTS (
         SELECT 1 FROM memory_links d WHERE d.source_id = ?2
           AND d.target_id = l.target_id AND d.link_type <> 'derived_from')
     FROM memory_links l WHERE l.source_id = ?1 AND ",
    authored!(),
    " ORDER BY l.target_id LIMIT 8"
);

impl SqliteStore {
    /// Verify both directed edges, filter all three nodes and collect warning
    /// inputs in one view matching the opening ranked recall revision.
    pub fn graph_paths(&self, request: &GraphRequest) -> Result<GraphBatch> {
        let tx = self.conn.unchecked_transaction().map_err(storage_err)?;
        if self.revision_in_view()? != request.generation {
            return Err(Error::Storage("graph recall revision changed".into()));
        }
        let batch = self.graph_batch(request)?;
        tx.commit().map_err(storage_err)?;
        Ok(batch)
    }

    fn graph_batch(&self, request: &GraphRequest) -> Result<GraphBatch> {
        let ns = &request.namespace;
        let (predicate, mut params) = build_recall_predicate(ns, &request.filter)?;
        if !request.filter.state.is_active() || request.bridges.is_empty() {
            return Ok(GraphBatch::default());
        }
        let eligible = format!("{predicate} AND m.superseded_by IS NULL");
        let mut node = self
            .conn
            .prepare_cached(&format!(
                "SELECT 1 FROM memories m WHERE m.memory_id = ?{} AND {eligible}",
                params.len() + 1
            ))
            .map_err(storage_err)?;
        let mut allowed = |id: &str| {
            let bindings = params
                .iter()
                .map(Box::as_ref)
                .chain(std::iter::once(&id as &dyn rusqlite::ToSql));
            node.exists(params_from_iter(bindings)).map_err(storage_err)
        };
        let seed = request.seed.to_string();
        if !allowed(&seed)? {
            return Ok(GraphBatch::default());
        }
        let mut batch = GraphBatch {
            truncated: request.bridges.len() > 4,
            ..Default::default()
        };
        let mut prefix = self.conn.prepare_cached(PREFIX).map_err(storage_err)?;
        let mut window = self.conn.prepare(WINDOW).map_err(storage_err)?;
        let mut targets: Vec<(MemoryId, Vec<MemoryId>)> = Vec::new();
        for (i, bridge) in request.bridges.iter().take(4).enumerate() {
            if *bridge == request.seed || request.bridges[..i].contains(bridge) {
                continue;
            }
            let key = bridge.to_string();
            if !prefix
                .exists([seed.as_str(), &key, WHITESPACE])
                .map_err(storage_err)?
                || !allowed(&key)?
            {
                continue;
            }
            let start = batch.examined;
            let rows = window
                .query_map([key.as_str(), &seed, WHITESPACE], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
                })
                .map_err(storage_err)?;
            for row in rows {
                let (raw, shorter) = row.map_err(storage_err)?;
                batch.examined += 1;
                if shorter || raw == seed {
                    continue;
                }
                let target = raw.parse::<MemoryId>()?;
                if request.seen.contains(&target) {
                    continue;
                }
                if let Some((_, bridges)) = targets.iter_mut().find(|(id, _)| *id == target) {
                    bridges.push(bridge.clone());
                } else {
                    targets.push((target, vec![bridge.clone()]));
                }
            }
            batch.truncated |= batch.examined - start == 8;
            batch.vm_steps += usize::try_from(window.reset_status(StatementStatus::VmStep))
                .map_err(|_| Error::Storage("graph window VM counter overflow".into()))?;
        }
        if targets.is_empty() {
            return Ok(batch);
        }

        // Carry the window position through the keyed lookup. A rejected node
        // never opens a slot for another edge or requires decoding its note.
        let mut sql = String::from("WITH candidates(pos, id) AS (VALUES ");
        for (i, (target, _)) in targets.iter().enumerate() {
            params.push(Box::new(target.to_string()));
            if i > 0 {
                sql.push(',');
            }
            sql.push_str(&format!("({i}, ?{})", params.len()));
        }
        sql.push_str(&format!(
            ") SELECT c.pos, m.* FROM candidates c CROSS JOIN memories m
            ON m.memory_id = c.id WHERE {eligible} ORDER BY c.pos"
        ));
        let mut stmt = self.conn.prepare(&sql).map_err(storage_err)?;
        let mut rows = stmt
            .query(params_from_iter(params.iter()))
            .map_err(storage_err)?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next().map_err(storage_err)? {
            let i = row.get::<_, usize>(0).map_err(storage_err)?;
            let note = row_to_bare_note(row)?;
            ids.push(note.id.clone());
            batch.targets.push(GraphTarget {
                bridges: std::mem::take(&mut targets[i].1),
                note,
                observations: Vec::new(),
                dependency_review: false,
            });
        }
        let mut anchors = load_anchors_batch(&self.conn, &ids.iter().collect::<Vec<_>>())?;
        let contested = self.active_contradicts(ns, &ids)?;
        let pending = self.pending_dependency_reviews(ns, &ids)?;
        let mut observations = self.anchor_observations_many(ns, &ids)?;
        for target in &mut batch.targets {
            let id = &target.note.id;
            target.note.anchors = anchors.remove(id).unwrap_or_default();
            target.note.contested = contested.contains(id);
            target.dependency_review = pending.contains(id);
            target.observations = observations.remove(id).unwrap_or_default();
        }
        Ok(batch)
    }
}
