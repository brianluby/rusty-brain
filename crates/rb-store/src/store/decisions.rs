//! Exact decision inspection on the read pool. Neither read fetches raw links,
//! runs ranked recall, or acknowledges a dependency warning.

use super::core::in_read_snapshot;
use super::history::{load_history_anchors, source_status};
use super::internal::parse_id;
use super::review::{dependency_event_kind, DEPENDENCY_EVENT_PREDICATE};
use super::{SqliteStore, Store};
use crate::error::storage_err;
use rb_types::{
    normalize_choice_key, DecisionCurrent, DecisionDependent, DecisionEvent, DecisionHolder,
    DecisionImpact, DecisionObservation, DecisionStatus, Error, MemoryId, Namespace, Result,
    DECISION_MAX_LIMIT,
};

impl SqliteStore {
    /// Inspect exactly the current slot and its recorded evidence in one snapshot.
    pub fn decision_get(&self, ns: &Namespace, key: &str) -> Result<DecisionCurrent> {
        let choice_key = normalize_choice_key(key)?;
        in_read_snapshot(&self.conn, || {
            let Some(note) = self.choice_holder(ns, &choice_key)? else {
                return Ok(DecisionCurrent {
                    status: DecisionStatus::Absent,
                    choice_key,
                    holder: None,
                    reason: None,
                });
            };
            let restriction = if note.is_quarantined() {
                Some("quarantined")
            } else if note.below_recall_confidence_floor() {
                Some("below recall confidence floor")
            } else {
                None
            };
            if let Some(reason) = restriction {
                return Ok(DecisionCurrent {
                    status: DecisionStatus::Restricted,
                    choice_key,
                    holder: None,
                    reason: Some(reason.into()),
                });
            }

            let ids = std::slice::from_ref(&note.id);
            let contested = self.active_contradicts(ns, ids)?.contains(&note.id);
            let dependency_review = self.pending_dependency_reviews(ns, ids)?.contains(&note.id);
            let anchors = load_history_anchors(&self.conn, &note.id, &ns.as_db_string())?;
            let source_status =
                source_status(&anchors, &note.related_files, note.session_id.as_deref());
            let observations = self
                .anchor_observations(ns, &note.id)?
                .into_iter()
                .map(|stored| DecisionObservation {
                    observation: stored.observation,
                    state: stored.state,
                    observed_at: stored.observed_at,
                })
                .collect();
            Ok(DecisionCurrent {
                status: DecisionStatus::Available,
                holder: Some(DecisionHolder {
                    id: note.id,
                    choice_key: choice_key.clone(),
                    memory_type: note.memory_type,
                    content: note.content,
                    context: note.context,
                    confidence: note.confidence,
                    trust_class: note.trust_class,
                    human_curated: note.human_curated,
                    origin_user: note.origin_user,
                    origin_host: note.origin_host,
                    origin_agent: note.origin_agent,
                    origin_source: note.origin_source,
                    origin_channel: note.origin_channel,
                    session_id: note.session_id,
                    anchors,
                    source_status,
                    observations,
                    contested,
                    dependency_review,
                }),
                choice_key,
                reason: None,
            })
        })
    }

    /// One statement pins a page. The exclusive cursor counts whole dependents,
    /// not links or events; later calls may observe later commits.
    pub fn decision_impact(
        &self,
        ns: &Namespace,
        source_id: &MemoryId,
        after: Option<&MemoryId>,
        limit: usize,
    ) -> Result<DecisionImpact> {
        if !(1..=DECISION_MAX_LIMIT).contains(&limit) {
            return Err(Error::InvalidArgument(format!(
                "decision impact limit must be 1..={DECISION_MAX_LIMIT}"
            )));
        }
        let mut stmt = self
            .conn
            .prepare_cached(impact_sql())
            .map_err(storage_err)?;
        let mut rows = stmt
            .query(rusqlite::params![
                ns.as_db_string(),
                source_id.to_string(),
                after.map(ToString::to_string).unwrap_or_default(),
                limit + 1,
                chrono::Utc::now().timestamp(),
            ])
            .map_err(storage_err)?;
        let mut items: Vec<DecisionDependent> = Vec::new();
        let mut next_after = None;
        while let Some(row) = rows.next().map_err(storage_err)? {
            let id = parse_id(&row.get::<_, String>(0).map_err(storage_err)?)?;
            if let Some(last) = items.last() {
                if items.len() == limit && last.id != id {
                    next_after = Some(last.id.clone());
                    break;
                }
            }
            let op: String = row.get(1).map_err(storage_err)?;
            let event = DecisionEvent {
                event: dependency_event_kind(&op),
                purged: op == "purge",
                seq: row.get(2).map_err(storage_err)?,
                at: row.get(3).map_err(storage_err)?,
            };
            match items.last_mut() {
                Some(last) if last.id == id => last.events.push(event),
                _ => items.push(DecisionDependent {
                    id,
                    events: vec![event],
                    snoozed: row.get(4).map_err(storage_err)?,
                }),
            }
        }
        Ok(DecisionImpact {
            source_id: source_id.clone(),
            items,
            truncated: next_after.is_some(),
            next_after,
        })
    }
}

// A purge removes the source and its links. While the source exists, a NULL
// lower bound skips the entire dependent-first marker index. After purge, the
// live dependent scopes each marker even after a rename or loss of the log.
pub(super) fn impact_sql() -> &'static str {
    static SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!(
        "WITH page AS (
             SELECT l.source_id AS id, COALESCE(rs.snooze_until > ?5, 0) AS snoozed,
                    MAX(CASE WHEN o.op = 'feedback' THEN o.seq END) AS wrong_seq,
                    MAX(CASE WHEN o.op = 'supersede' THEN o.seq END) AS supersede_seq,
                    MAX(CASE WHEN o.op = 'archive' THEN o.seq END) AS archive_seq
             FROM memories d
             CROSS JOIN memory_links l ON l.target_id = d.memory_id
             CROSS JOIN memories m ON m.memory_id = l.source_id
             LEFT JOIN review_state rs ON rs.namespace = m.namespace
                  AND rs.item_key = 'dependency_changed:' || m.memory_id
             CROSS JOIN memory_oplog o ON o.memory_id = l.target_id
             WHERE d.memory_id = ?2 AND d.namespace = ?1 AND l.source_id > ?3
               AND m.namespace = ?1 AND m.archived_at IS NULL AND m.superseded_by IS NULL
               AND o.seq > COALESCE(rs.reviewed_seq, 0) AND {DEPENDENCY_EVENT_PREDICATE}
             GROUP BY l.source_id ORDER BY l.source_id LIMIT ?4
         ), purged AS (
             SELECT p.dependent_id, p.purge_seq, p.at, COALESCE(rs.snooze_until > ?5, 0) AS snoozed
             FROM purged_dependencies p
             CROSS JOIN memories m ON m.memory_id = p.dependent_id
             LEFT JOIN review_state rs ON rs.namespace = m.namespace
                  AND rs.item_key = 'dependency_changed:' || m.memory_id
             WHERE p.source_id = ?2 AND p.dependent_id > (
                 SELECT ?3 WHERE NOT EXISTS (SELECT 1 FROM memories WHERE memory_id = ?2)
             )
               AND m.namespace = ?1 AND m.archived_at IS NULL AND m.superseded_by IS NULL
               AND p.purge_seq > COALESCE(rs.reviewed_seq, 0)
             ORDER BY p.dependent_id LIMIT ?4
         )
         SELECT page.id, o.op, o.seq, o.at, page.snoozed
         FROM page CROSS JOIN memory_oplog o ON o.seq IN (page.wrong_seq, page.supersede_seq, page.archive_seq)
         UNION ALL
         SELECT dependent_id, 'purge', purge_seq, at, snoozed FROM purged
         ORDER BY 1, 3"
    )
    });
    &SQL
}
