//! Review-queue generation and snooze persistence (PRD 2026-07-02
//! contradiction/dedup review).
//!
//! Read side: [`SqliteStore::review_queue`] surfaces, in priority order,
//! active contradiction pairs, near-duplicate pairs (via the ONE similarity
//! definition, [`SqliteStore::near_duplicates`]), and low-confidence /
//! stale-never-recalled singles. Write side: small helpers that persist
//! snoozes in the additive `review_state` table (migration 010) and append
//! the `review_resolve` / `review_sweep` oplog rows (REV-4 audit).

use super::internal::{immediate_tx, parse_id};
use super::*;
use crate::error::storage_err;
use rb_types::{
    review_item_key, ReviewItem, ReviewMember, ReviewPlan, ReviewReason, ReviewTotals,
    REVIEW_LOW_CONFIDENCE_BOUND, REVIEW_MAX_LIMIT, REVIEW_MAX_SNOOZE_DAYS, REVIEW_MIN_THRESHOLD,
    REVIEW_STALE_DAYS,
};
use std::collections::HashSet;

/// Bound on the near-dup anchor scan per sweep (the consolidation
/// `batch_limit` idea): each anchor costs one vec0 KNN probe, so the scan is
/// O(budget) probes no matter how large the namespace. Anchors outside the
/// window may never be reached (deterministic oldest-first order).
const NEAR_DUP_SCAN_BUDGET: usize = 200;
/// Max near-duplicates fetched per anchor (the write-time suppression bound).
const NEAR_DUP_PER_ANCHOR: usize = 8;

/// Parameters for one review-queue generation pass (REV-1/REV-3).
#[derive(Debug, Clone, Copy)]
pub struct ReviewQueueParams {
    /// Raw cosine-similarity bound for the near-dup tier (the
    /// `near_duplicates()` unit). Validated to
    /// `REVIEW_MIN_THRESHOLD..=1.0` fail-closed.
    pub threshold: f32,
    /// Max queue items emitted (1..=`REVIEW_MAX_LIMIT`); totals still report
    /// the full per-tier counts.
    pub limit: usize,
    /// When set, only items with a member touched by an oplog row with
    /// `seq > since` qualify (REV-3 `--since`).
    pub since: Option<u64>,
    /// Include the evidence items (`anchor_changed`, `dependency_changed`).
    /// Off for a policy pass: no policy acts on them, and listing them
    /// would use up the queue slots the pass needs for its own items.
    pub evidence_items: bool,
}

/// The snooze-exclusion probe, resolved INSIDE each bounded tier query (the
/// PR #58 contested-filter lesson: post-filtering a fetch window silently
/// under-fills the limit). `{key}` is the SQL expression computing the
/// canonical item key for the row.
fn not_snoozed_sql(key_expr: &str, ns_param: usize, now_param: usize) -> String {
    format!(
        "({key_expr}) NOT IN (SELECT item_key FROM review_state
             WHERE namespace = ?{ns_param}
               AND snooze_until IS NOT NULL AND snooze_until > ?{now_param})"
    )
}

macro_rules! dependency_link_predicate {
    () => {
        "l.link_type IN ('extends', 'implements', 'derived_from')"
    };
}
pub(super) const DEPENDENCY_LINK_PREDICATE: &str = dependency_link_predicate!();

/// What makes an oplog row `o` on a link `l`'s target `d` a dependency event
/// (openspec `dependency-review`): the link is a dependency
/// (`LinkType::is_dependency`), and the target was superseded or archived
/// and still is, or was marked wrong. Events from before the link existed do
/// not count: a memory that deliberately builds on an already-retired one
/// was written knowing it. "Before" is decided by oplog position against the
/// `link` row written with the edge, because both carry whole-second
/// timestamps and often share one. An edge with no `link` row (copied onto a
/// merged memory) falls back to comparing the timestamps.
pub(super) const DEPENDENCY_EVENT_PREDICATE: &str = concat!(
    dependency_link_predicate!(),
    "
               AND ((o.op IN ('supersede', 'archive') AND d.archived_at IS NOT NULL)
                 OR (o.op = 'feedback' AND json_extract(o.details, '$.kind') = 'wrong'))
               AND CASE WHEN (SELECT MAX(lo.seq) FROM memory_oplog lo
                               WHERE lo.memory_id = l.source_id AND lo.op = 'link'
                                 AND json_extract(lo.details, '$.target') = l.target_id
                                 AND json_extract(lo.details, '$.type') = l.link_type) IS NULL
                        THEN o.at >= l.created_at
                        ELSE o.seq > (SELECT MAX(lo.seq) FROM memory_oplog lo
                               WHERE lo.memory_id = l.source_id AND lo.op = 'link'
                                 AND json_extract(lo.details, '$.target') = l.target_id
                                 AND json_extract(lo.details, '$.type') = l.link_type)
                   END"
);

pub(super) fn dependency_event_kind(op: &str) -> rb_types::DependencyEventKind {
    match op {
        "supersede" => rb_types::DependencyEventKind::Superseded,
        "archive" | "purge" => rb_types::DependencyEventKind::Archived,
        _ => rb_types::DependencyEventKind::MarkedWrong,
    }
}

fn pending_purge_sql(alias: &str, since_param: Option<usize>) -> String {
    let since = since_param
        .map(|p| format!(" AND p.purge_seq > ?{p}"))
        .unwrap_or_default();
    format!(
        "EXISTS (SELECT 1 FROM purged_dependencies p
                  WHERE p.dependent_id = {alias}.memory_id
                    AND p.purge_seq > COALESCE((SELECT rs.reviewed_seq FROM review_state rs
                         WHERE rs.namespace = {alias}.namespace AND rs.item_key = 'dependency_changed:' || {alias}.memory_id), 0){since})"
    )
}

/// The dependency-review probe: the memory aliased `{alias}` depends on a
/// memory in the same namespace with a dependency event newer than the
/// point `{alias}` was last reviewed for its dependencies (and newer than
/// the `since` cursor, when given).
fn dependency_event_exists_sql(alias: &str, ns_param: usize, since_param: Option<usize>) -> String {
    let since = since_param
        .map(|p| format!(" AND o.seq > ?{p}"))
        .unwrap_or_default();
    format!(
        "({} OR EXISTS (SELECT 1 FROM memory_links l
                   JOIN memories d ON d.memory_id = l.target_id
                   JOIN memory_oplog o ON o.memory_id = l.target_id
                 WHERE l.source_id = {alias}.memory_id AND {DEPENDENCY_EVENT_PREDICATE}
                   AND d.namespace = ?{ns_param}
                   AND o.seq > COALESCE((SELECT rs.reviewed_seq FROM review_state rs
                          WHERE rs.namespace = {alias}.namespace AND rs.item_key = 'dependency_changed:' || {alias}.memory_id), 0){since}))",
        pending_purge_sql(alias, since_param)
    )
}

fn drift_exists_sql(ns_param: usize) -> String {
    format!(
        "EXISTS (SELECT 1 FROM anchor_observations ao
                     WHERE ao.memory_id = m.memory_id AND ao.namespace = ?{ns_param}
                       AND ao.status IN ('changed', 'missing'))"
    )
}

// Snoozing or hiding the evidence tier does not resolve the underlying evidence.
fn pending_evidence_sql(ns_param: usize) -> String {
    format!(
        "({} OR {})",
        drift_exists_sql(ns_param),
        dependency_event_exists_sql("m", ns_param, None)
    )
}

/// The `--since` probe: the memory aliased `{alias}` was touched by an oplog
/// row after the cursor.
fn touched_since_sql(alias: &str, since_param: usize) -> String {
    format!(
        "EXISTS (SELECT 1 FROM memory_oplog o WHERE o.memory_id = {alias}.memory_id
             AND o.seq > ?{since_param})"
    )
}

impl SqliteStore {
    pub(super) fn pair_has_pending_evidence(
        &self,
        ns: &Namespace,
        a: &MemoryId,
        b: &MemoryId,
    ) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM memories m
            WHERE m.namespace = ?1 AND m.memory_id IN (?2, ?3) AND {})",
            pending_evidence_sql(1)
        );
        self.conn
            .query_row(
                &sql,
                rusqlite::params![ns.as_db_string(), a.to_string(), b.to_string()],
                |row| row.get(0),
            )
            .map_err(storage_err)
    }

    /// Generate the review queue for `ns` (REV-1), priority-ordered:
    /// contradiction pairs, near-duplicate pairs, then low-confidence and
    /// stale-never-recalled singles. Read-only — this IS the dry-run, and the
    /// daemon's apply pass derives its actions from this same queue plus the
    /// pure `ReviewPolicy::plan_action`, so preview and mutation cannot
    /// diverge structurally.
    ///
    /// Sources of truth, deliberately not re-invented:
    /// - contradictions: the pair SQL below is the pairwise expression of
    ///   `active_contradicts` (both endpoints active AND in `ns`), pinned by
    ///   the `contradiction_items_agree_with_active_contradicts` drift test;
    /// - near-duplicates: [`SqliteStore::near_duplicates`] — the ONE
    ///   similarity definition (write-time suppression and the consolidation
    ///   job use the same function);
    /// - stale: the stats `never_recalled_live` predicate
    ///   (`access_count = 0`) plus the [`REVIEW_STALE_DAYS`] age bound.
    ///
    /// Snoozed items (unexpired `review_state.snooze_until`) are excluded
    /// inside each bounded query; `totals` count the actionable (unsnoozed)
    /// sets, with `totals.snoozed` reporting what is currently hidden.
    pub fn review_queue(
        &self,
        ns: &Namespace,
        params: &ReviewQueueParams,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<ReviewPlan> {
        // One read transaction for the whole queue: every tier reads a
        // count, then ids, then per-item detail, and a resolution committed
        // between those reads would otherwise make them disagree (a count
        // one too high reports a truncation that did not happen; an item
        // listed with nothing left to review). A caller already inside a
        // transaction keeps its own snapshot.
        if !self.conn.is_autocommit() {
            return self.review_queue_in_snapshot(ns, params, now);
        }
        let snapshot = self.conn.unchecked_transaction().map_err(storage_err)?;
        let plan = self.review_queue_in_snapshot(ns, params, now)?;
        snapshot.commit().map_err(storage_err)?;
        Ok(plan)
    }

    fn review_queue_in_snapshot(
        &self,
        ns: &Namespace,
        params: &ReviewQueueParams,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<ReviewPlan> {
        if !params.threshold.is_finite()
            || params.threshold < REVIEW_MIN_THRESHOLD
            || params.threshold > 1.0
        {
            return Err(Error::InvalidArgument(format!(
                "review threshold {} is out of range {REVIEW_MIN_THRESHOLD}..=1.0",
                params.threshold
            )));
        }
        if params.limit == 0 || params.limit > REVIEW_MAX_LIMIT as usize {
            return Err(Error::InvalidArgument(format!(
                "review limit {} is out of range 1..={REVIEW_MAX_LIMIT}",
                params.limit
            )));
        }
        let ns_str = ns.as_db_string();
        let now_ts = now.timestamp();
        let mut totals = ReviewTotals::default();
        let mut items: Vec<ReviewItem> = Vec::new();
        let mut truncated = false;

        // Currently-hidden items (unexpired snoozes): the gauge plus the
        // Rust-side probe for near-dup pairs (whose keys are computed here,
        // not in SQL).
        let snoozed_keys: HashSet<String> = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT item_key FROM review_state
                     WHERE namespace = ?1 AND snooze_until IS NOT NULL AND snooze_until > ?2",
                )
                .map_err(storage_err)?;
            let rows = stmt
                .query_map(rusqlite::params![ns_str, now_ts], |r| r.get::<_, String>(0))
                .map_err(storage_err)?;
            let mut out = HashSet::new();
            for r in rows {
                out.insert(r.map_err(storage_err)?);
            }
            out
        };
        totals.snoozed = snoozed_keys.len() as u64;

        // --- tier 1: active contradiction pairs -----------------------------
        // Canonical pair form (lo < hi, TEXT/BINARY order — the same order
        // `review_item_key` produces) collapses a<->b and b<->a edges into one
        // row. Both endpoints must be ACTIVE and IN `ns`: the pairwise
        // expression of `active_contradicts` (see the drift test).
        let since_frag = match params.since {
            // ?3 below is the since cursor in both pair-side probes.
            Some(_) => format!(
                " AND ({} OR {})",
                touched_since_sql("a", 3),
                touched_since_sql("b", 3)
            ),
            None => String::new(),
        };
        let pairs_cte = format!(
            "SELECT DISTINCT
                CASE WHEN l.source_id < l.target_id THEN l.source_id ELSE l.target_id END AS lo,
                CASE WHEN l.source_id < l.target_id THEN l.target_id ELSE l.source_id END AS hi
             FROM memory_links l
               JOIN memories a ON a.memory_id = l.source_id
               JOIN memories b ON b.memory_id = l.target_id
             WHERE l.link_type = 'contradicts'
               AND a.archived_at IS NULL AND b.archived_at IS NULL
               AND a.namespace = ?1 AND b.namespace = ?1{since_frag}"
        );
        let not_snoozed = not_snoozed_sql("'contradiction:' || p.lo || ':' || p.hi", 1, 2);
        let mut pair_params: Vec<Box<dyn rusqlite::ToSql>> =
            vec![Box::new(ns_str.clone()), Box::new(now_ts)];
        if let Some(since) = params.since {
            pair_params.push(Box::new(i64::try_from(since).unwrap_or(i64::MAX)));
        }
        let refs: Vec<&dyn rusqlite::ToSql> = pair_params.iter().map(|b| b.as_ref()).collect();
        let count: i64 = self
            .conn
            .query_row(
                &format!("SELECT COUNT(*) FROM ({pairs_cte}) p WHERE {not_snoozed}"),
                refs.as_slice(),
                |r| r.get(0),
            )
            .map_err(storage_err)?;
        totals.contradictions = u64::try_from(count).unwrap_or(0);
        {
            let remaining = params.limit.saturating_sub(items.len());
            let mut stmt = self
                .conn
                .prepare(&format!(
                    "SELECT p.lo, p.hi FROM ({pairs_cte}) p WHERE {not_snoozed}
                     ORDER BY p.lo, p.hi LIMIT {remaining}"
                ))
                .map_err(storage_err)?;
            let mut rows = stmt.query(refs.as_slice()).map_err(storage_err)?;
            while let Some(row) = rows.next().map_err(storage_err)? {
                let lo: String = row.get(0).map_err(storage_err)?;
                let hi: String = row.get(1).map_err(storage_err)?;
                let lo = parse_id(&lo)?;
                let hi = parse_id(&hi)?;
                items.push(ReviewItem {
                    key: review_item_key(ReviewReason::Contradiction, &[lo.clone(), hi.clone()]),
                    reason: ReviewReason::Contradiction,
                    members: vec![
                        self.review_member(&lo, now_ts)?,
                        self.review_member(&hi, now_ts)?,
                    ],
                    similarity: None,
                    drift: Vec::new(),
                    dependencies: Vec::new(),
                    more_dependencies: 0,
                });
            }
        }
        truncated |= totals.contradictions > items.len() as u64;

        // --- anchor drift (evidence item, priority 2) ------------------------
        // A live memory whose latest observation of any hashed file anchor
        // is `changed` or `missing`. It points at specific evidence, so it
        // ranks directly after contradictions.
        if params.evidence_items {
            let drift_since = match params.since {
                Some(_) => format!(" AND {}", touched_since_sql("m", 3)),
                None => String::new(),
            };
            let drift_where = format!(
                "m.namespace = ?1 AND m.archived_at IS NULL AND m.superseded_by IS NULL
                 AND {}{drift_since}
                 AND {}",
                drift_exists_sql(1),
                not_snoozed_sql("'anchor_changed:' || m.memory_id", 1, 2)
            );
            let (drift_count, drift_ids) = self.single_tier(
                &drift_where,
                "m.created_at ASC, m.memory_id ASC",
                refs.as_slice(),
                params.limit.saturating_sub(items.len()),
            )?;
            totals.anchor_changed = drift_count;
            for id in &drift_ids {
                items.push(ReviewItem {
                    key: review_item_key(ReviewReason::AnchorChanged, std::slice::from_ref(id)),
                    reason: ReviewReason::AnchorChanged,
                    members: vec![self.review_member(id, now_ts)?],
                    similarity: None,
                    drift: self.drifted_observations(ns, id)?,
                    dependencies: Vec::new(),
                    more_dependencies: 0,
                });
            }
            truncated |= drift_count > drift_ids.len() as u64;
        }

        // --- retired or disputed dependencies (evidence item, priority 3) ---
        if params.evidence_items {
            let dependency_where = format!(
                "m.namespace = ?1 AND m.archived_at IS NULL AND m.superseded_by IS NULL
                 AND {}
                 AND {}",
                dependency_event_exists_sql("m", 1, params.since.map(|_| 3)),
                not_snoozed_sql("'dependency_changed:' || m.memory_id", 1, 2)
            );
            let (dependency_count, dependency_ids) = self.single_tier(
                &dependency_where,
                "m.created_at ASC, m.memory_id ASC",
                refs.as_slice(),
                params.limit.saturating_sub(items.len()),
            )?;
            totals.dependency_changed = dependency_count;
            for id in &dependency_ids {
                let (dependencies, more_dependencies) = self.dependency_events(ns, id)?;
                // The tier's reads are separate statements. If the item was
                // resolved between them it has no events left: leave it out
                // rather than list an item with nothing to review.
                if dependencies.is_empty() {
                    continue;
                }
                items.push(ReviewItem {
                    key: review_item_key(ReviewReason::DependencyChanged, std::slice::from_ref(id)),
                    reason: ReviewReason::DependencyChanged,
                    members: vec![self.review_member(id, now_ts)?],
                    similarity: None,
                    drift: Vec::new(),
                    dependencies,
                    more_dependencies,
                });
            }
            truncated |= dependency_count > dependency_ids.len() as u64;
        }

        // --- tier 2: near-duplicate pairs ------------------------------------
        // Bounded anchor scan (deterministic oldest-first, the consolidation
        // order); each anchor probes `near_duplicates` — the ONE similarity
        // definition. A member joins at most one pair per sweep so a single
        // apply pass can never plan two mutations over the same memory;
        // a merged pair's new tip is ineligible for further automatic folds.
        let tier1_len = items.len();
        let anchor_since = match params.since {
            Some(_) => format!(" AND {}", touched_since_sql("m", 2)),
            None => String::new(),
        };
        let merge_filter = |ns_param| {
            if params.evidence_items {
                String::new()
            } else {
                format!(
                    " AND m.superseded_by IS NULL AND m.human_curated = 0
                    AND {} AND m.confidence >= {}
                    AND m.memory_type NOT IN ('architecture_decision','constraint','preference')
                    AND NOT EXISTS (SELECT 1 FROM memories p WHERE p.superseded_by=m.memory_id)
                    AND NOT EXISTS (SELECT 1 FROM memory_links l WHERE l.is_similarity_hint=0
                        AND (l.source_id=m.memory_id OR l.target_id=m.memory_id))
                    AND NOT {}",
                    super::core::RECALL_NOT_QUARANTINED_SQL,
                    f64::from(rb_types::RECALL_MIN_ELIGIBLE_CONFIDENCE),
                    pending_evidence_sql(ns_param)
                )
            }
        };
        let anchor_filter = merge_filter(1);
        let neighbor_filter = merge_filter(2);
        let anchors_sql = format!(
            "SELECT m.memory_id FROM memories m
             WHERE m.namespace = ?1 AND m.archived_at IS NULL AND m.choice_key IS NULL{anchor_filter}{anchor_since}
             ORDER BY m.created_at ASC, m.memory_id ASC LIMIT {NEAR_DUP_SCAN_BUDGET}"
        );
        let mut anchor_params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(ns_str.clone())];
        if let Some(since) = params.since {
            anchor_params.push(Box::new(i64::try_from(since).unwrap_or(i64::MAX)));
        }
        let anchor_refs: Vec<&dyn rusqlite::ToSql> =
            anchor_params.iter().map(|b| b.as_ref()).collect();
        let anchors: Vec<MemoryId> = {
            let mut stmt = self.conn.prepare(&anchors_sql).map_err(storage_err)?;
            let rows = stmt
                .query_map(anchor_refs.as_slice(), |r| r.get::<_, String>(0))
                .map_err(storage_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(parse_id(&r.map_err(storage_err)?)?);
            }
            out
        };
        let mut consumed: HashSet<String> = HashSet::new();
        for anchor in &anchors {
            if consumed.contains(&anchor.to_string()) {
                continue;
            }
            let dups = self.near_duplicates_inner(
                ns,
                anchor,
                params.threshold,
                NEAR_DUP_PER_ANCHOR,
                Some(&neighbor_filter),
            )?;
            let policy_anchor = if !params.evidence_items && !dups.is_empty() {
                self.get_memory(anchor)?
            } else {
                None
            };
            for (dup, similarity) in dups {
                if consumed.contains(&dup.to_string()) {
                    continue;
                }
                let key =
                    review_item_key(ReviewReason::NearDuplicate, &[anchor.clone(), dup.clone()]);
                if snoozed_keys.contains(&key) {
                    // A snoozed pair neither surfaces nor consumes its
                    // members — the anchor may still pair with another twin.
                    continue;
                }
                if params.evidence_items {
                    if self.contradiction_pair_active(ns, anchor, &dup)? {
                        continue;
                    }
                } else {
                    let (Some(a), Some(b)) = (policy_anchor.as_ref(), self.get_memory(&dup)?)
                    else {
                        continue;
                    };
                    if !self.automatically_equivalent(a, &b, DuplicateIntent::PolicyMerge)? {
                        continue;
                    }
                }
                totals.near_duplicates += 1;
                consumed.insert(anchor.to_string());
                consumed.insert(dup.to_string());
                if items.len() < params.limit {
                    items.push(ReviewItem {
                        key,
                        reason: ReviewReason::NearDuplicate,
                        members: vec![
                            self.review_member(anchor, now_ts)?,
                            self.review_member(&dup, now_ts)?,
                        ],
                        similarity: Some(similarity),
                        drift: Vec::new(),
                        dependencies: Vec::new(),
                        more_dependencies: 0,
                    });
                }
                break; // one pair per anchor per sweep
            }
        }
        truncated |= totals.near_duplicates > (items.len() - tier1_len) as u64;

        // --- tier 3: low-confidence, then stale never-recalled ----------------
        let single_since = match params.since {
            Some(_) => format!(" AND {}", touched_since_sql("m", 4)),
            None => String::new(),
        };
        let mut single_params: Vec<Box<dyn rusqlite::ToSql>> = vec![
            Box::new(ns_str.clone()),
            Box::new(now_ts),
            Box::new(f64::from(REVIEW_LOW_CONFIDENCE_BOUND)),
        ];
        if let Some(since) = params.since {
            single_params.push(Box::new(i64::try_from(since).unwrap_or(i64::MAX)));
        }
        let single_refs: Vec<&dyn rusqlite::ToSql> =
            single_params.iter().map(|b| b.as_ref()).collect();

        let low_where = format!(
            "m.namespace = ?1 AND m.archived_at IS NULL AND m.confidence < ?3{single_since}
             AND {}",
            not_snoozed_sql("'low_confidence:' || m.memory_id", 1, 2)
        );
        let (low_count, low_ids) = self.single_tier(
            &low_where,
            "m.confidence ASC, m.created_at ASC, m.memory_id ASC",
            single_refs.as_slice(),
            params.limit.saturating_sub(items.len()),
        )?;
        totals.low_confidence = low_count;
        for id in &low_ids {
            items.push(ReviewItem {
                key: review_item_key(ReviewReason::LowConfidence, std::slice::from_ref(id)),
                reason: ReviewReason::LowConfidence,
                members: vec![self.review_member(id, now_ts)?],
                similarity: None,
                drift: Vec::new(),
                dependencies: Vec::new(),
                more_dependencies: 0,
            });
        }
        truncated |= low_count > low_ids.len() as u64;

        // Stale: the stats never-recalled predicate (`access_count = 0`) plus
        // the age bound; low-confidence rows are excluded so a memory is
        // listed once, under its higher tier.
        let stale_cutoff = now_ts - i64::from(REVIEW_STALE_DAYS) * 86_400;
        let mut stale_params: Vec<Box<dyn rusqlite::ToSql>> = vec![
            Box::new(ns_str.clone()),
            Box::new(now_ts),
            Box::new(f64::from(REVIEW_LOW_CONFIDENCE_BOUND)),
        ];
        if let Some(since) = params.since {
            stale_params.push(Box::new(i64::try_from(since).unwrap_or(i64::MAX)));
        }
        stale_params.push(Box::new(stale_cutoff));
        let stale_cutoff_param = stale_params.len();
        let stale_refs: Vec<&dyn rusqlite::ToSql> =
            stale_params.iter().map(|b| b.as_ref()).collect();
        let stale_where = format!(
            "m.namespace = ?1 AND m.archived_at IS NULL AND m.access_count = 0
             AND m.created_at < ?{stale_cutoff_param} AND m.confidence >= ?3{single_since}
             AND {}",
            not_snoozed_sql("'stale_never_recalled:' || m.memory_id", 1, 2)
        );
        let (stale_count, stale_ids) = self.single_tier(
            &stale_where,
            "m.created_at ASC, m.memory_id ASC",
            stale_refs.as_slice(),
            params.limit.saturating_sub(items.len()),
        )?;
        totals.stale_never_recalled = stale_count;
        for id in &stale_ids {
            items.push(ReviewItem {
                key: review_item_key(ReviewReason::StaleNeverRecalled, std::slice::from_ref(id)),
                reason: ReviewReason::StaleNeverRecalled,
                members: vec![self.review_member(id, now_ts)?],
                similarity: None,
                drift: Vec::new(),
                dependencies: Vec::new(),
                more_dependencies: 0,
            });
        }
        truncated |= stale_count > stale_ids.len() as u64;

        Ok(ReviewPlan {
            items,
            totals,
            policy: None,
            planned: Vec::new(),
            truncated,
        })
    }

    /// The events that put `id` up for dependency review: for each memory it
    /// depends on, the latest unreviewed supersede, archive or wrong-feedback
    /// event, oldest first.
    ///
    /// Always ALL of the memory's unreviewed events, whatever `--since`
    /// cursor selected the item. A resolution acknowledges everything up to
    /// the highest position it was shown, so an older pending event that was
    /// left out of the listing would be acknowledged without ever having
    /// been shown.
    fn dependency_events(
        &self,
        ns: &Namespace,
        id: &MemoryId,
    ) -> Result<(Vec<rb_types::DependencyEvent>, u32)> {
        let sql = format!(
            "SELECT l.target_id, o.op, o.at, d.summary, o.seq
             FROM memory_links l
             JOIN memories d ON d.memory_id = l.target_id
             JOIN memory_oplog o ON o.memory_id = l.target_id
             WHERE l.source_id = ?2 AND {DEPENDENCY_EVENT_PREDICATE}
               AND d.namespace = ?1
               AND o.seq > COALESCE((SELECT rs.reviewed_seq FROM review_state rs
                                      WHERE rs.namespace = ?1 AND rs.item_key = 'dependency_changed:' || ?2), 0)
             UNION ALL
             SELECT p.source_id, 'purge', p.at, '', p.purge_seq
             FROM purged_dependencies p JOIN memories m ON m.memory_id = p.dependent_id
             WHERE p.dependent_id = ?2 AND m.namespace = ?1
               AND p.purge_seq > COALESCE((SELECT rs.reviewed_seq FROM review_state rs
                                            WHERE rs.namespace = ?1 AND rs.item_key = 'dependency_changed:' || ?2), 0)
             ORDER BY 5"
        );
        let params: Vec<rusqlite::types::Value> =
            vec![ns.as_db_string().into(), id.to_string().into()];
        let mut stmt = self.conn.prepare(&sql).map_err(storage_err)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })
            .map_err(storage_err)?;
        let mut out: Vec<rb_types::DependencyEvent> = Vec::new();
        for row in rows {
            let (dependency, op, at, summary, seq) = row.map_err(storage_err)?;
            let event = dependency_event_kind(&op);
            let dependency = parse_id(&dependency)?;
            // One line per dependency and kind: a later event replaces an
            // earlier one of the same kind (repeated wrong feedback).
            // A purge has exactly one marker per source and no live link.
            if op != "purge" {
                out.retain(|seen| !(seen.id == dependency && seen.event == event));
            }
            out.push(rb_types::DependencyEvent {
                id: dependency,
                event,
                purged: op == "purge",
                at,
                summary: summary
                    .chars()
                    .take(rb_types::REVIEW_DEPENDENCY_SUMMARY_CHARS)
                    .collect(),
                seq: u64::try_from(seq).unwrap_or(0),
            });
        }
        // Oldest first, bounded: the rest are counted and come up once the
        // listed ones are resolved (a resolution acknowledges only what it
        // was shown).
        let more = out
            .len()
            .saturating_sub(rb_types::REVIEW_MAX_DEPENDENCY_EVENTS);
        out.truncate(rb_types::REVIEW_MAX_DEPENDENCY_EVENTS);
        Ok((out, u32::try_from(more).unwrap_or(u32::MAX)))
    }

    /// Which of `ids` in `ns` are live and have an unreviewed dependency
    /// event: the memories recall and context mark as resting on a retired
    /// or disputed memory. A snoozed review item is still unresolved, so its
    /// memory is still marked.
    pub fn pending_dependency_reviews(
        &self,
        ns: &Namespace,
        ids: &[MemoryId],
    ) -> Result<HashSet<MemoryId>> {
        let mut out = HashSet::new();
        for chunk in ids.chunks(500) {
            let marks: Vec<String> = (0..chunk.len()).map(|i| format!("?{}", i + 2)).collect();
            let sql = format!(
                "SELECT m.memory_id FROM memories m
                 WHERE m.namespace = ?1 AND m.archived_at IS NULL
                   AND m.superseded_by IS NULL
                   AND m.memory_id IN ({})
                   AND {}",
                marks.join(", "),
                dependency_event_exists_sql("m", 1, None)
            );
            let mut params: Vec<rusqlite::types::Value> = vec![ns.as_db_string().into()];
            params.extend(chunk.iter().map(|id| id.to_string().into()));
            let mut stmt = self.conn.prepare(&sql).map_err(storage_err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params), |r| {
                    r.get::<_, String>(0)
                })
                .map_err(storage_err)?;
            for row in rows {
                out.insert(parse_id(&row.map_err(storage_err)?)?);
            }
        }
        Ok(out)
    }

    /// The latest observations of `id`'s hashed anchors that are `changed`
    /// or `missing`, in anchor order.
    fn drifted_observations(
        &self,
        ns: &Namespace,
        id: &MemoryId,
    ) -> Result<Vec<rb_types::AnchorObservation>> {
        Ok(self
            .anchor_observations(ns, id)?
            .into_iter()
            .map(|stored| stored.observation)
            .filter(|observation| observation.status != rb_types::AnchorStatus::Unchanged)
            .collect())
    }

    /// Reaffirm a memory whose hashed anchors drifted (openspec
    /// `anchor-drift`: `keep` on an `anchor_changed` item). ONE writer
    /// transaction: every drifted anchor must have a fresh observation in
    /// `fresh`; a `changed` one re-stamps the stored hashes with the
    /// observed ones, an `unchanged` one (the file went back) leaves them,
    /// and either way the stored observation becomes `unchanged`. The
    /// `review_state` row and the `review_resolve` audit row (which carries
    /// `details`: who reaffirmed, and the hashes replaced) are written in
    /// the same transaction.
    ///
    /// Refused with [`Error::CannotReaffirm`] when a drifted anchor has no
    /// fresh observation, its file is missing, or an `unchanged` observation
    /// of a whole-file anchor does not match the stored hash; nothing is
    /// written. A
    /// memory that is no longer drifted is a stale plan.
    ///
    /// The stored observation takes the repository `state` the fresh ones
    /// were taken in, so recall staleness can trust it at that state at
    /// once. A default `state` (unknown) claims nothing, and the commit rule
    /// decides until the next verification pass.
    #[allow(clippy::too_many_arguments)]
    pub fn review_reaffirm(
        &self,
        ns: &Namespace,
        id: &MemoryId,
        fresh: &[rb_types::AnchorObservation],
        state: &rb_types::ObservedRepoState,
        details: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<u64> {
        for observation in fresh {
            observation.validate()?;
        }
        let key = review_item_key(ReviewReason::AnchorChanged, std::slice::from_ref(id));
        let ns_str = ns.as_db_string();
        let id_str = id.to_string();
        immediate_tx(&self.conn, || {
            let live: Option<bool> = match self.conn.query_row(
                "SELECT archived_at IS NULL AND superseded_by IS NULL
                 FROM memories WHERE memory_id = ?1 AND namespace = ?2",
                rusqlite::params![id_str, ns_str],
                |r| r.get(0),
            ) {
                Ok(live) => Some(live),
                Err(rusqlite::Error::QueryReturnedNoRows) => None,
                Err(e) => return Err(storage_err(e)),
            };
            match live {
                None => return Err(Error::NotFound(id.clone())),
                Some(false) => {
                    return Err(Error::StalePlan(format!(
                        "{id} was archived or superseded; re-run review for a fresh queue"
                    )))
                }
                Some(true) => {}
            }
            type Drifted = (i64, String, Option<i64>, Option<i64>, Option<String>);
            let drifted: Vec<Drifted> = {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT a.id, a.path, a.start_line, a.end_line, a.file_hash
                         FROM anchor_observations o
                         JOIN memory_anchors a ON a.id = o.anchor_id
                         WHERE o.namespace = ?1 AND o.memory_id = ?2
                           AND o.status IN ('changed', 'missing')
                         ORDER BY a.id",
                    )
                    .map_err(storage_err)?;
                let rows = stmt
                    .query_map(rusqlite::params![ns_str, id_str], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                    })
                    .map_err(storage_err)?;
                rows.collect::<std::result::Result<_, _>>()
                    .map_err(storage_err)?
            };
            if drifted.is_empty() {
                return Err(Error::StalePlan(format!(
                    "{id} has no changed or missing anchor any more; re-run review for a \
                     fresh queue"
                )));
            }
            let mut restamped = 0u64;
            for (anchor_id, path, start, end, stored_hash) in &drifted {
                let anchor_name = match (start, end) {
                    (Some(s), Some(e)) => format!("{path}:{s}-{e}"),
                    _ => path.clone(),
                };
                let observation = fresh.iter().find(|o| {
                    o.memory_id == *id
                        && rb_types::normalize_anchor_value(rb_types::AnchorKind::File, &o.path)
                            == *path
                        && o.start_line.map(i64::from) == *start
                        && o.end_line.map(i64::from) == *end
                });
                let Some(observation) = observation else {
                    return Err(Error::CannotReaffirm(format!(
                        "no fresh observation of {anchor_name}; verify the file and keep \
                         again, or archive, supersede or re-anchor the memory"
                    )));
                };
                let Some(current_hash) = observation.current_hash.as_deref() else {
                    return Err(Error::CannotReaffirm(format!(
                        "{anchor_name} is missing; archive, supersede or re-anchor the \
                         memory instead"
                    )));
                };
                // An `unchanged` claim must agree with the stored hash. For a
                // whole-file anchor that is checkable here: the file's hash
                // must BE the stored one. A mismatch means the observation
                // was taken against an older baseline (or is simply wrong),
                // and accepting it would clear drift nobody looked at. A
                // ranged anchor can be unchanged with a different file hash
                // (its text survived an edit elsewhere), which only the
                // client holding the file can tell, so it is accepted.
                if observation.status == rb_types::AnchorStatus::Unchanged
                    && start.is_none()
                    && stored_hash.as_deref() != Some(current_hash)
                {
                    return Err(Error::CannotReaffirm(format!(
                        "the observation of {anchor_name} is out of date: it reports the \
                         file unchanged, but its content does not match the stored hash; \
                         verify the file and keep again, or archive, supersede or \
                         re-anchor the memory"
                    )));
                }
                if observation.status == rb_types::AnchorStatus::Changed {
                    self.conn
                        .execute(
                            "UPDATE memory_anchors SET file_hash = ?1, range_hash = ?2
                             WHERE id = ?3",
                            rusqlite::params![
                                current_hash,
                                observation.current_range_hash.as_deref(),
                                anchor_id
                            ],
                        )
                        .map_err(storage_err)?;
                    restamped += 1;
                }
                self.conn
                    .execute(
                        "UPDATE anchor_observations
                         SET status = 'unchanged', current_hash = ?1, current_range_hash = ?2,
                             head_commit = ?3, worktree_clean = ?4, observed_at = ?5
                         WHERE anchor_id = ?6",
                        rusqlite::params![
                            current_hash,
                            observation.current_range_hash.as_deref(),
                            state.head_commit.as_deref(),
                            state.worktree_clean,
                            now.timestamp(),
                            anchor_id
                        ],
                    )
                    .map_err(storage_err)?;
            }
            self.upsert_review_state(ns, &key, now.timestamp(), None)?;
            self.append_review_oplog(ns, "review_resolve", details, now)?;
            Ok(restamped)
        })
    }

    /// Count + bounded fetch for one tier-3 predicate — count and rows share
    /// the WHERE so the gauge can never disagree with the listing.
    fn single_tier(
        &self,
        where_sql: &str,
        order_sql: &str,
        refs: &[&dyn rusqlite::ToSql],
        limit: usize,
    ) -> Result<(u64, Vec<MemoryId>)> {
        let count: i64 = self
            .conn
            .query_row(
                &format!("SELECT COUNT(*) FROM memories m WHERE {where_sql}"),
                refs,
                |r| r.get(0),
            )
            .map_err(storage_err)?;
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT m.memory_id FROM memories m WHERE {where_sql}
                 ORDER BY {order_sql} LIMIT {limit}"
            ))
            .map_err(storage_err)?;
        let rows = stmt
            .query_map(refs, |r| r.get::<_, String>(0))
            .map_err(storage_err)?;
        let mut ids = Vec::new();
        for r in rows {
            ids.push(parse_id(&r.map_err(storage_err)?)?);
        }
        Ok((u64::try_from(count).unwrap_or(0), ids))
    }

    /// Load the display fields one review member needs (REV-1: summary,
    /// importance, confidence, age, provenance). Counts, ids and the STORED
    /// summary only — renderers redact before display.
    fn review_member(&self, id: &MemoryId, now_ts: i64) -> Result<ReviewMember> {
        self.conn
            .query_row(
                "SELECT summary, importance, confidence, created_at, last_accessed_at,
                        origin_source, origin_user, human_curated
                 FROM memories WHERE memory_id = ?1",
                rusqlite::params![id.to_string()],
                |r| {
                    Ok(ReviewMember {
                        id: id.clone(),
                        summary: r
                            .get::<_, String>(0)?
                            .chars()
                            .take(rb_types::REVIEW_MEMBER_SUMMARY_CHARS)
                            .collect(),
                        importance: u8::try_from(r.get::<_, i64>(1)?).unwrap_or(u8::MAX),
                        confidence: r.get::<_, f64>(2)? as f32,
                        created_at: r.get(3)?,
                        age_days: u32::try_from((now_ts - r.get::<_, i64>(3)?) / 86_400)
                            .unwrap_or(0),
                        last_accessed_at: r.get(4)?,
                        origin_source: r.get(5)?,
                        origin_user: r.get(6)?,
                        human_curated: r.get(7)?,
                    })
                },
            )
            .map_err(storage_err)
    }

    /// Persist a snooze (REV-2): upsert the item's `review_state` row with
    /// `reviewed_at = now` and `snooze_until = now + days`, and append one
    /// `review_resolve` oplog row (REV-4) — one transaction. Returns the
    /// snooze expiry (unix seconds).
    pub fn snooze_review_item(
        &self,
        ns: &Namespace,
        key: &str,
        days: u32,
        details: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<i64> {
        if key.trim().is_empty() {
            return Err(Error::InvalidArgument(
                "review item key must not be empty".to_string(),
            ));
        }
        if days == 0 || days > REVIEW_MAX_SNOOZE_DAYS {
            return Err(Error::InvalidArgument(format!(
                "snooze days {days} is out of range 1..={REVIEW_MAX_SNOOZE_DAYS}"
            )));
        }
        let until = now.timestamp() + i64::from(days) * 86_400;
        immediate_tx(&self.conn, || {
            self.upsert_review_state(ns, key, now.timestamp(), Some(until))?;
            self.append_review_oplog(ns, "review_resolve", details, now)
        })?;
        Ok(until)
    }

    /// Record a non-snooze resolution (REV-4): stamp `reviewed_at` (clearing
    /// any snooze — the user acted on the item) and append one
    /// `review_resolve` oplog row — one transaction. The mutation itself
    /// (supersede/archive/update) runs through the existing primitives, each
    /// with its own oplog row.
    pub fn record_review_resolution(
        &self,
        ns: &Namespace,
        key: &str,
        details: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<()> {
        self.record_review_resolution_up_to(ns, key, details, now, None)
    }

    /// [`Self::record_review_resolution`] for a reviewer who saw the item's
    /// evidence only up to oplog position `reviewed_seq`
    /// (`ReviewItem::reviewed_seq`). The resolution acknowledges events up
    /// to that position and no later one, so an event that arrived while the
    /// reviewer was deciding is not cleared unseen: the item is listed again
    /// with it. `None` acknowledges everything recorded so far.
    pub fn record_review_resolution_up_to(
        &self,
        ns: &Namespace,
        key: &str,
        details: &str,
        now: chrono::DateTime<chrono::Utc>,
        reviewed_seq: Option<u64>,
    ) -> Result<()> {
        if key.trim().is_empty() {
            return Err(Error::InvalidArgument(
                "review item key must not be empty".to_string(),
            ));
        }
        immediate_tx(&self.conn, || {
            self.upsert_review_state_up_to(ns, key, now.timestamp(), None, reviewed_seq)?;
            self.append_review_oplog(ns, "review_resolve", details, now)
        })
    }

    /// Append the bulk `review_sweep` oplog row (namespace-stamped, empty
    /// memory-id sentinel so replay skips it — the `retention_sweep`
    /// precedent). Written unconditionally after a policy apply pass, so a
    /// zero-change or partial pass is still a durable, auditable run.
    pub fn record_review_sweep(
        &self,
        ns: &Namespace,
        details: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<()> {
        self.append_review_oplog(ns, "review_sweep", details, now)
    }

    /// Atomically merge a near-duplicate pair (PRD 2026-07-02 review;
    /// CRITICAL fix from the PR #63 review): ONE writer transaction that
    /// re-validates, inserts the combined memory, copies the originals'
    /// external graph edges, supersedes both originals with a GUARDED
    /// pointer update, and writes the `review_resolve` audit row —
    /// all-or-nothing. Combined with single-writer serialization, two
    /// concurrent resolutions of the same pair cannot interleave: the loser
    /// re-validates inside its own transaction, finds the members already
    /// resolved, and fails with the distinct [`Error::StalePlan`] while the
    /// winner's chain stays single and consistent.
    ///
    /// Re-validation (TOCTOU fix): both members must be live (active, not
    /// superseded, in `ns`) AND still qualify as near-duplicates — their
    /// stored vectors' cosine similarity must be `>= min_similarity`, the
    /// same unit `near_duplicates()` reports (pinned by the
    /// `review_merge_similarity_agrees_with_near_duplicates` drift test). A
    /// missing vector cannot be re-validated and is a stale plan.
    ///
    /// Link union (HIGH fix): every external edge of either original (both
    /// directions) is COPIED onto the combined memory — copies, not moves,
    /// so the archived originals keep their history; duplicates collapse via
    /// the `(source, target, type)` primary key; the intra-pair edge is
    /// dropped (it would become a self-link) and `supersedes`-type rows are
    /// never copied (that edge type belongs to the supersede machinery).
    ///
    /// Failure semantics: any error rolls back the WHOLE transaction — no
    /// orphaned combined memory, no half-superseded pair, no audit row for
    /// work that did not happen (the item-6 rollback contract).
    /// Returns the insert position followed by both supersede positions in input order.
    #[allow(clippy::too_many_arguments)]
    pub fn review_merge(
        &self,
        ns: &Namespace,
        prepared_a: &MemoryNote,
        prepared_b: &MemoryNote,
        min_similarity: f32,
        note: &MemoryNote,
        embedding: Option<&[f32]>,
        details: &str,
        explicit: bool,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<[u64; 3]> {
        let (a, b) = (&prepared_a.id, &prepared_b.id);
        if a == b || note.id == *a || note.id == *b {
            return Err(Error::InvalidArgument(
                "merge needs two distinct originals and a fresh combined id".to_string(),
            ));
        }
        if note.namespace != *ns {
            return Err(Error::InvalidArgument(format!(
                "combined memory namespace {} does not match the merge namespace {}",
                note.namespace.as_db_string(),
                ns.as_db_string()
            )));
        }
        let key = review_item_key(ReviewReason::NearDuplicate, &[a.clone(), b.clone()]);
        immediate_tx(&self.conn, || {
            let reload = |prepared: &MemoryNote| -> Result<MemoryNote> {
                let id = &prepared.id;
                let Some(current) = self.get_memory(id)?.filter(|n| n.namespace == *ns) else {
                    return Err(if explicit {
                        Error::NotFound(id.clone())
                    } else {
                        Error::StalePlan(format!("{id} is no longer available"))
                    });
                };
                if !super::core::is_current(&current)
                    || !super::core::same_authored_fields(&current, prepared)
                    || current.importance != prepared.importance
                    || current.choice_key != prepared.choice_key
                    || current.human_curated != prepared.human_curated
                {
                    return Err(Error::StalePlan(format!(
                        "{id} changed during merge preparation"
                    )));
                }
                Ok(current)
            };
            let left = reload(prepared_a)?;
            let right = reload(prepared_b)?;
            if explicit {
                if left.choice_key.is_some()
                    || right.choice_key.is_some()
                    || left.is_quarantined()
                    || right.is_quarantined()
                    || self.contradiction_pair_active(ns, a, b)?
                {
                    return Err(Error::InvalidArgument(
                        "cannot merge a choice holder, quarantined member or contradictory pair"
                            .into(),
                    ));
                }
            } else if !self.automatically_equivalent(&left, &right, DuplicateIntent::PolicyMerge)?
                || !super::core::same_authored_fields(&left, note)
                || note.importance != left.importance.max(right.importance)
                || note.human_curated
                || note.choice_key.is_some()
                || !note.links.is_empty()
                || !super::core::is_current(note)
                || note.access_count != 0
                || note.last_accessed_at.is_some()
                || note.contested
                || note.created_at != note.updated_at
            {
                return Err(Error::StalePlan(
                    "automatic merge no longer preserves the original evidence".into(),
                ));
            }

            // No surviving edge can carry a purge warning into a merged row.
            if explicit && self.conn.query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM memories m WHERE m.memory_id IN (?1, ?2) AND {})", pending_purge_sql("m", None)),
                [a.to_string(), b.to_string()], |r| r.get::<_, bool>(0),
            ).map_err(storage_err)? {
                return Err(Error::StalePlan(
                    "resolve the purged dependency warning before merging".into(),
                ));
            }

            // 2. The pair still qualifies as near-duplicates AT RESOLVE TIME.
            let similarity = self.stored_pair_similarity(a, b)?.ok_or_else(|| {
                Error::StalePlan(format!(
                    "the pair {a} / {b} can no longer be compared (a stored vector is \
                     missing); re-run review for a fresh queue"
                ))
            })?;
            if !min_similarity.is_finite() || similarity < min_similarity {
                return Err(Error::StalePlan(format!(
                    "similarity {similarity:.3} of {a} / {b} is below the {min_similarity} \
                     threshold; the pair no longer qualifies as near-duplicates"
                )));
            }

            // 3. The combined memory (row + oplog + anchors + vector + links),
            //    via the SAME body `insert_memory` commits.
            rb_types::validate_importance(note.importance)?;
            rb_types::validate_confidence(note.confidence)?;
            for anchor in &note.anchors {
                anchor.validate()?;
            }
            // Recording time (Vikunja #102): the combined memory is recorded
            // at the same instant the originals are archived below, not at
            // its earlier compose time, so `as_of` never shows both.
            let note = &super::core::recorded_at(note, now);
            self.insert_memory_tx_body(note, embedding)?;

            // 4. Copy the originals' external edges onto the combined memory
            //    (both directions; OR IGNORE dedupes on the (source, target,
            //    type) primary key).
            let new_str = note.id.to_string();
            let a_str = a.to_string();
            let b_str = b.to_string();
            self.conn
                .execute(
                    "INSERT OR IGNORE INTO memory_links
                        (source_id, target_id, link_type, strength, base_strength, reason, created_at, is_similarity_hint)
                     SELECT ?1, l.target_id, l.link_type, l.strength, l.base_strength, l.reason, l.created_at, l.is_similarity_hint
                     FROM memory_links l
                     WHERE l.source_id IN (?2, ?3)
                       AND l.target_id NOT IN (?1, ?2, ?3)
                       AND l.link_type != 'supersedes'
                     ORDER BY l.is_similarity_hint ASC",
                    rusqlite::params![new_str, a_str, b_str],
                )
                .map_err(storage_err)?;
            self.conn
                .execute(
                    "INSERT OR IGNORE INTO memory_links
                        (source_id, target_id, link_type, strength, base_strength, reason, created_at, is_similarity_hint)
                     SELECT l.source_id, ?1, l.link_type, l.strength, l.base_strength, l.reason, l.created_at, l.is_similarity_hint
                     FROM memory_links l
                     WHERE l.target_id IN (?2, ?3)
                       AND l.source_id NOT IN (?1, ?2, ?3)
                       AND l.link_type != 'supersedes'
                     ORDER BY l.is_similarity_hint ASC",
                    rusqlite::params![new_str, a_str, b_str],
                )
                .map_err(storage_err)?;

            // 5. Guarded supersede of each original (the minimal pointer
            //    guard from the review; full source hardening is #501): the
            //    pointer is taken only if still unset on an active row, so a
            //    raced resolution fails HERE and rolls everything back.
            for old in [a, b] {
                self.supersede_unclaimed_in_tx(old, &note.id, now, &key, explicit)?;
            }

            // 6. The audit trail (REV-4), inside the same transaction.
            self.upsert_review_state(ns, &key, now.timestamp(), None)?;
            self.append_review_oplog(ns, "review_resolve", details, now)?;
            // An explicit note can append link rows after its insert, before the audit.
            let position = |id: &str, op: &str| {
                self.conn
                    .query_row(
                        "SELECT seq FROM memory_oplog WHERE memory_id = ?1 AND op = ?2
                     ORDER BY seq DESC LIMIT 1",
                        rusqlite::params![id, op],
                        |row| row.get::<_, u64>(0),
                    )
                    .map_err(storage_err)
            };
            Ok([
                position(&new_str, "insert")?,
                position(&a_str, "supersede")?,
                position(&b_str, "supersede")?,
            ])
        })
    }

    /// Is there STILL an active contradiction between exactly `a` and `b` in
    /// `ns`? The pair-scoped expression of the queue's contradiction listing
    /// (both endpoints active AND in `ns`, either edge direction) — the
    /// resolve-time revalidation for contradiction items (PR #63 TOCTOU fix),
    /// pinned by `contradiction_pair_active_matches_the_queue_semantics`.
    pub fn contradiction_pair_active(
        &self,
        ns: &Namespace,
        a: &MemoryId,
        b: &MemoryId,
    ) -> Result<bool> {
        let found: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM memory_links l
                   JOIN memories x ON x.memory_id = l.source_id
                   JOIN memories y ON y.memory_id = l.target_id
                 WHERE l.link_type = 'contradicts'
                   AND x.archived_at IS NULL AND y.archived_at IS NULL
                   AND x.namespace = ?1 AND y.namespace = ?1
                   AND ((l.source_id = ?2 AND l.target_id = ?3)
                     OR (l.source_id = ?3 AND l.target_id = ?2))",
                rusqlite::params![ns.as_db_string(), a.to_string(), b.to_string()],
                |r| r.get(0),
            )
            .map_err(storage_err)?;
        Ok(found > 0)
    }

    /// Cosine similarity of two STORED vectors, in the exact unit
    /// [`SqliteStore::near_duplicates`] reports (`1 - cosine_distance`,
    /// clamped to `[0, 1]`). `None` when either vector is missing or
    /// degenerate (zero norm) — the caller treats that as un-comparable.
    pub(super) fn stored_pair_similarity(&self, a: &MemoryId, b: &MemoryId) -> Result<Option<f32>> {
        let load = |id: &MemoryId| -> Result<Option<Vec<f32>>> {
            match self.conn.query_row(
                "SELECT embedding FROM memory_vectors WHERE memory_id = ?1",
                rusqlite::params![id.to_string()],
                |r| r.get::<_, Vec<u8>>(0),
            ) {
                Ok(blob) => Ok(Some(super::internal::decode_embedding_bytes(&blob)?)),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(e) => Err(storage_err(e)),
            }
        };
        let (Some(va), Some(vb)) = (load(a)?, load(b)?) else {
            return Ok(None);
        };
        if va.len() != vb.len() {
            return Ok(None);
        }
        let dot: f32 = va.iter().zip(&vb).map(|(x, y)| x * y).sum();
        let na: f32 = va.iter().map(|x| x * x).sum::<f32>().sqrt();
        let nb: f32 = vb.iter().map(|x| x * x).sum::<f32>().sqrt();
        if na == 0.0 || nb == 0.0 {
            return Ok(None);
        }
        // vec0's cosine DISTANCE is 1 - cos; near_duplicates converts back
        // with distance_to_similarity (clamp to [0, 1]) — mirror that clamp.
        let cosine = dot / (na * nb);
        Ok(cosine.is_finite().then(|| cosine.clamp(0.0, 1.0)))
    }

    /// The supersede transaction body with the pointer GUARD: pointer,
    /// archive, vector prune, and one `supersede` oplog row — but only when
    /// the pointer is still unclaimed on an active row. Delegates to the
    /// shared guarded primitive (`SqliteStore::supersede_guarded_in_tx`,
    /// #501) so there is exactly ONE supersede guard in the store; only the
    /// error mapping is review-specific. MUST run inside an open transaction;
    /// a guard miss rolls the whole merge back (never a split chain).
    ///
    /// Defense-in-depth note: under the current usage every non-`Applied`
    /// arm is unreachable — the entire merge runs inside ONE single-writer
    /// transaction whose step 1 verified both members present, active, and
    /// unresolved, and whose `new` is inserted fresh in the same transaction
    /// (so the primitive's `new`-side currency check passes by construction).
    /// The mapping still exists so the merge's all-or-nothing contract holds
    /// on its own, without depending on caller discipline or the single-tx
    /// shape staying true forever.
    fn supersede_unclaimed_in_tx(
        &self,
        old: &MemoryId,
        new: &MemoryId,
        now: chrono::DateTime<chrono::Utc>,
        key: &str,
        explicit: bool,
    ) -> Result<()> {
        use super::core::SupersedeGuard;
        match self.supersede_guarded_in_tx(old, new, now.timestamp(), None)? {
            SupersedeGuard::ChoiceHolder if explicit => Err(Error::InvalidArgument(format!(
                "{old} holds a choice key; use an explicit superseding write instead of merging"
            ))),
            SupersedeGuard::ChoiceHolder => Err(Error::StalePlan(format!(
                "{old} acquired a choice key after planning; re-run review"
            ))),
            SupersedeGuard::Applied => Ok(()),
            // A static caller bug, not a raced plan: review_merge rejects
            // `a == b` and `note.id == a/b` before the transaction opens.
            SupersedeGuard::SelfSupersede => Err(Error::InvalidArgument(format!(
                "a memory cannot supersede itself: {old}"
            ))),
            // Exhaustive on purpose (no `_`): a future guard variant must
            // force this mapping to be reconsidered.
            SupersedeGuard::MissingOld
            | SupersedeGuard::OldResolved { .. }
            | SupersedeGuard::MissingNew
            | SupersedeGuard::NewNotCurrent { .. } => Err(Error::StalePlan(format!(
                "{old} was claimed by a concurrent resolution of {key}; re-run review \
                 for a fresh queue"
            ))),
        }
    }

    fn upsert_review_state(
        &self,
        ns: &Namespace,
        key: &str,
        reviewed_at: i64,
        snooze_until: Option<i64>,
    ) -> Result<()> {
        self.upsert_review_state_up_to(ns, key, reviewed_at, snooze_until, None)
    }

    /// `reviewed_up_to` caps the recorded position (see
    /// [`Self::record_review_resolution_up_to`]); it can never raise it past
    /// the log's end or lower it below a position already recorded.
    fn upsert_review_state_up_to(
        &self,
        ns: &Namespace,
        key: &str,
        reviewed_at: i64,
        snooze_until: Option<i64>,
        reviewed_up_to: Option<u64>,
    ) -> Result<()> {
        let namespace = ns.as_db_string();
        // A rename or purge can commit between listing the item and this
        // immediate transaction. Never move a dependent's watermark back.
        if let Some(id) = key.strip_prefix("dependency_changed:") {
            let present: bool = self
                .conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM memories WHERE memory_id=?1 AND namespace=?2)",
                    [id, namespace.as_str()],
                    |row| row.get(0),
                )
                .map_err(storage_err)?;
            if !present {
                return Err(Error::StalePlan(
                    "dependent no longer in this namespace; refresh review".into(),
                ));
            }
        }
        self.conn
            .execute(
                // `reviewed_seq` is the oplog position of a real resolution:
                // dependency review lists only events after it. A snooze is
                // not a review, so it leaves the position where it was and
                // the item comes back when the snooze ends.
                "INSERT INTO review_state
                   (item_key, namespace, reviewed_at, snooze_until, reviewed_seq)
                 VALUES (?1, ?2, ?3, ?4,
                         CASE WHEN ?4 IS NULL
                              THEN MIN((SELECT COALESCE(MAX(seq), 0) FROM memory_oplog),
                                       COALESCE(?5, 9223372036854775807)) END)
                 ON CONFLICT(item_key) DO UPDATE SET
                   namespace = excluded.namespace,
                   reviewed_at = excluded.reviewed_at,
                   snooze_until = excluded.snooze_until,
                   reviewed_seq = CASE WHEN review_state.namespace <> excluded.namespace
                                       THEN excluded.reviewed_seq
                                       WHEN excluded.snooze_until IS NULL
                                       THEN MAX(excluded.reviewed_seq,
                                                COALESCE(review_state.reviewed_seq, 0))
                                       ELSE review_state.reviewed_seq END",
                rusqlite::params![
                    key,
                    namespace,
                    reviewed_at,
                    snooze_until,
                    reviewed_up_to.map(|seq| i64::try_from(seq).unwrap_or(i64::MAX)),
                ],
            )
            .map_err(storage_err)?;
        Ok(())
    }

    fn append_review_oplog(
        &self,
        ns: &Namespace,
        op: &str,
        details: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO memory_oplog (site_id, op, memory_id, namespace, at, details)
                 VALUES (?1, ?2, '', ?3, ?4, ?5)",
                rusqlite::params![
                    self.site_id,
                    op,
                    ns.as_db_string(),
                    now.timestamp(),
                    details
                ],
            )
            .map_err(storage_err)?;
        Ok(())
    }
}

#[cfg(test)]
mod review_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::super::*;
    use rb_types::{
        review_item_key, MemoryId, MemoryNote, MemoryType, Namespace, ReviewReason,
        REVIEW_DEFAULT_SNOOZE_DAYS,
    };

    fn ns() -> Namespace {
        Namespace::Project("review".into())
    }

    fn params() -> ReviewQueueParams {
        ReviewQueueParams {
            threshold: 0.95,
            limit: 50,
            since: None,
            evidence_items: false,
        }
    }

    fn insert(
        store: &SqliteStore,
        namespace: &Namespace,
        content: &str,
        f: impl FnOnce(&mut MemoryNote),
    ) -> MemoryId {
        let mut m = MemoryNote::new(namespace.clone(), content.into(), MemoryType::Insight, 5);
        m.summary = content.to_string();
        f(&mut m);
        let id = m.id.clone();
        store.insert_memory(&m, None).unwrap();
        id
    }

    fn insert_vec(
        store: &SqliteStore,
        namespace: &Namespace,
        content: &str,
        v: [f32; 8],
    ) -> MemoryId {
        let mut m = MemoryNote::new(namespace.clone(), content.into(), MemoryType::Insight, 5);
        m.summary = content.to_string();
        let id = m.id.clone();
        store.insert_memory(&m, Some(&v)).unwrap();
        id
    }

    fn contradict(store: &SqliteStore, a: &MemoryId, b: &MemoryId) {
        store
            .add_link(&rb_types::MemoryLink {
                source_id: a.clone(),
                target_id: b.clone(),
                link_type: rb_types::LinkType::Contradicts,
                strength: 1.0,
                reason: "test contradiction".to_string(),
                created_at: chrono::Utc::now(),
            })
            .unwrap();
    }

    fn queue(store: &SqliteStore, p: &ReviewQueueParams) -> rb_types::ReviewPlan {
        store.review_queue(&ns(), p, chrono::Utc::now()).unwrap()
    }

    // --- contradictions (priority 1) -----------------------------------------

    /// DRIFT TEST: the queue's contradiction items must resolve contested
    /// state through the same semantics as `active_contradicts` (the source
    /// of truth `contested` filtering also agrees with). Change the pair SQL
    /// without this invariant and this test fails.
    #[test]
    fn contradiction_items_agree_with_active_contradicts() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let other = Namespace::Project("elsewhere".into());

        // An active in-namespace pair: BOTH endpoints contested.
        let a = insert(&store, &ns(), "a", |_| {});
        let b = insert(&store, &ns(), "b", |_| {});
        contradict(&store, &a, &b);

        // A pair whose far endpoint is archived: NOT contested.
        let c = insert(&store, &ns(), "c", |_| {});
        let dead = insert(&store, &ns(), "dead", |_| {});
        contradict(&store, &c, &dead);
        store.archive_memory(&dead).unwrap();

        // A cross-namespace edge: NEVER contested in `ns`.
        let d = insert(&store, &ns(), "d", |_| {});
        let foreign = insert(&store, &other, "foreign", |_| {});
        contradict(&store, &d, &foreign);

        let all = vec![a.clone(), b.clone(), c.clone(), dead.clone(), d.clone()];
        let truth = store.active_contradicts(&ns(), &all).unwrap();

        let plan = queue(&store, &params());
        let mut member_ids: Vec<MemoryId> = plan
            .items
            .iter()
            .filter(|i| i.reason == ReviewReason::Contradiction)
            .flat_map(|i| i.members.iter().map(|m| m.id.clone()))
            .collect();
        member_ids.sort_by_key(std::string::ToString::to_string);
        let mut expected: Vec<MemoryId> = truth.into_iter().collect();
        expected.sort_by_key(std::string::ToString::to_string);
        assert_eq!(
            member_ids, expected,
            "contradiction items must contain exactly the active_contradicts set"
        );
        assert_eq!(plan.totals.contradictions, 1, "one actionable pair");
    }

    #[test]
    fn a_contradiction_pair_is_one_item_with_a_canonical_key() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert(&store, &ns(), "a", |_| {});
        let b = insert(&store, &ns(), "b", |_| {});
        // Both directions on the same pair must still yield ONE item.
        contradict(&store, &a, &b);
        contradict(&store, &b, &a);

        let plan = queue(&store, &params());
        let items: Vec<_> = plan
            .items
            .iter()
            .filter(|i| i.reason == ReviewReason::Contradiction)
            .collect();
        assert_eq!(items.len(), 1, "one pair, one item: {items:?}");
        assert_eq!(
            items[0].key,
            review_item_key(ReviewReason::Contradiction, &[a.clone(), b.clone()])
        );
        assert_eq!(items[0].members.len(), 2);
        // Members carry what the human decision needs.
        assert!(!items[0].members[0].summary.is_empty());
    }

    // --- near-duplicates (priority 2) -----------------------------------------

    #[test]
    fn near_dup_items_come_from_near_duplicates_with_similarity() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let v = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let a = insert_vec(&store, &ns(), "twin one", v);
        let b = insert_vec(&store, &ns(), "twin two", v);
        // Orthogonal: similarity ~0, never a dup at any sane threshold.
        let c = insert_vec(
            &store,
            &ns(),
            "different",
            [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        );

        let plan = queue(&store, &with_evidence());
        let dups: Vec<_> = plan
            .items
            .iter()
            .filter(|i| i.reason == ReviewReason::NearDuplicate)
            .collect();
        assert_eq!(dups.len(), 1, "exactly the twin pair: {dups:?}");
        let item = dups[0];
        assert_eq!(
            item.key,
            review_item_key(ReviewReason::NearDuplicate, &[a.clone(), b.clone()])
        );
        assert!(
            item.similarity.unwrap() >= 0.95,
            "similarity is the raw near_duplicates() unit: {:?}",
            item.similarity
        );
        let ids: Vec<&MemoryId> = item.members.iter().map(|m| &m.id).collect();
        assert!(!ids.contains(&&c), "the orthogonal memory is not a dup");
    }

    #[test]
    fn near_dup_members_join_at_most_one_pair_per_sweep() {
        // Three near-identical memories: ONE pair this sweep (the remaining
        // member re-pairs on a later sweep once the pair is resolved) — a
        // member appearing in two merge plans could double-supersede.
        let store = SqliteStore::open_in_memory(8).unwrap();
        let v = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        insert_vec(&store, &ns(), "one", v);
        insert_vec(&store, &ns(), "two", v);
        insert_vec(&store, &ns(), "three", v);

        let plan = queue(&store, &with_evidence());
        let dups: Vec<_> = plan
            .items
            .iter()
            .filter(|i| i.reason == ReviewReason::NearDuplicate)
            .collect();
        assert_eq!(dups.len(), 1, "one pair per member per sweep: {dups:?}");
        let mut seen = std::collections::HashSet::new();
        for m in dups.iter().flat_map(|i| i.members.iter()) {
            assert!(
                seen.insert(m.id.to_string()),
                "member repeated across items"
            );
        }
    }

    #[test]
    fn near_dup_threshold_is_honored() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        // Two similar-but-not-identical vectors: cosine similarity ~0.894.
        insert_vec(
            &store,
            &ns(),
            "close one",
            [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        );
        insert_vec(
            &store,
            &ns(),
            "close two",
            [1.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        );
        let strict = queue(&store, &with_evidence());
        assert!(
            !strict
                .items
                .iter()
                .any(|i| i.reason == ReviewReason::NearDuplicate),
            "0.894 similarity is below the 0.95 threshold"
        );
        let loose = store
            .review_queue(
                &ns(),
                &ReviewQueueParams {
                    threshold: 0.85,
                    ..with_evidence()
                },
                chrono::Utc::now(),
            )
            .unwrap();
        assert!(
            loose
                .items
                .iter()
                .any(|i| i.reason == ReviewReason::NearDuplicate),
            "a looser threshold admits the pair"
        );
    }

    // --- tier 3: low confidence + stale never-recalled -------------------------

    #[test]
    fn low_confidence_and_stale_items_fill_tier_three() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let low = insert(&store, &ns(), "low confidence", |m| m.confidence = 0.2);
        let _confident = insert(&store, &ns(), "confident", |m| m.confidence = 0.9);
        let stale = insert(&store, &ns(), "stale never recalled", |m| {
            m.confidence = 0.9;
            m.created_at = chrono::Utc::now() - chrono::Duration::days(90);
        });
        // Old but recalled: not stale.
        let recalled = insert(&store, &ns(), "old but recalled", |m| {
            m.confidence = 0.9;
            m.created_at = chrono::Utc::now() - chrono::Duration::days(90);
        });
        store.record_access(&recalled).unwrap();
        // Low confidence AND stale: listed once, as low-confidence (the
        // higher tier), never twice.
        let both = insert(&store, &ns(), "low and stale", |m| {
            m.confidence = 0.1;
            m.created_at = chrono::Utc::now() - chrono::Duration::days(90);
        });
        // Archived low-confidence: never listed.
        let dead = insert(&store, &ns(), "archived low", |m| m.confidence = 0.1);
        store.archive_memory(&dead).unwrap();

        let plan = queue(&store, &params());
        let low_items: Vec<&MemoryId> = plan
            .items
            .iter()
            .filter(|i| i.reason == ReviewReason::LowConfidence)
            .map(|i| &i.members[0].id)
            .collect();
        let stale_items: Vec<&MemoryId> = plan
            .items
            .iter()
            .filter(|i| i.reason == ReviewReason::StaleNeverRecalled)
            .map(|i| &i.members[0].id)
            .collect();
        assert!(low_items.contains(&&low));
        assert!(low_items.contains(&&both));
        assert!(!low_items.contains(&&dead), "archived rows never enter");
        assert_eq!(
            stale_items,
            vec![&stale],
            "never-recalled + old, not {stale_items:?}"
        );
        assert_eq!(plan.totals.low_confidence, 2);
        assert_eq!(plan.totals.stale_never_recalled, 1);
        // Priority order within tier 3: low-confidence before stale.
        let reasons: Vec<ReviewReason> = plan.items.iter().map(|i| i.reason).collect();
        let low_pos = reasons
            .iter()
            .position(|r| *r == ReviewReason::LowConfidence)
            .unwrap();
        let stale_pos = reasons
            .iter()
            .position(|r| *r == ReviewReason::StaleNeverRecalled)
            .unwrap();
        assert!(low_pos < stale_pos);
    }

    /// DRIFT TEST: the stale tier's "never recalled" predicate must agree
    /// with the stats surface (`never_recalled_live`: active rows with
    /// `access_count = 0`) — REV-1 sources tier 3 "from the stats surface".
    #[test]
    fn stale_never_recalled_agrees_with_the_stats_predicate() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        for i in 0..3 {
            insert(&store, &ns(), &format!("old {i}"), |m| {
                m.created_at = chrono::Utc::now() - chrono::Duration::days(90);
            });
        }
        let recalled = insert(&store, &ns(), "old recalled", |m| {
            m.created_at = chrono::Utc::now() - chrono::Duration::days(90);
        });
        store.record_access(&recalled).unwrap();

        let stats = store.namespace_stats(&ns(), 30, "", "", 5, None).unwrap();
        let plan = queue(&store, &params());
        let stale_count = plan
            .items
            .iter()
            .filter(|i| i.reason == ReviewReason::StaleNeverRecalled)
            .count() as u64;
        // Every memory here is older than the stale horizon, so the stale
        // tier must equal the stats gauge exactly.
        assert_eq!(stale_count, stats.never_recalled_live);
        assert_eq!(plan.totals.stale_never_recalled, stats.never_recalled_live);
    }

    // --- ordering, bounds, isolation -------------------------------------------

    #[test]
    fn queue_is_priority_ordered_and_bounded_with_truncation_flag() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        // Tier 3 first so insertion order cannot fake priority order.
        insert(&store, &ns(), "low", |m| m.confidence = 0.2);
        let v = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        insert_vec(&store, &ns(), "twin one", v);
        insert_vec(&store, &ns(), "twin one", v);
        let a = insert(&store, &ns(), "contra a", |_| {});
        let b = insert(&store, &ns(), "contra b", |_| {});
        contradict(&store, &a, &b);

        let plan = queue(&store, &params());
        let reasons: Vec<ReviewReason> = plan.items.iter().map(|i| i.reason).collect();
        assert_eq!(
            reasons,
            vec![
                ReviewReason::Contradiction,
                ReviewReason::NearDuplicate,
                ReviewReason::LowConfidence,
            ]
        );
        assert!(!plan.truncated);

        // A limit of 1 keeps only the highest-priority item and flags the cut.
        let bounded = store
            .review_queue(
                &ns(),
                &ReviewQueueParams {
                    limit: 1,
                    ..params()
                },
                chrono::Utc::now(),
            )
            .unwrap();
        assert_eq!(bounded.items.len(), 1);
        assert_eq!(bounded.items[0].reason, ReviewReason::Contradiction);
        assert!(bounded.truncated);
        // Totals still report the full picture.
        assert_eq!(bounded.totals.contradictions, 1);
        assert_eq!(bounded.totals.low_confidence, 1);
    }

    #[test]
    fn queue_is_namespace_isolated() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let other = Namespace::Project("elsewhere".into());
        let a = insert(&store, &other, "foreign a", |m| m.confidence = 0.1);
        let b = insert(&store, &other, "foreign b", |_| {});
        contradict(&store, &a, &b);
        let v = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        insert_vec(&store, &other, "foreign twin 1", v);
        insert_vec(&store, &other, "foreign twin 2", v);

        let plan = queue(&store, &params());
        assert!(
            plan.items.is_empty(),
            "foreign items leaked: {:?}",
            plan.items
        );
        assert_eq!(plan.totals, rb_types::ReviewTotals::default());
    }

    #[test]
    fn queue_rejects_out_of_range_params_fail_closed() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        for bad in [
            ReviewQueueParams {
                threshold: 0.5,
                ..params()
            },
            ReviewQueueParams {
                threshold: 1.5,
                ..params()
            },
            ReviewQueueParams {
                threshold: f32::NAN,
                ..params()
            },
            ReviewQueueParams {
                limit: 0,
                ..params()
            },
            ReviewQueueParams {
                limit: (rb_types::REVIEW_MAX_LIMIT + 1) as usize,
                ..params()
            },
        ] {
            let err = store
                .review_queue(&ns(), &bad, chrono::Utc::now())
                .unwrap_err();
            assert!(matches!(err, Error::InvalidArgument(_)), "{bad:?}: {err:?}");
        }
    }

    // --- snooze -----------------------------------------------------------------

    #[test]
    fn snoozed_item_stays_hidden_until_the_window_elapses() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert(&store, &ns(), "a", |_| {});
        let b = insert(&store, &ns(), "b", |_| {});
        contradict(&store, &a, &b);
        let key = review_item_key(ReviewReason::Contradiction, &[a, b]);

        let now = chrono::Utc::now();
        let until = store
            .snooze_review_item(&ns(), &key, REVIEW_DEFAULT_SNOOZE_DAYS, "{}", now)
            .unwrap();
        assert_eq!(
            until,
            now.timestamp() + i64::from(REVIEW_DEFAULT_SNOOZE_DAYS) * 86_400
        );

        let hidden = store.review_queue(&ns(), &params(), now).unwrap();
        assert!(
            hidden.items.is_empty(),
            "snoozed item resurfaced early: {:?}",
            hidden.items
        );
        assert_eq!(hidden.totals.snoozed, 1);
        assert_eq!(hidden.totals.contradictions, 0, "snoozed = not actionable");

        // One second past the window it reappears (REV acceptance).
        let later = now
            + chrono::Duration::days(i64::from(REVIEW_DEFAULT_SNOOZE_DAYS))
            + chrono::Duration::seconds(1);
        let back = store.review_queue(&ns(), &params(), later).unwrap();
        assert_eq!(back.items.len(), 1, "expired snooze must resurface");
        assert_eq!(back.totals.snoozed, 0, "expired snoozes don't count");
    }

    #[test]
    fn snooze_exclusion_fills_the_limit_beyond_snoozed_rows() {
        // The PR #58 lesson: exclusion must be resolved INSIDE the bounded
        // query — a snoozed row must not consume the limit budget.
        let store = SqliteStore::open_in_memory(8).unwrap();
        let first = insert(&store, &ns(), "low one", |m| {
            m.confidence = 0.1;
            m.created_at = chrono::Utc::now() - chrono::Duration::days(2);
        });
        let second = insert(&store, &ns(), "low two", |m| {
            m.confidence = 0.2;
            m.created_at = chrono::Utc::now() - chrono::Duration::days(1);
        });
        let key = review_item_key(ReviewReason::LowConfidence, std::slice::from_ref(&first));
        store
            .snooze_review_item(&ns(), &key, 7, "{}", chrono::Utc::now())
            .unwrap();

        let plan = store
            .review_queue(
                &ns(),
                &ReviewQueueParams {
                    limit: 1,
                    ..params()
                },
                chrono::Utc::now(),
            )
            .unwrap();
        assert_eq!(plan.items.len(), 1);
        assert_eq!(
            plan.items[0].members[0].id, second,
            "the unsnoozed row must fill the bounded window"
        );
    }

    #[test]
    fn snooze_upserts_and_appends_a_review_resolve_oplog_row() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let key = "contradiction:x:y";
        let now = chrono::Utc::now();
        store
            .snooze_review_item(&ns(), key, 7, r#"{"action":"snooze"}"#, now)
            .unwrap();
        // Snoozing again REPLACES the row (one row per item, bounded).
        store
            .snooze_review_item(&ns(), key, 14, r#"{"action":"snooze"}"#, now)
            .unwrap();
        let (count, until): (i64, i64) = store
            .conn
            .query_row(
                "SELECT COUNT(*), MAX(snooze_until) FROM review_state WHERE item_key = ?1",
                rusqlite::params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 1, "upsert, not append");
        assert_eq!(until, now.timestamp() + 14 * 86_400);

        let ops: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM memory_oplog WHERE op = 'review_resolve' AND namespace = ?1",
                rusqlite::params![ns().as_db_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ops, 2, "every snooze is oplog-recorded (REV-4)");
    }

    #[test]
    fn record_review_resolution_marks_reviewed_at_and_appends_oplog() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let key = "near_duplicate:x:y";
        let now = chrono::Utc::now();
        store
            .record_review_resolution(&ns(), key, r#"{"action":"keep"}"#, now)
            .unwrap();
        let (reviewed_at, snooze_until): (i64, Option<i64>) = store
            .conn
            .query_row(
                "SELECT reviewed_at, snooze_until FROM review_state WHERE item_key = ?1",
                rusqlite::params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(reviewed_at, now.timestamp());
        assert_eq!(snooze_until, None, "a non-snooze resolution never hides");
        let details: String = store
            .conn
            .query_row(
                "SELECT details FROM memory_oplog WHERE op = 'review_resolve'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(details.contains("keep"), "{details}");
        // A later snooze on the same key must not lose the row (upsert).
        store.snooze_review_item(&ns(), key, 7, "{}", now).unwrap();
        // And a later plain resolution CLEARS the snooze (the user acted on it).
        store
            .record_review_resolution(&ns(), key, r#"{"action":"demote"}"#, now)
            .unwrap();
        let snooze_until: Option<i64> = store
            .conn
            .query_row(
                "SELECT snooze_until FROM review_state WHERE item_key = ?1",
                rusqlite::params![key],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(snooze_until, None, "acting on an item clears its snooze");
    }

    #[test]
    fn record_review_sweep_appends_a_namespace_stamped_bulk_row() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        store
            .record_review_sweep(
                &ns(),
                r#"{"policy":"auto-merge-dups","merged":2}"#,
                chrono::Utc::now(),
            )
            .unwrap();
        let (op, memory_id, namespace, details): (String, String, String, String) = store
            .conn
            .query_row(
                "SELECT op, memory_id, namespace, details FROM memory_oplog",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(op, "review_sweep");
        assert_eq!(
            memory_id, "",
            "bulk rows use the empty sentinel (replay skips)"
        );
        assert_eq!(namespace, ns().as_db_string());
        assert!(details.contains("auto-merge-dups"));
    }

    /// DRIFT/agreement: the pair-scoped revalidation predicate must match the
    /// queue's contradiction listing (and therefore `active_contradicts`).
    #[test]
    fn contradiction_pair_active_matches_the_queue_semantics() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let other = Namespace::Project("elsewhere".into());

        let a = insert(&store, &ns(), "a", |_| {});
        let b = insert(&store, &ns(), "b", |_| {});
        contradict(&store, &a, &b);
        assert!(store.contradiction_pair_active(&ns(), &a, &b).unwrap());
        // Direction-independent (the canonical-pair rule).
        assert!(store.contradiction_pair_active(&ns(), &b, &a).unwrap());

        // No edge between the pair: not a contradiction item, even though
        // both are active.
        let c = insert(&store, &ns(), "c", |_| {});
        assert!(!store.contradiction_pair_active(&ns(), &a, &c).unwrap());

        // An archived endpoint breaks the pair (the active_contradicts rule).
        store.archive_memory(&b).unwrap();
        assert!(!store.contradiction_pair_active(&ns(), &a, &b).unwrap());

        // Cross-namespace edges never count in `ns`.
        let foreign = insert(&store, &other, "foreign", |_| {});
        contradict(&store, &a, &foreign);
        assert!(!store
            .contradiction_pair_active(&ns(), &a, &foreign)
            .unwrap());
    }

    // --- atomic merge (review finding: single-writer, single-transaction) -----

    fn combined_note(namespace: &Namespace, content: &str) -> MemoryNote {
        let mut m = MemoryNote::new(namespace.clone(), content.into(), MemoryType::Insight, 6);
        m.summary = content.to_string();
        m
    }

    fn v_unit() -> [f32; 8] {
        [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
    }

    #[test]
    fn policy_duplicate_recovered_warning_and_link_origins_still_protect() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("warnings");
        let source = SqliteStore::open_with_model(&db, 8, "test").unwrap();
        let victim = plain(&source, "removed");
        let mut pairs = Vec::new();
        for text in ["warning", "authored", "hint"] {
            let mut row = combined_note(&ns(), text);
            row.embedding_model = "test".into();
            row.embedding_input_version = "v2-composite".into();
            row.origin_source = Some("hook".into());
            source.insert_memory(&row, Some(&v_unit())).unwrap();
            let a = row.id;
            row.id = MemoryId::new();
            source.insert_memory(&row, Some(&v_unit())).unwrap();
            let b = row.id;
            let edge = rb_types::MemoryLink {
                source_id: a.clone(),
                target_id: b.clone(),
                link_type: rb_types::LinkType::References,
                reason: "similar".into(),
                strength: 1.,
                created_at: chrono::Utc::now(),
            };
            match text {
                "warning" => link(&source, &a, &victim, rb_types::LinkType::DerivedFrom),
                "authored" => source.add_link(&edge).unwrap(),
                _ => source.add_generated_link(&edge).unwrap(),
            }
            pairs.push((a, b));
        }
        purge(&source, &victim);
        let warning = dependency_items(&source).remove(0);
        source
            .snooze_review_item(&ns(), &warning.key, 7, "{}", chrono::Utc::now())
            .unwrap();
        drop(source);
        let mut bytes = Vec::new();
        SnapshotReader::open(&db)
            .unwrap()
            .write_recovery(&ns(), &mut bytes)
            .unwrap();
        let snapshot = RecoverySnapshot::read(
            std::io::Cursor::new(bytes),
            &ns(),
            &dir.path().join("stage"),
        )
        .unwrap();
        let target = dir.path().join("target");
        snapshot.install(&target, &ns(), false).unwrap();
        let store = SqliteStore::open_with_model(&target, 8, "test").unwrap();
        let before = store.last_oplog_seq().unwrap();
        let plan = queue(&store, &params());
        assert_eq!(plan.totals.near_duplicates, 1);
        assert_eq!(plan.items[0].key, merge_key(&pairs[2].0, &pairs[2].1));
        for (a, b) in &pairs[..2] {
            for (x, y) in [(a, b), (b, a)] {
                assert!(store.supersede_duplicate(&ns(), x, y).unwrap().is_none());
                assert!(store
                    .supersede_duplicate_planned(&ns(), x, y, 0.95)
                    .unwrap()
                    .is_none());
            }
        }
        assert_eq!(store.last_oplog_seq().unwrap(), before);
    }
    #[test]
    fn policy_duplicate_external_evidence_is_excluded_before_knn_and_since() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let evidence = insert(&store, &ns(), "outside", |_| {});
        let mut disputed = Vec::new();
        for i in 0..12 {
            let id = insert_vec(&store, &ns(), "fact", v_unit());
            if i % 2 == 0 {
                contradict(&store, &id, &evidence);
            } else {
                contradict(&store, &evidence, &id);
            }
            disputed.push(id);
        }
        let since = store.last_oplog_seq().unwrap();
        let a = insert_vec(&store, &ns(), "fact", [1., 0.1, 0., 0., 0., 0., 0., 0.]);
        let b = insert_vec(&store, &ns(), "fact", [1., -0.1, 0., 0., 0., 0., 0., 0.]);
        let before = store.last_oplog_seq().unwrap();
        let plan = queue(
            &store,
            &ReviewQueueParams {
                limit: 1,
                since: Some(since),
                ..params()
            },
        );
        assert_eq!(plan.items[0].key, merge_key(&a, &b));
        assert_eq!(plan.totals.near_duplicates, 1);
        for id in disputed {
            assert!(store
                .contradiction_pair_active(&ns(), &id, &evidence)
                .unwrap());
        }
        assert_eq!(store.last_oplog_seq().unwrap(), before);
    }

    #[test]
    fn review_merge_rejects_prepared_output_with_different_authority_or_lifecycle() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert_vec(&store, &ns(), "pair", v_unit());
        let b = insert_vec(&store, &ns(), "pair", v_unit());
        let left = store.get_memory(&a).unwrap().unwrap();
        let right = store.get_memory(&b).unwrap().unwrap();
        let before = store.last_oplog_seq().unwrap();
        for case in 0..6 {
            let mut output = left.clone();
            output.id = MemoryId::new();
            match case {
                0 => output.summary = "not prepared".into(),
                1 => output.importance += 1,
                2 => output.session_id = Some("other".into()),
                3 => output.human_curated = true,
                4 => output.access_count = 9,
                _ => output.origin_source = Some("cli".into()),
            }
            let result = store.review_merge(
                &ns(),
                &left,
                &right,
                0.95,
                &output,
                Some(&v_unit()),
                "{}",
                false,
                chrono::Utc::now(),
            );
            assert!(
                matches!(result, Err(Error::StalePlan(_))),
                "case {case}: {result:?}"
            );
            assert!(store.get_memory(&output.id).unwrap().is_none());
            assert_eq!(store.last_oplog_seq().unwrap(), before);
        }
    }

    #[test]
    fn similarity_hint_review_union_preserves_authored_collisions() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert_vec(&store, &ns(), "one", v_unit());
        let b = insert_vec(&store, &ns(), "two", v_unit());
        let outside = insert(&store, &ns(), "outside", |_| {});
        let other = insert(&store, &ns(), "other", |_| {});
        for (src, dst, generated) in [
            (&a, &outside, true),
            (&outside, &a, true),
            (&b, &outside, false),
            (&outside, &b, false),
            (&other, &a, true),
            (&b, &other, true),
        ] {
            let link = rb_types::MemoryLink {
                source_id: src.clone(),
                target_id: dst.clone(),
                link_type: rb_types::LinkType::References,
                reason: "similar".into(),
                strength: 1.,
                created_at: chrono::Utc::now(),
            };
            if generated {
                store.add_generated_link(&link).unwrap();
            } else {
                store.add_link(&link).unwrap();
            }
        }
        let output = combined_note(&ns(), "one and two");
        store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&b).unwrap().unwrap(),
                0.95,
                &output,
                Some(&v_unit()),
                "{}",
                true,
                chrono::Utc::now(),
            )
            .unwrap();
        for (external, expected) in [(&outside, false), (&other, true)] {
            for (src, dst) in [(&output.id, external), (external, &output.id)] {
                let hint: bool = store.conn.query_row("SELECT is_similarity_hint FROM memory_links WHERE source_id=?1 AND target_id=?2",[src.to_string(),dst.to_string()],|r|r.get(0)).unwrap();
                assert_eq!(hint, expected);
            }
        }
    }

    #[test]
    fn policy_duplicate_skips_hidden_disputes_and_checks_before_consumption() {
        for reverse in [false, true] {
            let store = SqliteStore::open_in_memory(8).unwrap();
            let a = insert_vec(&store, &ns(), "x", v_unit());
            let b = insert_vec(&store, &ns(), "x", v_unit());
            let c = insert_vec(&store, &ns(), "x", v_unit());
            let d = insert_vec(&store, &ns(), "x", v_unit());
            let different = insert_vec(&store, &ns(), "not x", v_unit());
            let (x, y) = if reverse { (&a, &b) } else { (&b, &a) };
            contradict(&store, x, y);
            let key = review_item_key(ReviewReason::Contradiction, &[a.clone(), b.clone()]);
            store
                .snooze_review_item(&ns(), &key, 7, "{}", chrono::Utc::now())
                .unwrap();
            let before = store.last_oplog_seq().unwrap();
            let p = queue(
                &store,
                &ReviewQueueParams {
                    limit: 1,
                    ..params()
                },
            );
            assert_eq!(p.totals.near_duplicates, 1);
            assert_eq!(p.items[0].key, merge_key(&c, &d));
            let manual = queue(&store, &with_evidence());
            assert!(manual
                .items
                .iter()
                .all(|item| item.key != merge_key(&a, &b)));
            assert!(manual.totals.near_duplicates > 1);
            assert_eq!(before, store.last_oplog_seq().unwrap());
            assert!(store
                .get_memory(&different)
                .unwrap()
                .unwrap()
                .archived_at
                .is_none());
        }
    }

    #[test]
    fn review_merge_refuses_disguised_contradiction_and_late_scrub() {
        for explicit in [false, true] {
            let store = SqliteStore::open_in_memory(8).unwrap();
            let a = insert_vec(&store, &ns(), "secret", v_unit());
            let b = insert_vec(&store, &ns(), "secret", v_unit());
            let mut output = store.get_memory(&a).unwrap().unwrap();
            output.id = MemoryId::new();
            let left = store.get_memory(&a).unwrap().unwrap();
            let right = store.get_memory(&b).unwrap().unwrap();
            let merge = || {
                store.review_merge(
                    &ns(),
                    &left,
                    &right,
                    0.95,
                    &output,
                    Some(&v_unit()),
                    "{}",
                    explicit,
                    chrono::Utc::now(),
                )
            };
            if explicit {
                contradict(&store, &a, &b);
            } else {
                store
                    .conn
                    .execute("UPDATE memories SET content = 'redacted'", [])
                    .unwrap();
            }
            let before = store.last_oplog_seq().unwrap();
            let err = merge().unwrap_err();
            if explicit {
                assert!(matches!(err, Error::InvalidArgument(_)));
            } else {
                assert!(matches!(err, Error::StalePlan(_)));
            }
            assert_eq!(store.last_oplog_seq().unwrap(), before);
            assert!(store.get_memory(&output.id).unwrap().is_none());
            assert_eq!(store.vector_search(&ns(), &v_unit(), 8).unwrap().len(), 2);
        }
    }

    fn merge_key(a: &MemoryId, b: &MemoryId) -> String {
        review_item_key(ReviewReason::NearDuplicate, &[a.clone(), b.clone()])
    }

    /// Vikunja #102 (PR #109 review): the combined memory is recorded at the
    /// SAME instant the originals are archived, not at its earlier compose
    /// time, so an as-of list never shows the merge and its originals at once.
    #[test]
    fn review_merge_records_the_combined_memory_at_the_archive_instant() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert_vec(&store, &ns(), "twin a", v_unit());
        let b = insert_vec(&store, &ns(), "twin b", v_unit());
        let mut note = combined_note(&ns(), "combined twin");
        // Composed an hour before the merge transaction runs.
        note.created_at -= chrono::Duration::hours(1);
        note.updated_at = note.created_at;
        let now = chrono::Utc::now();
        store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&b).unwrap().unwrap(),
                0.95,
                &note,
                Some(&v_unit()),
                "{}",
                true,
                now,
            )
            .unwrap();
        let merged = store.get_memory(&note.id).unwrap().unwrap();
        assert_eq!(merged.created_at.timestamp(), now.timestamp());
        for old in [&a, &b] {
            let m = store.get_memory(old).unwrap().unwrap();
            assert_eq!(m.archived_at.map(|t| t.timestamp()), Some(now.timestamp()));
        }
    }

    #[test]
    fn review_merge_returns_insert_and_both_supersedes_even_with_note_links() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert_vec(&store, &ns(), "twin a", v_unit());
        let b = insert_vec(&store, &ns(), "twin b", v_unit());
        let mut note = combined_note(&ns(), "combined twin");
        let now = chrono::Utc::now();
        note.links.push(rb_types::MemoryLink {
            source_id: note.id.clone(),
            target_id: insert(&store, &ns(), "outside", |_| {}),
            link_type: rb_types::LinkType::Extends,
            strength: 1.0,
            reason: "explicit merge".into(),
            created_at: now,
        });
        let before = store.last_oplog_seq().unwrap();
        let positions = store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&b).unwrap().unwrap(),
                0.95,
                &note,
                Some(&v_unit()),
                r#"{"action":"merge"}"#,
                true,
                now,
            )
            .unwrap();

        let changes = store
            .oplog_changes_since(&ns(), before, 10)
            .unwrap()
            .changes;
        assert_eq!(changes[1].kind, rb_types::ChangeKind::Updated);
        for (index, id, kind, seq) in [
            (0, note.id, rb_types::ChangeKind::Created, positions[0]),
            (2, a, rb_types::ChangeKind::Archived, positions[1]),
            (3, b, rb_types::ChangeKind::Archived, positions[2]),
        ] {
            assert_eq!(changes[index].id, id);
            assert_eq!(changes[index].kind, kind);
            assert_eq!(changes[index].seq, Some(seq));
        }
    }

    #[test]
    fn review_merge_supersedes_both_into_the_combined_memory() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert_vec(&store, &ns(), "twin a", v_unit());
        let b = insert_vec(&store, &ns(), "twin b", v_unit());
        let note = combined_note(&ns(), "combined twin");
        let now = chrono::Utc::now();

        store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&b).unwrap().unwrap(),
                0.95,
                &note,
                Some(&v_unit()),
                r#"{"action":"merge"}"#,
                true,
                now,
            )
            .unwrap();

        let merged = store.get_memory(&note.id).unwrap().expect("combined row");
        assert!(merged.archived_at.is_none(), "the combined memory is live");
        for old in [&a, &b] {
            let m = store.get_memory(old).unwrap().unwrap();
            assert!(m.archived_at.is_some(), "{old} archived");
            assert_eq!(
                m.superseded_by,
                Some(note.id.clone()),
                "{old} points at the merge"
            );
        }
        // The combined memory owns a live vector; the originals' are pruned.
        let vectors: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM memory_vectors", [], |r| r.get(0))
            .unwrap();
        assert_eq!(vectors, 1, "one live vector: the combined memory's");
        // One review_resolve audit row + two supersede rows + the insert.
        for (op, want) in [("insert", 3i64), ("supersede", 2), ("review_resolve", 1)] {
            let got: i64 = store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM memory_oplog WHERE op = ?1",
                    rusqlite::params![op],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(got, want, "{op} oplog rows");
        }
        // reviewed_at stamped for the pair's canonical key.
        let reviewed: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM review_state WHERE item_key = ?1 AND snooze_until IS NULL",
                rusqlite::params![merge_key(&a, &b)],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reviewed, 1);
    }

    #[test]
    fn review_merge_requires_explicit_intent_to_supersede_curated_member() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert_vec(&store, &ns(), "twin a", v_unit());
        let b = insert_vec(&store, &ns(), "twin b", v_unit());
        store
            .update_memory(
                &a,
                &rb_types::MemoryUpdates {
                    human_curated: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();

        let combined = combined_note(&ns(), "combined twin");
        let before = store.last_oplog_seq().unwrap();
        assert!(matches!(
            store.review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&b).unwrap().unwrap(),
                0.95,
                &combined,
                Some(&v_unit()),
                "{}",
                false,
                chrono::Utc::now(),
            ),
            Err(Error::StalePlan(_))
        ));
        assert_eq!(store.last_oplog_seq().unwrap(), before);
        assert!(store.get_memory(&combined.id).unwrap().is_none());
        assert!(store.get_memory(&a).unwrap().unwrap().archived_at.is_none());
        assert!(store.get_memory(&b).unwrap().unwrap().archived_at.is_none());

        store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&b).unwrap().unwrap(),
                0.95,
                &combined,
                Some(&v_unit()),
                "{}",
                true,
                chrono::Utc::now(),
            )
            .unwrap();
        let curated = store.get_memory(&a).unwrap().unwrap();
        assert!(curated.human_curated);
        assert_eq!(curated.superseded_by, Some(combined.id));
    }

    #[test]
    fn review_merge_is_all_or_nothing_when_a_supersede_pointer_is_taken() {
        // Review finding (CRITICAL): the guarded pointer UPDATE
        // (`WHERE superseded_by IS NULL AND archived_at IS NULL`) must fail
        // the WHOLE transaction — never a split chain, never an orphaned
        // combined memory (this is also the item-6 rollback proof: the
        // combined insert happens BEFORE the failing guard and must vanish).
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert_vec(&store, &ns(), "twin a", v_unit());
        let b = insert_vec(&store, &ns(), "twin b", v_unit());
        let other = insert_vec(
            &store,
            &ns(),
            "unrelated",
            [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        );
        // Simulate a concurrent winner: b's pointer is already taken while b
        // is still active (the exact interleaving the unguarded UPDATE let
        // through).
        store
            .conn
            .execute(
                "UPDATE memories SET superseded_by = ?1 WHERE memory_id = ?2",
                rusqlite::params![other.to_string(), b.to_string()],
            )
            .unwrap();

        let note = combined_note(&ns(), "combined twin");
        let err = store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&b).unwrap().unwrap(),
                0.95,
                &note,
                Some(&v_unit()),
                "{}",
                true,
                chrono::Utc::now(),
            )
            .unwrap_err();
        assert!(
            matches!(err, Error::StalePlan(_)),
            "distinct error: {err:?}"
        );

        // ALL-OR-NOTHING: no combined row, `a` fully untouched, no audit row.
        assert!(
            store.get_memory(&note.id).unwrap().is_none(),
            "insert rolled back"
        );
        let a_row = store.get_memory(&a).unwrap().unwrap();
        assert!(a_row.archived_at.is_none() && a_row.superseded_by.is_none());
        let audits: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM memory_oplog WHERE op IN ('review_resolve','supersede')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(audits, 0, "no partial audit trail survives the rollback");
    }

    #[test]
    fn review_merge_rejects_already_resolved_members_with_stale_plan() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert_vec(&store, &ns(), "twin a", v_unit());
        let b = insert_vec(&store, &ns(), "twin b", v_unit());
        store.archive_memory(&b).unwrap();

        let note = combined_note(&ns(), "combined twin");
        let err = store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&b).unwrap().unwrap(),
                0.95,
                &note,
                Some(&v_unit()),
                "{}",
                true,
                chrono::Utc::now(),
            )
            .unwrap_err();
        assert!(matches!(err, Error::StalePlan(_)), "{err:?}");
        assert!(store.get_memory(&note.id).unwrap().is_none());

        // Missing or foreign-namespace members are NotFound (fail closed).
        let ghost = combined_note(&ns(), "missing");
        let err = store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &ghost,
                0.95,
                &note,
                Some(&v_unit()),
                "{}",
                true,
                chrono::Utc::now(),
            )
            .unwrap_err();
        assert!(matches!(err, Error::NotFound(_)), "{err:?}");
        let other_ns = Namespace::Project("elsewhere".into());
        let foreign = insert_vec(&store, &other_ns, "foreign twin", v_unit());
        let err = store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&foreign).unwrap().unwrap(),
                0.95,
                &note,
                Some(&v_unit()),
                "{}",
                true,
                chrono::Utc::now(),
            )
            .unwrap_err();
        assert!(matches!(err, Error::NotFound(_)), "{err:?}");
    }

    #[test]
    fn review_merge_revalidates_similarity_at_resolve_time() {
        // Review finding (TOCTOU): the wire would otherwise accept Merge for
        // ANY two active ids — the pair must still qualify as near-duplicates
        // AT RESOLVE TIME, through the same similarity unit near_duplicates()
        // reports.
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert_vec(&store, &ns(), "one thing", v_unit());
        let b = insert_vec(
            &store,
            &ns(),
            "another thing entirely",
            [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        );
        let note = combined_note(&ns(), "bogus merge");
        let err = store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&b).unwrap().unwrap(),
                0.95,
                &note,
                Some(&v_unit()),
                "{}",
                true,
                chrono::Utc::now(),
            )
            .unwrap_err();
        assert!(
            matches!(err, Error::StalePlan(_)),
            "orthogonal pair: {err:?}"
        );
        assert!(store.get_memory(&note.id).unwrap().is_none());

        // A member with no stored vector cannot be revalidated: stale plan.
        let no_vec = insert(&store, &ns(), "vectorless", |_| {});
        let err = store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&no_vec).unwrap().unwrap(),
                0.95,
                &note,
                Some(&v_unit()),
                "{}",
                true,
                chrono::Utc::now(),
            )
            .unwrap_err();
        assert!(
            matches!(err, Error::StalePlan(_)),
            "missing vector: {err:?}"
        );
    }

    /// DRIFT TEST: the merge revalidation and `near_duplicates()` must share
    /// one similarity unit — a pair near_duplicates() admits at threshold t
    /// must pass revalidation at the same t.
    #[test]
    fn review_merge_similarity_agrees_with_near_duplicates() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        // Similar but not identical: cosine ~0.894.
        let a = insert_vec(&store, &ns(), "close one", v_unit());
        let b = insert_vec(
            &store,
            &ns(),
            "close two",
            [1.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        );
        let dups = store.near_duplicates(&ns(), &a, 0.85, 10).unwrap();
        let (dup_id, sim) = dups.first().expect("the 0.89 pair is admitted at 0.85");
        assert_eq!(dup_id, &b);

        // Revalidation at exactly the reported similarity must ADMIT the pair
        // (>= semantics, same unit)...
        let note = combined_note(&ns(), "combined close");
        store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&b).unwrap().unwrap(),
                *sim,
                &note,
                Some(&v_unit()),
                "{}",
                true,
                chrono::Utc::now(),
            )
            .unwrap();
        // ...which also proves the two paths agree on the number itself: a
        // stricter bound just above it must REJECT (checked on fresh twins in
        // review_merge_revalidates_similarity_at_resolve_time).
    }

    #[test]
    fn review_merge_carries_union_of_external_links() {
        // Review finding (HIGH): the originals' graph edges must survive the
        // merge — copied (not moved) onto the combined memory, deduped, with
        // the intra-pair edge and supersede-machinery edges dropped (a merged
        // memory must not link to itself or fake a chain).
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert_vec(&store, &ns(), "twin a", v_unit());
        let b = insert_vec(&store, &ns(), "twin b", v_unit());
        let x = insert(&store, &ns(), "outside x", |_| {});
        let z = insert(&store, &ns(), "outside z", |_| {});

        let link = |src: &MemoryId, dst: &MemoryId, lt: rb_types::LinkType| {
            store
                .add_link(&rb_types::MemoryLink {
                    source_id: src.clone(),
                    target_id: dst.clone(),
                    link_type: lt,
                    strength: 1.0,
                    reason: "seeded".to_string(),
                    created_at: chrono::Utc::now(),
                })
                .unwrap();
        };
        // Outgoing from a; incoming to b; the SAME edge from both members
        // (dedupe); the intra-pair edge (dropped); a supersedes row (never
        // copied — that edge type belongs to the supersede machinery).
        link(&a, &x, rb_types::LinkType::Extends);
        link(&z, &b, rb_types::LinkType::References);
        link(&a, &z, rb_types::LinkType::References);
        link(&b, &z, rb_types::LinkType::References);
        link(&a, &b, rb_types::LinkType::References);
        link(&b, &x, rb_types::LinkType::Supersedes);

        let note = combined_note(&ns(), "combined twin");
        store
            .review_merge(
                &ns(),
                &store.get_memory(&a).unwrap().unwrap(),
                &store.get_memory(&b).unwrap().unwrap(),
                0.95,
                &note,
                Some(&v_unit()),
                "{}",
                true,
                chrono::Utc::now(),
            )
            .unwrap();

        let count = |sql: &str, p1: &str, p2: &str| -> i64 {
            store
                .conn
                .query_row(sql, rusqlite::params![p1, p2], |r| r.get(0))
                .unwrap()
        };
        let new_str = note.id.to_string();
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM memory_links WHERE source_id = ?1 AND target_id = ?2",
                &new_str,
                &x.to_string()
            ),
            1,
            "outgoing extends edge copied"
        );
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM memory_links WHERE source_id = ?1 AND target_id = ?2",
                &z.to_string(),
                &new_str
            ),
            1,
            "incoming references edge copied"
        );
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM memory_links WHERE source_id = ?1 AND target_id = ?2",
                &new_str,
                &z.to_string()
            ),
            1,
            "the duplicate a->z / b->z edge collapses to ONE copy"
        );
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM memory_links WHERE source_id = ?1 AND target_id = ?1 AND ?2 = ?2",
                &new_str,
                &new_str
            ),
            0,
            "the intra-pair edge must not become a self-link"
        );
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM memory_links WHERE source_id = ?1 AND link_type = 'supersedes' AND ?2 = ?2",
                &new_str,
                &new_str
            ),
            0,
            "supersede-machinery edges are never copied"
        );
        // Copies, not moves: the archived originals keep their history.
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM memory_links WHERE source_id = ?1 AND target_id = ?2",
                &a.to_string(),
                &x.to_string()
            ),
            1,
            "the original's edge stays for the audit trail"
        );
    }

    // --- since ------------------------------------------------------------------

    #[test]
    fn since_limits_the_queue_to_recently_touched_memories() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert(&store, &ns(), "old low", |m| m.confidence = 0.1);
        let cutoff = store.latest_oplog_seq_for(&a).unwrap().unwrap();
        let b = insert(&store, &ns(), "new low", |m| m.confidence = 0.2);

        let plan = store
            .review_queue(
                &ns(),
                &ReviewQueueParams {
                    since: Some(cutoff),
                    ..params()
                },
                chrono::Utc::now(),
            )
            .unwrap();
        let ids: Vec<&MemoryId> = plan.items.iter().map(|i| &i.members[0].id).collect();
        assert_eq!(ids, vec![&b], "only the memory touched after the cursor");

        // A pair qualifies when EITHER side was touched after the cursor.
        let c = insert(&store, &ns(), "contra c", |_| {});
        let cutoff2 = store.latest_oplog_seq_for(&c).unwrap().unwrap();
        contradict(&store, &a, &c);
        let plan = store
            .review_queue(
                &ns(),
                &ReviewQueueParams {
                    since: Some(cutoff2),
                    ..params()
                },
                chrono::Utc::now(),
            )
            .unwrap();
        assert!(
            plan.items
                .iter()
                .any(|i| i.reason == ReviewReason::Contradiction),
            "the link touched a side after the cursor: {:?}",
            plan.items
        );
    }

    // --- anchor drift --------------------------------------------------------

    fn hash(c: char) -> String {
        c.to_string().repeat(64)
    }

    fn hashed(path: &str, h: char) -> rb_types::MemoryAnchor {
        let mut anchor = rb_types::MemoryAnchor::new(rb_types::AnchorKind::File, path).unwrap();
        anchor.file_hash = Some(hash(h));
        anchor
    }

    fn known_state() -> rb_types::ObservedRepoState {
        rb_types::ObservedRepoState {
            head_commit: Some("reaffirmed-at".to_string()),
            worktree_clean: true,
        }
    }

    fn with_evidence() -> ReviewQueueParams {
        ReviewQueueParams {
            evidence_items: true,
            ..params()
        }
    }

    /// Record one observation of `anchor` on `id` (current hash `h`, absent
    /// for `missing`) at a clean `head`.
    fn observe(
        store: &SqliteStore,
        id: &MemoryId,
        anchor: &rb_types::MemoryAnchor,
        status: rb_types::AnchorStatus,
        h: Option<char>,
    ) -> rb_types::AnchorObservation {
        let observation =
            rb_types::AnchorObservation::of(id.clone(), anchor, status, h.map(hash), None);
        let recorded = store
            .record_anchor_observations(
                &ns(),
                std::slice::from_ref(&observation),
                &rb_types::ObservedRepoState {
                    head_commit: Some("head".to_string()),
                    worktree_clean: true,
                },
                1_800_000_000,
            )
            .unwrap();
        assert_eq!(recorded, 1);
        observation
    }

    fn stored_hash(store: &SqliteStore, id: &MemoryId, path: &str) -> Option<String> {
        store
            .get_memory(id)
            .unwrap()
            .unwrap()
            .anchors
            .into_iter()
            .find(|a| a.value == path)
            .and_then(|a| a.file_hash)
    }

    #[test]
    fn a_changed_anchor_is_an_item_except_in_a_policy_queue() {
        use rb_types::AnchorStatus;
        let store = SqliteStore::open_in_memory(8).unwrap();
        let db = hashed("src/db.rs", 'a');
        let api = hashed("src/api.rs", 'b');
        let drifted = insert(&store, &ns(), "about the db layer", |m| {
            m.anchors = vec![db.clone(), api.clone()];
        });
        let steady = insert(&store, &ns(), "about the api layer", |m| {
            m.anchors = vec![api.clone()];
        });
        observe(&store, &drifted, &db, AnchorStatus::Changed, Some('c'));
        observe(&store, &drifted, &api, AnchorStatus::Unchanged, Some('b'));
        observe(&store, &steady, &api, AnchorStatus::Unchanged, Some('b'));
        // A contradiction pair, to pin the priority order.
        let x = insert(&store, &ns(), "x says yes", |_| {});
        let y = insert(&store, &ns(), "y says no", |_| {});
        contradict(&store, &x, &y);

        // The queue a policy pass works on has no drift items.
        let for_policy = queue(&store, &params());
        assert!(for_policy
            .items
            .iter()
            .all(|item| item.reason != ReviewReason::AnchorChanged));
        assert_eq!(for_policy.totals.anchor_changed, 0);

        let plan = queue(&store, &with_evidence());
        assert_eq!(plan.totals.anchor_changed, 1);
        assert_eq!(plan.items[0].reason, ReviewReason::Contradiction);
        let item = &plan.items[1];
        assert_eq!(item.reason, ReviewReason::AnchorChanged);
        assert_eq!(
            item.key,
            review_item_key(ReviewReason::AnchorChanged, std::slice::from_ref(&drifted))
        );
        assert_eq!(item.members.len(), 1);
        assert_eq!(item.members[0].id, drifted);
        // The item names the drifted anchor and what was observed, and only it.
        assert_eq!(item.drift.len(), 1);
        assert_eq!(item.drift[0].path, "src/db.rs");
        assert_eq!(item.drift[0].status, AnchorStatus::Changed);
        assert_eq!(item.drift[0].current_hash, Some(hash('c')));
        // Everything else in the queue is exactly the policy queue.
        let rest: Vec<_> = plan
            .items
            .iter()
            .filter(|item| item.reason != ReviewReason::AnchorChanged)
            .cloned()
            .collect();
        assert_eq!(rest, for_policy.items);
    }

    #[test]
    fn missing_anchors_archived_memories_and_snoozes_shape_the_drift_tier() {
        use rb_types::AnchorStatus;
        let store = SqliteStore::open_in_memory(8).unwrap();
        let gone = hashed("src/gone.rs", 'a');
        let missing = insert(&store, &ns(), "about a deleted file", |m| {
            m.anchors = vec![gone.clone()];
        });
        let archived = insert(&store, &ns(), "archived and drifted", |m| {
            m.anchors = vec![gone.clone()];
        });
        observe(&store, &missing, &gone, AnchorStatus::Missing, None);
        observe(&store, &archived, &gone, AnchorStatus::Changed, Some('c'));
        store.archive_memory(&archived).unwrap();

        let plan = queue(&store, &with_evidence());
        let drift: Vec<_> = plan
            .items
            .iter()
            .filter(|item| item.reason == ReviewReason::AnchorChanged)
            .collect();
        assert_eq!(drift.len(), 1, "an archived memory is not reviewed");
        assert_eq!(drift[0].members[0].id, missing);
        assert_eq!(drift[0].drift[0].status, AnchorStatus::Missing);

        store
            .snooze_review_item(&ns(), &drift[0].key, 7, "{}", chrono::Utc::now())
            .unwrap();
        let snoozed = queue(&store, &with_evidence());
        assert_eq!(snoozed.totals.anchor_changed, 0);
        assert_eq!(snoozed.totals.snoozed, 1);
    }

    #[test]
    fn hook_and_consolidation_preserve_pending_drift() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let anchor = hashed("src/lib.rs", 'a');
        let mut old = combined_note(&ns(), "same text");
        old.origin_source = Some("hook".into());
        old.anchors.push(anchor.clone());
        let mut new = old.clone();
        new.id = MemoryId::new();
        store.insert_memory(&old, Some(&v_unit())).unwrap();
        observe(
            &store,
            &old.id,
            &anchor,
            rb_types::AnchorStatus::Missing,
            None,
        );
        let key = rb_types::RequestKey::new("hook".into(), b"same text").unwrap();
        store
            .insert_memory_keyed(&new, Some(&v_unit()), None, &key, 1_800_000_001)
            .unwrap();
        assert_eq!(queue(&store, &with_evidence()).totals.anchor_changed, 1);
        assert!(store
            .equivalent_duplicates(&ns(), &new.id, 0.97, 8, DuplicateIntent::Hook)
            .unwrap()
            .is_empty());
        assert!(store
            .supersede_duplicate_planned(&ns(), &old.id, &new.id, 0.95)
            .unwrap()
            .is_none());
        observe(
            &store,
            &old.id,
            &anchor,
            rb_types::AnchorStatus::Unchanged,
            Some('a'),
        );
        assert!(store
            .supersede_duplicate(&ns(), &old.id, &new.id)
            .unwrap()
            .is_some());
    }

    #[test]
    fn automatic_merge_preserves_evidence() {
        use rb_types::{AnchorStatus, LinkType};
        for status in [
            Some(AnchorStatus::Changed),
            Some(AnchorStatus::Missing),
            None,
        ] {
            let store = SqliteStore::open_in_memory(8).unwrap();
            let anchor = hashed("src/db.rs", 'a');
            let mut pending = combined_note(&ns(), "awaiting review");
            pending.anchors.push(anchor.clone());
            store.insert_memory(&pending, Some(&v_unit())).unwrap();
            let twin = || {
                let mut twin = pending.clone();
                twin.id = MemoryId::new();
                store.insert_memory(&twin, Some(&v_unit())).unwrap();
                twin.id
            };
            let other = twin();
            assert_eq!(queue(&store, &params()).totals.near_duplicates, 1);
            let reason = if let Some(status) = status {
                observe(
                    &store,
                    &pending.id,
                    &anchor,
                    status,
                    (status == AnchorStatus::Changed).then_some('b'),
                );
                ReviewReason::AnchorChanged
            } else {
                let source = plain(&store, "source");
                link(&store, &pending.id, &source, LinkType::DerivedFrom);
                store.archive_memory(&source).unwrap();
                ReviewReason::DependencyChanged
            };
            let key = review_item_key(reason, std::slice::from_ref(&pending.id));
            store
                .snooze_review_item(&ns(), &key, 7, "{}", chrono::Utc::now())
                .unwrap();
            assert_eq!(queue(&store, &params()).totals.near_duplicates, 0);
            let merge = |a, b| {
                store.review_merge(
                    &ns(),
                    &store.get_memory(a).unwrap().unwrap(),
                    &store.get_memory(b).unwrap().unwrap(),
                    0.95,
                    &MemoryNote {
                        id: MemoryId::new(),
                        ..pending.clone()
                    },
                    Some(&v_unit()),
                    "{}",
                    false,
                    chrono::Utc::now(),
                )
            };
            let before = store.last_oplog_seq().unwrap();
            for (a, b) in [(&pending.id, &other), (&other, &pending.id)] {
                assert!(matches!(merge(a, b), Err(Error::StalePlan(_))));
                assert!(store.get_memory(a).unwrap().unwrap().archived_at.is_none());
            }
            assert_eq!(store.last_oplog_seq().unwrap(), before);
            let safe = twin();
            let plan = queue(&store, &params());
            let pair = plan
                .items
                .iter()
                .find(|i| i.reason == ReviewReason::NearDuplicate)
                .unwrap();
            assert_eq!(pair.key, merge_key(&other, &safe));
            merge(&other, &safe).unwrap();
        }
    }

    #[test]
    fn reaffirm_restamps_the_hash_and_a_later_change_flags_again() {
        use rb_types::AnchorStatus;
        let store = SqliteStore::open_in_memory(8).unwrap();
        let db = hashed("src/db.rs", 'a');
        let id = insert(&store, &ns(), "about the db layer", |m| {
            m.anchors = vec![db.clone()];
        });
        observe(&store, &id, &db, AnchorStatus::Changed, Some('c'));
        assert_eq!(queue(&store, &with_evidence()).totals.anchor_changed, 1);

        // The reviewer looks again: the file is now at hash `d`.
        let fresh = rb_types::AnchorObservation::of(
            id.clone(),
            &db,
            AnchorStatus::Changed,
            Some(hash('d')),
            None,
        );
        let now = chrono::Utc::now();
        let before_reaffirm = store.recall_revision().unwrap();
        let restamped = store
            .review_reaffirm(
                &ns(),
                &id,
                &[fresh],
                &known_state(),
                r#"{"reaffirmed_by":"me"}"#,
                now,
            )
            .unwrap();
        assert_eq!(restamped, 1);
        assert!(store.recall_revision().unwrap() > before_reaffirm);
        assert_eq!(stored_hash(&store, &id, "src/db.rs"), Some(hash('d')));
        assert_eq!(queue(&store, &with_evidence()).totals.anchor_changed, 0);

        // The latest observation is now `unchanged`, at the state the
        // reviewer's client saw, so recall can trust it there at once.
        let observations = store.anchor_observations(&ns(), &id).unwrap();
        assert_eq!(observations.len(), 1);
        assert_eq!(observations[0].observation.status, AnchorStatus::Unchanged);
        assert_eq!(observations[0].observation.current_hash, Some(hash('d')));
        assert_eq!(observations[0].state, known_state());

        // Who and when: the audit row and the review state, same transaction.
        let (details, at): (String, i64) = store
            .conn
            .query_row(
                "SELECT details, at FROM memory_oplog WHERE op = 'review_resolve'
                 ORDER BY seq DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(details, r#"{"reaffirmed_by":"me"}"#);
        assert_eq!(at, now.timestamp());
        let reviewed_at: i64 = store
            .conn
            .query_row(
                "SELECT reviewed_at FROM review_state WHERE item_key = ?1",
                [review_item_key(
                    ReviewReason::AnchorChanged,
                    std::slice::from_ref(&id),
                )],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reviewed_at, now.timestamp());

        // The file changes again and a client reports it: flagged again.
        let mut restamped_anchor = db.clone();
        restamped_anchor.file_hash = Some(hash('d'));
        observe(
            &store,
            &id,
            &restamped_anchor,
            AnchorStatus::Changed,
            Some('e'),
        );
        assert_eq!(queue(&store, &with_evidence()).totals.anchor_changed, 1);
    }

    #[test]
    fn reaffirm_is_refused_without_a_fresh_observation_or_on_a_missing_file() {
        use rb_types::AnchorStatus;
        let store = SqliteStore::open_in_memory(8).unwrap();
        let db = hashed("src/db.rs", 'a');
        let gone = hashed("src/gone.rs", 'b');
        let id = insert(&store, &ns(), "about two files", |m| {
            m.anchors = vec![db.clone(), gone.clone()];
        });
        observe(&store, &id, &db, AnchorStatus::Changed, Some('c'));
        observe(&store, &id, &gone, AnchorStatus::Missing, None);
        let before = store.anchor_observations(&ns(), &id).unwrap();
        let oplog_rows = |store: &SqliteStore| -> i64 {
            store
                .conn
                .query_row("SELECT COUNT(*) FROM memory_oplog", [], |r| r.get(0))
                .unwrap()
        };
        let rows_before = oplog_rows(&store);
        let fresh_db = rb_types::AnchorObservation::of(
            id.clone(),
            &db,
            AnchorStatus::Changed,
            Some(hash('d')),
            None,
        );
        let fresh_gone =
            rb_types::AnchorObservation::of(id.clone(), &gone, AnchorStatus::Missing, None, None);

        // No observation at all, one of two, and a missing file: all refused.
        for (fresh, names) in [
            (vec![], "src/db.rs"),
            (vec![fresh_db.clone()], "src/gone.rs"),
            (vec![fresh_db.clone(), fresh_gone], "src/gone.rs"),
        ] {
            let err = store
                .review_reaffirm(
                    &ns(),
                    &id,
                    &fresh,
                    &Default::default(),
                    "{}",
                    chrono::Utc::now(),
                )
                .unwrap_err();
            let Error::CannotReaffirm(message) = &err else {
                panic!("expected CannotReaffirm, got {err:?}");
            };
            assert!(message.contains(names), "{message}");
            for action in ["archive", "supersede", "re-anchor"] {
                assert!(message.contains(action), "names {action}: {message}");
            }
        }
        // Nothing moved: hashes, observations, audit trail, queue.
        assert_eq!(stored_hash(&store, &id, "src/db.rs"), Some(hash('a')));
        assert_eq!(store.anchor_observations(&ns(), &id).unwrap(), before);
        assert_eq!(oplog_rows(&store), rows_before);
        assert_eq!(queue(&store, &with_evidence()).totals.anchor_changed, 1);

        // Once the missing file is back, both anchors can be reaffirmed.
        let back = rb_types::AnchorObservation::of(
            id.clone(),
            &gone,
            AnchorStatus::Unchanged,
            Some(hash('b')),
            None,
        );
        let restamped = store
            .review_reaffirm(
                &ns(),
                &id,
                &[fresh_db, back],
                &Default::default(),
                "{}",
                chrono::Utc::now(),
            )
            .unwrap();
        assert_eq!(restamped, 1, "only the changed anchor needs a new hash");
        // No state was supplied, so the stored observations claim none.
        for stored in store.anchor_observations(&ns(), &id).unwrap() {
            assert_eq!(stored.state, rb_types::ObservedRepoState::default());
        }
        assert_eq!(stored_hash(&store, &id, "src/db.rs"), Some(hash('d')));
        assert_eq!(stored_hash(&store, &id, "src/gone.rs"), Some(hash('b')));
        assert_eq!(queue(&store, &with_evidence()).totals.anchor_changed, 0);
    }

    #[test]
    fn reaffirm_rejects_a_memory_that_is_gone_foreign_or_no_longer_drifted() {
        use rb_types::AnchorStatus;
        let store = SqliteStore::open_in_memory(8).unwrap();
        let db = hashed("src/db.rs", 'a');
        let id = insert(&store, &ns(), "steady", |m| m.anchors = vec![db.clone()]);
        observe(&store, &id, &db, AnchorStatus::Unchanged, Some('a'));
        let fresh = rb_types::AnchorObservation::of(
            id.clone(),
            &db,
            AnchorStatus::Changed,
            Some(hash('d')),
            None,
        );
        let now = chrono::Utc::now();
        assert!(matches!(
            store.review_reaffirm(
                &ns(),
                &id,
                std::slice::from_ref(&fresh),
                &Default::default(),
                "{}",
                now
            ),
            Err(Error::StalePlan(_))
        ));
        let elsewhere = Namespace::Project("elsewhere".into());
        assert!(matches!(
            store.review_reaffirm(
                &elsewhere,
                &id,
                std::slice::from_ref(&fresh),
                &Default::default(),
                "{}",
                now
            ),
            Err(Error::NotFound(_))
        ));
        store.archive_memory(&id).unwrap();
        assert!(matches!(
            store.review_reaffirm(&ns(), &id, &[fresh], &Default::default(), "{}", now),
            Err(Error::StalePlan(_))
        ));
        assert_eq!(stored_hash(&store, &id, "src/db.rs"), Some(hash('a')));
    }

    /// PR #119 review: an `unchanged` observation that disagrees with the
    /// stored hash is stale (taken against an older baseline) and must not
    /// clear the drift.
    #[test]
    fn reaffirm_refuses_an_unchanged_observation_that_contradicts_the_stored_hash() {
        use rb_types::AnchorStatus;
        let store = SqliteStore::open_in_memory(8).unwrap();
        let db = hashed("src/db.rs", 'a');
        let id = insert(&store, &ns(), "about the db layer", |m| {
            m.anchors = vec![db.clone()];
        });
        observe(&store, &id, &db, AnchorStatus::Changed, Some('c'));
        let before = store.anchor_observations(&ns(), &id).unwrap();

        // "Unchanged" at a hash that is not the stored one.
        let delayed = rb_types::AnchorObservation::of(
            id.clone(),
            &db,
            AnchorStatus::Unchanged,
            Some(hash('f')),
            None,
        );
        let err = store
            .review_reaffirm(
                &ns(),
                &id,
                &[delayed],
                &Default::default(),
                "{}",
                chrono::Utc::now(),
            )
            .unwrap_err();
        assert!(
            matches!(&err, Error::CannotReaffirm(m) if m.contains("out of date")),
            "{err:?}"
        );
        assert_eq!(store.anchor_observations(&ns(), &id).unwrap(), before);
        assert_eq!(queue(&store, &with_evidence()).totals.anchor_changed, 1);

        // The file really is back at the stored hash: accepted, no re-stamp.
        let back = rb_types::AnchorObservation::of(
            id.clone(),
            &db,
            AnchorStatus::Unchanged,
            Some(hash('a')),
            None,
        );
        let restamped = store
            .review_reaffirm(
                &ns(),
                &id,
                &[back],
                &Default::default(),
                "{}",
                chrono::Utc::now(),
            )
            .unwrap();
        assert_eq!(restamped, 0);
        assert_eq!(stored_hash(&store, &id, "src/db.rs"), Some(hash('a')));
        assert_eq!(queue(&store, &with_evidence()).totals.anchor_changed, 0);

        // A ranged anchor may be unchanged at a different file hash (its
        // text survived an edit elsewhere); the store cannot check that and
        // accepts the client's reading.
        let mut ranged = rb_types::MemoryAnchor::parse_file_spec("src/api.rs:2-3").unwrap();
        ranged.file_hash = Some(hash('a'));
        ranged.range_hash = Some(hash('b'));
        let rid = insert(&store, &ns(), "about a range", |m| {
            m.anchors = vec![ranged.clone()];
        });
        observe(&store, &rid, &ranged, AnchorStatus::Changed, Some('c'));
        let survived = rb_types::AnchorObservation::of(
            rid.clone(),
            &ranged,
            AnchorStatus::Unchanged,
            Some(hash('d')),
            Some(hash('e')),
        );
        store
            .review_reaffirm(
                &ns(),
                &rid,
                &[survived],
                &Default::default(),
                "{}",
                chrono::Utc::now(),
            )
            .unwrap();
        assert_eq!(stored_hash(&store, &rid, "src/api.rs"), Some(hash('a')));
    }

    // --- dependency review ---------------------------------------------------

    fn link(store: &SqliteStore, source: &MemoryId, target: &MemoryId, kind: rb_types::LinkType) {
        store
            .add_link(&rb_types::MemoryLink {
                source_id: source.clone(),
                target_id: target.clone(),
                link_type: kind,
                strength: 1.0,
                reason: "test dependency".to_string(),
                created_at: chrono::Utc::now(),
            })
            .unwrap();
    }

    fn plain(store: &SqliteStore, content: &str) -> MemoryId {
        insert(store, &ns(), content, |_| {})
    }

    fn dependency_items(store: &SqliteStore) -> Vec<rb_types::ReviewItem> {
        queue(store, &with_evidence())
            .items
            .into_iter()
            .filter(|item| item.reason == ReviewReason::DependencyChanged)
            .collect()
    }

    /// `(dependent, [(dependency, event)])` for every dependency item.
    fn flagged(
        store: &SqliteStore,
    ) -> Vec<(MemoryId, Vec<(MemoryId, rb_types::DependencyEventKind)>)> {
        dependency_items(store)
            .into_iter()
            .map(|item| {
                (
                    item.members[0].id.clone(),
                    item.dependencies
                        .iter()
                        .map(|d| (d.id.clone(), d.event))
                        .collect(),
                )
            })
            .collect()
    }

    fn purge(store: &SqliteStore, id: &MemoryId) {
        store.conn.execute("UPDATE memories SET created_at=1, importance=2, base_importance=2 WHERE memory_id=?1", [id.to_string()]).unwrap();
        let policy = rb_types::RetentionPolicy {
            enabled: true,
            max_age_days: Some(30),
            ..Default::default()
        };
        let (outcome, effects) = store
            .retention_sweep(
                &ns(),
                &policy,
                rb_types::ForgetMode::Hard,
                chrono::Utc::now(),
            )
            .unwrap();
        assert_eq!(outcome.failure, None);
        assert_eq!(
            effects.committed,
            vec![(id.clone(), store.latest_oplog_seq_for(id).unwrap().unwrap())]
        );
    }

    #[test]
    fn decision_get_is_exact_scoped_and_read_only_even_for_generic_notes() {
        use rb_types::{AnchorStatus, DecisionStatus, HistorySourceStatus, LinkType};
        let store = SqliteStore::open_in_memory(8).unwrap();
        let key = "database/production";
        let keyed = |m: &mut MemoryNote| m.choice_key = Some(key.into());
        let foreign = insert(&store, &Namespace::Global, "global production", keyed);
        insert(&store, &ns(), "production in development", |m| {
            m.choice_key = Some("database/development".into());
        });
        plain(&store, "database/production");
        let old = insert(&store, &ns(), "retired production", keyed);
        store.archive_memory(&old).unwrap();
        let absent = store.decision_get(&ns(), " Database/Production ").unwrap();
        assert_eq!(absent.status, DecisionStatus::Absent);
        assert_eq!(absent.choice_key, key);
        assert!(absent.holder.is_none() && absent.reason.is_none());
        assert!(matches!(
            store.decision_get(&ns(), "?"),
            Err(Error::InvalidArgument(_))
        ));

        let anchor = hashed("not-on-disk.rs", 'a');
        let id = insert(&store, &ns(), "use postgres", |m| {
            keyed(m);
            m.anchors.push(anchor.clone());
            m.context = "needs row locks".into();
            m.human_curated = true;
            m.confidence = 0.75;
        });
        contradict(&store, &foreign, &id);
        link(&store, &id, &foreign, LinkType::Extends);
        store
            .record_feedback(&foreign, rb_types::FeedbackKind::Wrong, None)
            .unwrap();
        let clean = store.decision_get(&ns(), key).unwrap().holder.unwrap();
        assert!(!clean.contested && !clean.dependency_review);
        assert!(clean.observations.is_empty());
        let evidence = plain(&store, "original plan");
        link(&store, &id, &evidence, LinkType::Implements);
        store.archive_memory(&evidence).unwrap();
        contradict(&store, &id, &plain(&store, "use sqlite"));
        observe(&store, &id, &anchor, AnchorStatus::Missing, None);
        let changed = observe(&store, &id, &anchor, AnchorStatus::Changed, Some('b'));
        store.conn.execute_batch("PRAGMA query_only=ON").unwrap();
        let current = store.decision_get(&ns(), "Database/Production").unwrap();
        assert_eq!(current.status, DecisionStatus::Available);
        assert_eq!(current.choice_key, key);
        assert!(current.reason.is_none());
        assert!(!serde_json::to_string(&current)
            .unwrap()
            .contains(&foreign.to_string()));
        let holder = current.holder.unwrap();
        assert_eq!(holder.id, id);
        assert_eq!(holder.choice_key, key);
        assert_eq!(holder.memory_type, MemoryType::Insight);
        assert_eq!(holder.content, "use postgres");
        assert_eq!(holder.context, "needs row locks");
        assert!((holder.confidence - 0.75).abs() < f32::EPSILON);
        assert!(holder.human_curated && holder.contested && holder.dependency_review);
        assert!(holder.origin_user.is_none() && holder.origin_host.is_none());
        assert!(holder.origin_agent.is_none() && holder.origin_source.is_none());
        assert!(holder.origin_channel.is_none() && holder.session_id.is_none());
        assert_eq!(holder.anchors, [anchor]);
        assert_eq!(
            holder.source_status,
            HistorySourceStatus::RecordedUnverified
        );
        assert_eq!(holder.observations.len(), 1);
        let observation = &holder.observations[0];
        assert_eq!(observation.observation, changed);
        assert_eq!(observation.observed_at, 1_800_000_000);
        assert_eq!(observation.state.head_commit.as_deref(), Some("head"));
        assert!(observation.state.worktree_clean);
        let stored = store.get_memory(&id).unwrap().unwrap();
        assert_eq!(holder.trust_class, stored.trust_class);
        assert_eq!(stored.access_count, 0);
        assert!(stored.last_accessed_at.is_none());
    }

    #[test]
    fn decision_get_withholds_ineligible_claims_without_releasing_the_slot() {
        use rb_types::{DecisionStatus, WriteChannel};
        let store = SqliteStore::open_in_memory(8).unwrap();
        for key in ["http", "legacy-http", "unknown", "exhausted", "eligible"] {
            let id = insert(&store, &ns(), "secret claim", |m| {
                m.choice_key = Some(key.into());
                match key {
                    "http" => m.origin_channel = Some(WriteChannel::Http),
                    "legacy-http" => m.origin_source = Some("http".into()),
                    "unknown" => m.legacy_unknown = true,
                    "exhausted" => m.confidence = rb_types::RECALL_CONFIDENCE_FLOOR,
                    _ => m.confidence = rb_types::RECALL_MIN_ELIGIBLE_CONFIDENCE,
                }
            });
            let current = store.decision_get(&ns(), key).unwrap();
            if key == "eligible" {
                assert_eq!(
                    current.holder.unwrap().source_status,
                    rb_types::HistorySourceStatus::Unavailable
                );
            } else {
                assert_eq!(current.status, DecisionStatus::Restricted);
                assert!(current.holder.is_none());
                let reason = current.reason.unwrap();
                assert!(!reason.is_empty() && !reason.contains("secret claim"));
                let mut other = MemoryNote::new(ns(), "replacement".into(), MemoryType::Insight, 5);
                other.choice_key = Some(key.into());
                assert!(
                    matches!(store.insert_memory(&other, None), Err(Error::ChoiceKeyConflict { holder, .. }) if holder == id)
                );
            }
        }
    }

    #[test]
    fn decision_get_pins_holder_and_annotations_across_a_wal_replacement() {
        use rusqlite::trace::{TraceEvent, TraceEventCodes};
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("decisions.db");
        let mut reader = SqliteStore::open(&db, 8).unwrap();
        let mut writer = Some(SqliteStore::open(&db, 8).unwrap());
        let original = insert(&reader, &ns(), "original", |m| {
            m.choice_key = Some("db".into())
        });
        contradict(&reader, &plain(&reader, "contender"), &original);
        let replacement = MemoryNote::new(ns(), "replacement".into(), MemoryType::Insight, 5);
        let old_id = original.clone();
        reader
            .conn
            .trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: TraceEvent<'_>| {
                    if let TraceEvent::Stmt(_, sql) = event {
                        if sql.contains("memory_anchors") || sql.contains("memory_links") {
                            if let Some(writer) = writer.take() {
                                writer
                                    .insert_superseding_memory(&replacement, None, &old_id, false)
                                    .unwrap();
                            }
                        }
                    }
                }),
            )
            .unwrap();
        let before = reader.decision_get(&ns(), "db").unwrap().holder.unwrap();
        assert_eq!(before.id, original);
        assert!(before.contested);
        let after = reader.decision_get(&ns(), "db").unwrap().holder.unwrap();
        assert_eq!(after.content, "replacement");
        assert!(!after.contested);
    }

    #[test]
    fn decision_get_rejects_broken_annotations_instead_of_claiming_clean_evidence() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let anchor = hashed("local.rs", 'a');
        let id = insert(&store, &ns(), "holder", |m| {
            m.choice_key = Some("db".into());
            m.anchors.push(anchor.clone());
        });
        observe(&store, &id, &anchor, rb_types::AnchorStatus::Missing, None);
        plain(&store, "other");
        for fault in [
            "UPDATE memory_anchors SET namespace='global', path='foreign.rs'",
            "UPDATE memory_anchors SET memory_id=(SELECT memory_id FROM memories WHERE content='other')",
            "DROP TABLE anchor_observations",
            "DROP TABLE review_state",
            "DROP TABLE memory_links",
        ] {
            store.conn.execute_batch("SAVEPOINT fault").unwrap();
            store.conn.execute_batch(fault).unwrap();
            assert!(matches!(store.decision_get(&ns(), "db"), Err(Error::Storage(_))), "{fault}");
            store.conn.execute_batch("ROLLBACK TO fault; RELEASE fault").unwrap();
        }
    }

    #[test]
    fn decision_impact_filters_before_paging_and_keeps_each_dependent_whole() {
        use rb_types::{DependencyEventKind, FeedbackKind, LinkType};
        let store = SqliteStore::open_in_memory(8).unwrap();
        let source = plain(&store, "retiring source");
        let next = plain(&store, "successor");
        let foreign = insert(&store, &Namespace::Global, "foreign", |_| {});
        let mut expected = Vec::new();
        for kind in [
            LinkType::Implements,
            LinkType::Extends,
            LinkType::DerivedFrom,
        ] {
            let id = plain(&store, "dependent");
            link(&store, &id, &source, kind);
            expected.push(id);
        }
        let parallel = plain(&store, "parallel links");
        link(&store, &parallel, &source, LinkType::Extends);
        link(&store, &parallel, &source, LinkType::DerivedFrom);
        expected.push(parallel);
        link(
            &store,
            &plain(&store, "indirect"),
            &expected[1],
            LinkType::Extends,
        );
        link(
            &store,
            &plain(&store, "not a dependency"),
            &source,
            LinkType::References,
        );
        link(&store, &foreign, &source, LinkType::Extends);
        let retired = plain(&store, "retired");
        link(&store, &retired, &source, LinkType::Implements);
        store.archive_memory(&retired).unwrap();
        for _ in 0..2 {
            store
                .record_feedback(&source, FeedbackKind::Wrong, None)
                .unwrap();
        }
        let wrong = store.latest_oplog_seq_for(&source).unwrap().unwrap();
        store.supersede(&source, &next).unwrap();
        let superseded = store.latest_oplog_seq_for(&source).unwrap().unwrap();
        store.conn.execute_batch("PRAGMA query_only=ON").unwrap();
        expected.sort_by_key(MemoryId::as_uuid);
        let mut after = None;
        for (i, id) in expected.iter().enumerate() {
            let page = store
                .decision_impact(&ns(), &source, after.as_ref(), 1)
                .unwrap();
            assert_eq!(page.source_id, source);
            assert_eq!(page.items.len(), 1);
            let item = &page.items[0];
            assert_eq!(&item.id, id);
            assert!(!item.snoozed);
            assert_eq!(
                item.events
                    .iter()
                    .map(|e| (e.event, e.seq, e.purged))
                    .collect::<Vec<_>>(),
                [
                    (DependencyEventKind::MarkedWrong, wrong, false),
                    (DependencyEventKind::Superseded, superseded, false),
                ]
            );
            let more = i + 1 < expected.len();
            assert_eq!(page.truncated, more);
            assert_eq!(page.next_after.as_ref(), more.then_some(id));
            after = page.next_after;
        }
        assert_eq!(
            store
                .decision_impact(&ns(), &source, None, expected.len())
                .unwrap()
                .next_after,
            None
        );
        for (scope, id) in [
            (Namespace::Global, &source),
            (ns(), &next),
            (ns(), &MemoryId::new()),
        ] {
            let empty = store.decision_impact(&scope, id, None, 1).unwrap();
            assert!(empty.items.is_empty() && !empty.truncated && empty.next_after.is_none());
        }
        for limit in [0, 501] {
            assert!(matches!(
                store.decision_impact(&ns(), &source, None, limit),
                Err(Error::InvalidArgument(_))
            ));
        }
    }

    #[test]
    fn decision_impact_obeys_link_order_snooze_and_the_exact_review_watermark() {
        use rb_types::{FeedbackKind, LinkType};
        let store = SqliteStore::open_in_memory(8).unwrap();
        let source = plain(&store, "plan");
        let dependent = plain(&store, "summary");
        let read = || {
            store
                .decision_impact(&ns(), &source, None, 50)
                .unwrap()
                .items
        };
        let wrong = || {
            store
                .record_feedback(&source, FeedbackKind::Wrong, None)
                .unwrap()
        };
        wrong();
        link(&store, &dependent, &source, LinkType::DerivedFrom);
        store
            .record_feedback(&source, FeedbackKind::Helpful, None)
            .unwrap();
        assert!(read().is_empty());
        wrong();
        let shown = dependency_items(&store).remove(0);
        let now = chrono::Utc::now();
        store
            .snooze_review_item(&ns(), &shown.key, 1, "{}", now)
            .unwrap();
        let snoozed = read();
        assert_eq!(snoozed[0].id, dependent);
        assert!(snoozed[0].snoozed);
        assert_eq!(Some(snoozed[0].events[0].seq), shown.reviewed_seq());
        assert_eq!(snoozed[0].events[0].at, shown.dependencies[0].at);
        assert!(dependency_items(&store).is_empty());
        store
            .record_review_resolution_up_to(&ns(), &shown.key, "{}", now, shown.reviewed_seq())
            .unwrap();
        assert!(read().is_empty());
        wrong();
        let newer = read();
        assert!(!newer[0].snoozed);
        assert!(newer[0].events[0].seq > snoozed[0].events[0].seq);
        assert_eq!(newer[0].events.len(), 1);
        assert_eq!(read(), newer);
    }

    #[test]
    fn decision_impact_finds_the_hidden_twenty_first_event_under_queue_pressure() {
        use rb_types::LinkType;
        let store = SqliteStore::open_in_memory(8).unwrap();
        for _ in 0..3 {
            contradict(&store, &plain(&store, "unrelated"), &plain(&store, "rival"));
        }
        let id = plain(&store, "busy summary");
        for _ in 0..20 {
            let other = plain(&store, "other source");
            link(&store, &id, &other, LinkType::Extends);
            store.archive_memory(&other).unwrap();
        }
        let source = plain(&store, "requested source");
        link(&store, &id, &source, LinkType::Extends);
        store.archive_memory(&source).unwrap();
        let queue_page = queue(
            &store,
            &ReviewQueueParams {
                limit: 3,
                ..with_evidence()
            },
        );
        assert!(queue_page
            .items
            .iter()
            .all(|item| item.reason == ReviewReason::Contradiction));
        let shown = dependency_items(&store).remove(0);
        assert_eq!(shown.more_dependencies, 1);
        assert!(shown.dependencies.iter().all(|e| e.id != source));
        let page = store.decision_impact(&ns(), &source, None, 1).unwrap();
        assert_eq!(page.items[0].id, id);
        assert_eq!(
            page.items[0].events[0].event,
            rb_types::DependencyEventKind::Archived
        );
        assert!(!page.items[0].events[0].purged);
        assert!(!page.truncated);
        store
            .record_review_resolution_up_to(
                &ns(),
                &shown.key,
                "{}",
                chrono::Utc::now(),
                shown.reviewed_seq(),
            )
            .unwrap();
        assert_eq!(
            store.decision_impact(&ns(), &source, None, 1).unwrap(),
            page
        );
    }

    #[test]
    fn decision_impact_purge_respects_live_scope_snooze_and_resolution() {
        use rb_types::LinkType;
        let store = SqliteStore::open_in_memory(8).unwrap();
        let source = plain(&store, "forgotten secret");
        let dependent = plain(&store, "private summary");
        link(&store, &dependent, &source, LinkType::Extends);
        link(&store, &dependent, &source, LinkType::Implements);
        let foreign = insert(&store, &Namespace::Global, "global summary", |_| {});
        link(&store, &foreign, &source, LinkType::DerivedFrom);
        purge(&store, &source);
        let item = dependency_items(&store).remove(0);
        let now = chrono::Utc::now();
        let renamed = Namespace::Project("renamed".into());
        store.rename_namespace(&ns(), &renamed, false).unwrap();
        store
            .snooze_review_item(&renamed, &item.key, 1, "{}", now)
            .unwrap();
        for scope in [ns(), Namespace::Global] {
            assert!(store
                .decision_impact(&scope, &source, None, 1)
                .unwrap()
                .items
                .is_empty());
        }
        let page = store.decision_impact(&renamed, &source, None, 1).unwrap();
        let json = serde_json::to_string(&page).unwrap();
        assert!(!json.contains("forgotten secret") && !json.contains("private summary"));
        assert!(!page.truncated && page.items[0].snoozed);
        assert_eq!(page.items[0].id, dependent);
        assert_eq!(page.items[0].events.len(), 1);
        let event = &page.items[0].events[0];
        assert!(event.purged);
        assert_eq!(event.event, rb_types::DependencyEventKind::Archived);
        assert_eq!(Some(event.seq), item.reviewed_seq());
        assert_eq!(event.at, item.dependencies[0].at);
        // Scoped markers, not surviving oplog rows, drive review after hard purge.
        store
            .conn
            .execute("DELETE FROM memory_oplog WHERE op='purge'", [])
            .unwrap();
        assert_eq!(
            store.decision_impact(&renamed, &source, None, 1).unwrap(),
            page
        );
        store
            .record_review_resolution_up_to(&renamed, &item.key, "{}", now, item.reviewed_seq())
            .unwrap();
        assert!(store
            .decision_impact(&renamed, &source, None, 1)
            .unwrap()
            .items
            .is_empty());
    }

    #[test]
    fn decision_impact_plan_under_fanout_and_unrelated_pressure() {
        use rb_types::LinkType;
        use rusqlite::trace::{TraceEvent, TraceEventCodes};
        use std::sync::{Arc, Mutex};
        let mut store = SqliteStore::open_in_memory(8).unwrap();
        let source = insert(&store, &ns(), "requested", |m| {
            m.choice_key = Some("db".into())
        });
        let other = plain(&store, "noise");
        for _ in 0..256 {
            link(
                &store,
                &plain(&store, "direct"),
                &source,
                LinkType::DerivedFrom,
            );
            link(
                &store,
                &plain(&store, "unrelated"),
                &other,
                LinkType::Implements,
            );
        }
        let captured = Arc::new(Mutex::new(String::new()));
        let holder_query = captured.clone();
        store
            .conn
            .trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: TraceEvent<'_>| {
                    if let TraceEvent::Stmt(stmt, sql) = event {
                        if sql.contains("choice_key") {
                            *holder_query.lock().unwrap() = stmt.expanded_sql().unwrap();
                        }
                    }
                }),
            )
            .unwrap();
        assert_eq!(
            store.decision_get(&ns(), "db").unwrap().holder.unwrap().id,
            source
        );
        let query = captured.lock().unwrap().clone();
        let plan: String = store
            .conn
            .query_row(&format!("EXPLAIN QUERY PLAN {query}"), [], |r| r.get(3))
            .unwrap();
        eprintln!("holder: {plan}");
        assert!(plan.contains("SEARCH") && plan.contains("namespace=? AND choice_key=?"));
        store.archive_memory(&other).unwrap();
        store.archive_memory(&source).unwrap();
        let sql = super::super::decisions::impact_sql();
        let plan = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .raw_query()
            .mapped(|r| r.get::<_, String>(3))
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        eprintln!("impact: {plan:?}");
        assert!(plan
            .iter()
            .any(|step| step.contains("SEARCH l USING") && step.contains("target_id=?")));
        assert!(!plan
            .iter()
            .any(|step| step.starts_with("SCAN memory_oplog") || step.starts_with("SCAN l ")));
        for purged in [false, true] {
            if purged {
                purge(&store, &other);
                purge(&store, &source);
            }
            let start = std::time::Instant::now();
            let page = store.decision_impact(&ns(), &source, None, 50).unwrap();
            eprintln!(
                "impact fanout=256 unrelated=256 purged={purged} page=50 elapsed={:?}",
                start.elapsed()
            );
            assert_eq!(page.items.len(), 50);
            assert!(page.truncated && page.next_after.as_ref() == Some(&page.items[49].id));
            assert!(page
                .items
                .iter()
                .all(|item| item.events[0].purged == purged));
        }
    }

    #[test]
    fn purged_dependency_is_content_free_and_one_hop_only() {
        use rb_types::{DependencyEventKind, LinkType};
        for archived in [false, true] {
            let store = SqliteStore::open_in_memory(8).unwrap();
            let a = plain(&store, "vanishing source");
            let b = plain(&store, "retained text");
            let c = plain(&store, "second hop");
            let archived_b = plain(&store, "retired dependent");
            let foreign = insert(
                &store,
                &Namespace::Project("elsewhere".into()),
                "foreign",
                |_| {},
            );
            let reference = plain(&store, "not dependent");
            for kind in [
                LinkType::Extends,
                LinkType::Implements,
                LinkType::DerivedFrom,
            ] {
                link(&store, &b, &a, kind);
            }
            link(&store, &c, &b, LinkType::DerivedFrom);
            link(&store, &archived_b, &a, LinkType::Implements);
            link(&store, &foreign, &a, LinkType::Extends);
            link(&store, &reference, &a, LinkType::References);
            store.archive_memory(&archived_b).unwrap();
            if archived {
                store.archive_memory(&a).unwrap();
                let shown = dependency_items(&store).remove(0);
                store
                    .record_review_resolution_up_to(
                        &ns(),
                        &shown.key,
                        "{}",
                        chrono::Utc::now(),
                        shown.reviewed_seq(),
                    )
                    .unwrap();
                assert!(dependency_items(&store).is_empty());
            }
            purge(&store, &a);
            assert_eq!(
                flagged(&store),
                vec![(b.clone(), vec![(a.clone(), DependencyEventKind::Archived)])]
            );
            let event = dependency_items(&store).remove(0).dependencies.remove(0);
            assert!(event.summary.is_empty());
            assert!(event.purged);
            assert_eq!(event.seq, store.latest_oplog_seq_for(&a).unwrap().unwrap());
            assert_eq!(
                store.get_memory(&b).unwrap().unwrap().content,
                "retained text"
            );
            assert!(store
                .pending_dependency_reviews(&Namespace::Project("elsewhere".into()), &[foreign])
                .unwrap()
                .is_empty());
            purge(&store, &b);
            assert_eq!(
                flagged(&store),
                vec![(c, vec![(b.clone(), DependencyEventKind::Archived)])]
            );
            let remaining: i64 = store
                .conn
                .query_row(
                    "SELECT count(*) FROM purged_dependencies WHERE dependent_id=?1",
                    [b.to_string()],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(remaining, 0);
        }
    }
    #[test]
    fn recall_revision_purged_dependency_and_resolution() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let source = plain(&store, "retired source");
        let dependent = plain(&store, "still active");
        link(&store, &dependent, &source, rb_types::LinkType::DerivedFrom);
        let before = store.recall_revision().unwrap();
        purge(&store, &source);
        let after = store.recall_revision().unwrap();
        assert!(after > before);
        let shown = dependency_items(&store).remove(0);
        assert_eq!(shown.members[0].id, dependent);
        store
            .record_review_resolution_up_to(
                &ns(),
                &shown.key,
                "{}",
                chrono::Utc::now(),
                shown.reviewed_seq(),
            )
            .unwrap();
        assert!(dependency_items(&store).is_empty());
        assert!(store.recall_revision().unwrap() > after);
    }

    #[test]
    fn purged_dependency_rename_rejects_stale_keep_and_snooze_without_logging() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let source = plain(&store, "source");
        let dependent = plain(&store, "dependent");
        link(&store, &dependent, &source, rb_types::LinkType::DerivedFrom);
        purge(&store, &source);
        let item = dependency_items(&store).remove(0);
        let now = chrono::Utc::now();
        let renamed = Namespace::Project("new".into());
        store.rename_namespace(&ns(), &renamed, false).unwrap();
        store
            .snooze_review_item(&renamed, &item.key, 1, "{}", now)
            .unwrap();
        let before = store.last_oplog_seq().unwrap();
        assert!(matches!(
            store.record_review_resolution_up_to(&ns(), &item.key, "{}", now, item.reviewed_seq()),
            Err(Error::StalePlan(_))
        ));
        assert!(matches!(
            store.snooze_review_item(&ns(), &item.key, 2, "{}", now),
            Err(Error::StalePlan(_))
        ));
        assert_eq!(store.last_oplog_seq().unwrap(), before);
        assert_eq!(
            store
                .review_queue(&renamed, &with_evidence(), now)
                .unwrap()
                .totals
                .dependency_changed,
            0
        );
        assert!(store
            .pending_dependency_reviews(&renamed, std::slice::from_ref(&dependent))
            .unwrap()
            .contains(&dependent));
    }

    #[test]
    fn purged_dependency_rename_ignores_a_stranded_old_scope_watermark() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let source = plain(&store, "source");
        let dependent = plain(&store, "dependent");
        link(&store, &dependent, &source, rb_types::LinkType::DerivedFrom);
        purge(&store, &source);
        let item = dependency_items(&store).remove(0);
        let now = chrono::Utc::now();
        store
            .record_review_resolution_up_to(&ns(), &item.key, "{}", now, item.reviewed_seq())
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE review_state SET namespace='global' WHERE item_key=?1",
                [&item.key],
            )
            .unwrap();
        assert_eq!(dependency_items(&store), std::slice::from_ref(&item));
        store
            .snooze_review_item(&ns(), &item.key, 1, "{}", now)
            .unwrap();
        assert!(store
            .pending_dependency_reviews(&ns(), std::slice::from_ref(&dependent))
            .unwrap()
            .contains(&dependent));
    }

    #[test]
    fn purged_dependency_snooze_blocks_even_explicit_merge_until_keep() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snoozed.db");
        let store = SqliteStore::open(&path, 8).unwrap();
        let a = plain(&store, "source");
        let b = insert_vec(&store, &ns(), "same text", v_unit());
        let twin = insert_vec(&store, &ns(), "same text", v_unit());
        link(&store, &b, &a, rb_types::LinkType::Implements);
        store.archive_memory(&a).unwrap();
        let old = dependency_items(&store).remove(0);
        purge(&store, &a);
        let now = chrono::Utc::now();
        store
            .record_review_resolution_up_to(&ns(), &old.key, "{}", now, old.reviewed_seq())
            .unwrap();
        let shown = dependency_items(&store).remove(0);
        assert!(shown.dependencies[0].purged);
        store
            .snooze_review_item(&ns(), &shown.key, 1, "{}", now)
            .unwrap();
        drop(store);
        let store = SqliteStore::open(&path, 8).unwrap();
        assert!(dependency_items(&store).is_empty());
        assert!(store.pair_has_pending_evidence(&ns(), &b, &twin).unwrap());
        let merged = combined_note(&ns(), "kept");
        let merge = |explicit| {
            let first = store.get_memory(&twin).unwrap().unwrap();
            let second = store.get_memory(&b).unwrap().unwrap();
            store.review_merge(
                &ns(),
                &first,
                &second,
                0.95,
                &merged,
                Some(&v_unit()),
                "{}",
                explicit,
                now,
            )
        };
        let before = store.last_oplog_seq().unwrap();
        assert!(merge(false).is_err());
        assert!(
            matches!(merge(true), Err(Error::StalePlan(message)) if message.contains("purged"))
        );
        assert_eq!(store.last_oplog_seq().unwrap(), before);
        assert!(store.get_memory(&merged.id).unwrap().is_none());
        store
            .record_review_resolution_up_to(&ns(), &shown.key, "{}", now, shown.reviewed_seq())
            .unwrap();
        assert!(!store.pair_has_pending_evidence(&ns(), &b, &twin).unwrap());
        merge(true).unwrap();
        assert_eq!(
            store.get_memory(&b).unwrap().unwrap().superseded_by,
            Some(merged.id)
        );
    }

    #[test]
    fn purged_dependency_recovery_preserves_review_cutoffs_and_rejects_missing_markers() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("source.db");
        let source = SqliteStore::open_with_model(&path, 8, "test").unwrap();
        let a = plain(&source, "disappearing source");
        let kept = plain(&source, "reviewed");
        let pending = plain(&source, "pending");
        for id in [&kept, &pending] {
            link(&source, id, &a, rb_types::LinkType::Extends);
        }
        purge(&source, &a);
        let shown = dependency_items(&source)
            .into_iter()
            .find(|item| item.members[0].id == kept)
            .unwrap();
        source
            .record_review_resolution_up_to(
                &ns(),
                &shown.key,
                "{}",
                chrono::Utc::now(),
                shown.reviewed_seq(),
            )
            .unwrap();
        let snapshot = |stage: &str| {
            let mut bytes = Vec::new();
            crate::SnapshotReader::open(&path)?.write_recovery(&ns(), &mut bytes)?;
            crate::RecoverySnapshot::read(bytes.as_slice(), &ns(), &tmp.path().join(stage))
        };
        let valid = snapshot("stage").unwrap();
        for name in ["empty", "populated"] {
            let dest = tmp.path().join(name);
            if name == "populated" {
                let target = SqliteStore::open_with_model(&dest, 8, "test").unwrap();
                plain(&target, "local");
            }
            assert_eq!(valid.install(&dest, &ns(), false).unwrap(), (2, 0));
            assert_eq!(valid.install(&dest, &ns(), false).unwrap(), (0, 2));
            let target = SqliteStore::open_with_model(&dest, 8, "test").unwrap();
            let items = dependency_items(&target);
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].members[0].id, pending);
            assert_eq!(items[0].dependencies[0].id, a);
            assert!(items[0].dependencies[0].purged);
            assert!(target.get_memory(&a).unwrap().is_none());
            target
                .conn
                .execute("UPDATE memory_oplog SET at=at+1 WHERE op='purge'", [])
                .unwrap();
            let before = target.last_oplog_seq().unwrap();
            assert!(valid.install(&dest, &ns(), false).is_err());
            assert_eq!(target.last_oplog_seq().unwrap(), before);
        }
        source
            .conn
            .execute("DELETE FROM memory_oplog WHERE op='purge'", [])
            .unwrap();
        assert!(snapshot("missing").is_err());
    }

    #[test]
    fn purged_dependency_mixed_pages_survive_rename_and_since() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let b = plain(&store, "retained");
        let mut sources = Vec::new();
        for i in 0..22 {
            let a = plain(&store, &format!("source {i}"));
            link(&store, &b, &a, rb_types::LinkType::DerivedFrom);
            if i % 2 == 1 {
                purge(&store, &a);
            } else {
                store.archive_memory(&a).unwrap();
            }
            sources.push(a);
        }
        let renamed = Namespace::Project("renamed".into());
        store.rename_namespace(&ns(), &renamed, false).unwrap();
        let now = chrono::Utc::now();
        let cursor = store.latest_oplog_seq_for(&sources[21]).unwrap().unwrap();
        let list = |since| {
            store
                .review_queue(
                    &renamed,
                    &ReviewQueueParams {
                        since: Some(since),
                        ..with_evidence()
                    },
                    now,
                )
                .unwrap()
                .items
                .into_iter()
                .find(|item| item.reason == ReviewReason::DependencyChanged)
        };
        assert!(list(cursor).is_none());
        for (page, more) in [(0..20, 2), (20..22, 0)] {
            let item = list(cursor - 1).unwrap();
            assert_eq!(item.more_dependencies, more);
            assert_eq!(item.dependencies.len(), page.len());
            for (event, i) in item.dependencies.iter().zip(page) {
                assert_eq!(event.id, sources[i]);
                assert_eq!(event.purged, i % 2 == 1);
            }
            store
                .record_review_resolution_up_to(&renamed, &item.key, "{}", now, item.reviewed_seq())
                .unwrap();
        }
        assert!(list(0).is_none());
        assert!(store
            .pending_dependency_reviews(&renamed, &[b])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn each_trigger_flags_the_dependent_for_each_dependency_link_type() {
        use rb_types::{DependencyEventKind, FeedbackKind, LinkType};
        let store = SqliteStore::open_in_memory(8).unwrap();
        // One dependent per (link type, trigger) so the items are independent.
        let mut expected = Vec::new();
        for kind in [
            LinkType::Extends,
            LinkType::Implements,
            LinkType::DerivedFrom,
        ] {
            for event in [
                DependencyEventKind::Superseded,
                DependencyEventKind::Archived,
                DependencyEventKind::MarkedWrong,
            ] {
                let dependency = plain(&store, &format!("dependency {kind:?} {event:?}"));
                let dependent = plain(&store, &format!("dependent {kind:?} {event:?}"));
                link(&store, &dependent, &dependency, kind);
                match event {
                    DependencyEventKind::Superseded => {
                        let replacement = plain(&store, &format!("replacement {kind:?}"));
                        store.supersede(&dependency, &replacement).unwrap();
                    }
                    DependencyEventKind::Archived => store.archive_memory(&dependency).unwrap(),
                    DependencyEventKind::MarkedWrong => {
                        store
                            .record_feedback(&dependency, FeedbackKind::Wrong, None)
                            .unwrap();
                    }
                }
                expected.push((dependent, vec![(dependency, event)]));
            }
        }
        let mut got = flagged(&store);
        let by_id = |entry: &(MemoryId, Vec<_>)| entry.0.to_string();
        got.sort_by_key(by_id);
        expected.sort_by_key(by_id);
        assert_eq!(got, expected);
        let plan = queue(&store, &with_evidence());
        assert_eq!(plan.totals.dependency_changed, 9);
        let item = dependency_items(&store).remove(0);
        assert_eq!(
            item.key,
            review_item_key(
                ReviewReason::DependencyChanged,
                std::slice::from_ref(&item.members[0].id)
            )
        );
        assert!(
            item.dependencies[0].summary.starts_with("dependency "),
            "the item carries the dependency's summary: {item:?}"
        );

        // The queue a policy pass works on has none of it.
        let for_policy = queue(&store, &params());
        assert!(for_policy
            .items
            .iter()
            .all(|item| item.reason != ReviewReason::DependencyChanged));
        assert_eq!(for_policy.totals.dependency_changed, 0);
    }

    #[test]
    fn non_dependency_links_and_other_feedback_do_not_flag() {
        use rb_types::{FeedbackKind, LinkType};
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = plain(&store, "a decision that gets retired");
        let replacement = plain(&store, "its replacement");
        // references and contradicts links are not dependencies.
        let refers = plain(&store, "merely references it");
        let disputes = plain(&store, "disputes it");
        link(&store, &refers, &a, LinkType::References);
        link(&store, &disputes, &a, LinkType::Contradicts);
        // A dependency link in the other direction does not make `a`'s
        // retirement the dependency's problem.
        let upstream = plain(&store, "what a itself builds on");
        link(&store, &a, &upstream, LinkType::Extends);
        // An archived dependent is not reviewed.
        let archived = plain(&store, "an archived dependent");
        link(&store, &archived, &a, LinkType::Extends);
        store.archive_memory(&archived).unwrap();
        // A dependency in another namespace is out of scope.
        let foreign = insert(
            &store,
            &Namespace::Project("elsewhere".into()),
            "foreign dependency",
            |_| {},
        );
        let crosses = plain(&store, "depends across namespaces");
        link(&store, &crosses, &foreign, LinkType::Extends);
        store.archive_memory(&foreign).unwrap();
        // helpful and stale feedback are not triggers.
        let praised = plain(&store, "a well-liked decision");
        let fan = plain(&store, "builds on the well-liked decision");
        link(&store, &fan, &praised, LinkType::Extends);
        store
            .record_feedback(&praised, FeedbackKind::Helpful, None)
            .unwrap();
        store
            .record_feedback(&praised, FeedbackKind::Stale, None)
            .unwrap();

        store.supersede(&a, &replacement).unwrap();
        assert_eq!(flagged(&store), vec![]);
        assert!(store
            .pending_dependency_reviews(
                &ns(),
                &[refers, disputes, upstream, archived, crosses, fan]
            )
            .unwrap()
            .is_empty());
    }

    #[test]
    fn a_flag_advances_one_hop_per_trigger() {
        use rb_types::{DependencyEventKind, LinkType};
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = plain(&store, "the root decision");
        let a2 = plain(&store, "the root decision, revised");
        let b = plain(&store, "built on the root");
        let c = plain(&store, "built on b");
        link(&store, &b, &a, LinkType::Extends);
        link(&store, &c, &b, LinkType::DerivedFrom);

        store.supersede(&a, &a2).unwrap();
        assert_eq!(
            flagged(&store),
            vec![(
                b.clone(),
                vec![(a.clone(), DependencyEventKind::Superseded)]
            )],
            "only the direct dependent is flagged; the flag does not cascade to c"
        );

        // The reviewer retires b: now c is flagged, naming b.
        store.archive_memory(&b).unwrap();
        assert_eq!(
            flagged(&store),
            vec![(c, vec![(b, DependencyEventKind::Archived)])]
        );
    }

    #[test]
    fn keep_clears_the_event_and_a_later_event_flags_again() {
        use rb_types::{DependencyEventKind, FeedbackKind, LinkType};
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = plain(&store, "first dependency");
        let a2 = plain(&store, "first dependency, revised");
        let d = plain(&store, "second dependency");
        let b = plain(&store, "depends on both");
        link(&store, &b, &a, LinkType::Extends);
        link(&store, &b, &d, LinkType::Implements);
        store.supersede(&a, &a2).unwrap();
        let item = dependency_items(&store).remove(0);
        assert_eq!(item.members[0].id, b);

        // Snoozing hides the item without reviewing it: it is still pending
        // for recall, and it returns when the snooze ends.
        let now = chrono::Utc::now();
        store
            .snooze_review_item(&ns(), &item.key, 7, "{}", now)
            .unwrap();
        assert_eq!(flagged(&store), vec![]);
        assert!(store
            .pending_dependency_reviews(&ns(), std::slice::from_ref(&b))
            .unwrap()
            .contains(&b));
        let after_snooze = now + chrono::Duration::days(8);
        let plan = store
            .review_queue(&ns(), &with_evidence(), after_snooze)
            .unwrap();
        assert_eq!(plan.totals.dependency_changed, 1);

        // Keep records the review: gone now and on every later sweep.
        store
            .record_review_resolution(&ns(), &item.key, r#"{"action":"keep"}"#, now)
            .unwrap();
        assert_eq!(flagged(&store), vec![]);
        let later = store
            .review_queue(&ns(), &with_evidence(), after_snooze)
            .unwrap();
        assert_eq!(later.totals.dependency_changed, 0);
        assert!(store
            .pending_dependency_reviews(&ns(), std::slice::from_ref(&b))
            .unwrap()
            .is_empty());

        // A later event on the OTHER dependency lists b again, naming only it.
        store
            .record_feedback(&d, FeedbackKind::Wrong, None)
            .unwrap();
        assert_eq!(
            flagged(&store),
            vec![(
                b.clone(),
                vec![(d.clone(), DependencyEventKind::MarkedWrong)]
            )]
        );
        // Repeated wrong feedback stays one line.
        store
            .record_feedback(&d, FeedbackKind::Wrong, None)
            .unwrap();
        assert_eq!(flagged(&store)[0].1.len(), 1);
    }

    /// PR #120 review: "before the link existed" is decided by commit order,
    /// not by timestamps, which are whole seconds and equal here.
    #[test]
    fn link_and_event_order_is_decided_by_sequence_within_one_second() {
        use rb_types::{DependencyEventKind, LinkType};
        let store = SqliteStore::open_in_memory(8).unwrap();
        // Marked wrong first, linked after, same second: written knowing
        // it. (Not archived first: the store refuses a `derived_from` edge
        // to an archived memory.)
        let old = plain(&store, "a decision marked wrong a moment ago");
        let knowing = plain(&store, "written knowingly building on it");
        store
            .record_feedback(&old, rb_types::FeedbackKind::Wrong, None)
            .unwrap();
        link(&store, &knowing, &old, LinkType::DerivedFrom);
        // Linked first, retired after, same second: a real event.
        let current = plain(&store, "a decision still in force");
        let surprised = plain(&store, "built on the decision in force");
        link(&store, &surprised, &current, LinkType::DerivedFrom);
        store.archive_memory(&current).unwrap();
        let same_second: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(DISTINCT at) FROM memory_oplog WHERE op IN ('archive', 'link')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(same_second <= 2, "the fixture is meant to share timestamps");

        assert_eq!(
            flagged(&store),
            vec![(surprised, vec![(current, DependencyEventKind::Archived)])]
        );
        assert!(store
            .pending_dependency_reviews(&ns(), std::slice::from_ref(&knowing))
            .unwrap()
            .is_empty());

        // Archived after the link: flags, even though the mark before the
        // link did not, and only the later event is listed.
        store.archive_memory(&old).unwrap();
        assert!(flagged(&store)
            .iter()
            .any(|(dependent, events)| *dependent == knowing
                && events == &vec![(old.clone(), DependencyEventKind::Archived)]));
    }

    /// An edge with no `link` oplog row (as on a merged memory, whose edges
    /// are copied) falls back to comparing timestamps.
    #[test]
    fn an_edge_without_a_link_row_falls_back_to_timestamps() {
        use rb_types::LinkType;
        let store = SqliteStore::open_in_memory(8).unwrap();
        let old = plain(&store, "retired long ago");
        let b = plain(&store, "linked later");
        store.archive_memory(&old).unwrap();
        store
            .conn
            .execute(
                "UPDATE memory_oplog SET at = at - 3600 WHERE memory_id = ?1",
                [old.to_string()],
            )
            .unwrap();
        link(&store, &b, &old, LinkType::Extends);
        store
            .conn
            .execute("DELETE FROM memory_oplog WHERE op = 'link'", [])
            .unwrap();
        assert_eq!(flagged(&store), vec![]);
        // Bring the retirement forward past the link: now it counts.
        store
            .conn
            .execute(
                "UPDATE memory_oplog SET at = at + 7200 WHERE memory_id = ?1",
                [old.to_string()],
            )
            .unwrap();
        assert_eq!(flagged(&store).len(), 1);
    }

    /// PR #120 review: keep acknowledges the events the reviewer was shown,
    /// not one that arrived while they were deciding.
    #[test]
    fn keep_acknowledges_only_the_events_that_were_listed() {
        use rb_types::{DependencyEventKind, FeedbackKind, LinkType};
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = plain(&store, "first dependency");
        let d = plain(&store, "second dependency");
        let b = plain(&store, "depends on both");
        link(&store, &b, &a, LinkType::Extends);
        link(&store, &b, &d, LinkType::Extends);
        store.archive_memory(&a).unwrap();

        // The reviewer is shown a's retirement...
        let shown = dependency_items(&store).remove(0);
        assert_eq!(shown.dependencies.len(), 1);
        let reviewed = shown.reviewed_seq();
        assert!(reviewed.is_some());
        // ...and d is marked wrong before they answer.
        store
            .record_feedback(&d, FeedbackKind::Wrong, None)
            .unwrap();

        let now = chrono::Utc::now();
        store
            .record_review_resolution_up_to(&ns(), &shown.key, "{}", now, reviewed)
            .unwrap();
        assert_eq!(
            flagged(&store),
            vec![(
                b.clone(),
                vec![(d.clone(), DependencyEventKind::MarkedWrong)]
            )],
            "the unseen event is still pending, and only it"
        );
        assert!(store
            .pending_dependency_reviews(&ns(), std::slice::from_ref(&b))
            .unwrap()
            .contains(&b));

        // An older watermark cannot undo what was already acknowledged.
        store
            .record_review_resolution_up_to(&ns(), &shown.key, "{}", now, Some(1))
            .unwrap();
        assert_eq!(flagged(&store)[0].1.len(), 1);

        // Resolving the re-listed item clears it.
        let again = dependency_items(&store).remove(0);
        store
            .record_review_resolution_up_to(&ns(), &again.key, "{}", now, again.reviewed_seq())
            .unwrap();
        assert_eq!(flagged(&store), vec![]);
        // With no watermark, everything recorded so far is acknowledged.
        store
            .record_feedback(&d, FeedbackKind::Wrong, None)
            .unwrap();
        assert_eq!(flagged(&store).len(), 1);
        store
            .record_review_resolution(&ns(), &again.key, "{}", now)
            .unwrap();
        assert_eq!(flagged(&store), vec![]);
    }

    /// PR #120 review: one item lists a bounded number of events, counts the
    /// rest, and shows them once the listed ones are resolved.
    #[test]
    fn an_item_lists_a_bounded_number_of_events_and_counts_the_rest() {
        use rb_types::{LinkType, REVIEW_MAX_DEPENDENCY_EVENTS};
        let store = SqliteStore::open_in_memory(8).unwrap();
        let dependent = plain(&store, "a summary that read many memories");
        let total = REVIEW_MAX_DEPENDENCY_EVENTS + 5;
        let mut retired = Vec::new();
        for i in 0..total {
            let dependency = plain(&store, &format!("source memory {i}"));
            link(&store, &dependent, &dependency, LinkType::DerivedFrom);
            retired.push(dependency);
        }
        for dependency in &retired {
            store.archive_memory(dependency).unwrap();
        }
        let first = dependency_items(&store).remove(0);
        assert_eq!(first.dependencies.len(), REVIEW_MAX_DEPENDENCY_EVENTS);
        assert_eq!(first.more_dependencies, 5);
        // Oldest events first.
        let listed: Vec<MemoryId> = first.dependencies.iter().map(|d| d.id.clone()).collect();
        assert_eq!(listed, retired[..REVIEW_MAX_DEPENDENCY_EVENTS]);

        store
            .record_review_resolution_up_to(
                &ns(),
                &first.key,
                "{}",
                chrono::Utc::now(),
                first.reviewed_seq(),
            )
            .unwrap();
        let rest = dependency_items(&store).remove(0);
        let listed: Vec<MemoryId> = rest.dependencies.iter().map(|d| d.id.clone()).collect();
        assert_eq!(listed, retired[REVIEW_MAX_DEPENDENCY_EVENTS..]);
        assert_eq!(rest.more_dependencies, 0);
    }

    /// Task 4.2 at the store: `derived_from` edges are never walked, so they
    /// cannot enter the graph-proximity channel directly or as a bridge.
    #[test]
    fn derived_from_links_are_invisible_to_the_graph_walk() {
        use rb_types::LinkType;
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = plain(&store, "a");
        let b = plain(&store, "b");
        let c = plain(&store, "c");
        let summary = plain(&store, "a session summary");
        link(&store, &a, &b, LinkType::Extends);
        link(&store, &b, &c, LinkType::References);
        let before = store.graph_neighbors(&a, 3).unwrap();

        link(&store, &summary, &a, LinkType::DerivedFrom);
        link(&store, &a, &summary, LinkType::DerivedFrom);
        link(&store, &c, &summary, LinkType::DerivedFrom);
        assert_eq!(store.graph_neighbors(&a, 3).unwrap(), before);
        assert!(store.graph_neighbors(&summary, 3).unwrap().is_empty());
        // The links are stored and readable all the same.
        let links = store.get_memory(&summary).unwrap().unwrap().links;
        assert!(links
            .iter()
            .any(|l| l.link_type == LinkType::DerivedFrom && l.target_id == a));
    }

    /// PR #120 review: `--since` selects which items are listed, never which
    /// of an item's events. An older pending event left out of the listing
    /// would be acknowledged, unseen, by the watermark of a newer one.
    #[test]
    fn since_selects_items_but_an_item_always_shows_all_its_pending_events() {
        use rb_types::{DependencyEventKind, FeedbackKind, LinkType};
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = plain(&store, "first dependency");
        let d = plain(&store, "second dependency");
        let b = plain(&store, "depends on both");
        let quiet_dependency = plain(&store, "retired before the cursor");
        let quiet = plain(&store, "nothing new since the cursor");
        link(&store, &b, &a, LinkType::Extends);
        link(&store, &b, &d, LinkType::Extends);
        link(&store, &quiet, &quiet_dependency, LinkType::Extends);
        store.archive_memory(&a).unwrap();
        store.archive_memory(&quiet_dependency).unwrap();
        let cursor: i64 = store
            .conn
            .query_row("SELECT MAX(seq) FROM memory_oplog", [], |r| r.get(0))
            .unwrap();
        store
            .record_feedback(&d, FeedbackKind::Wrong, None)
            .unwrap();

        let since = ReviewQueueParams {
            since: Some(u64::try_from(cursor).unwrap()),
            ..with_evidence()
        };
        let items: Vec<_> = queue(&store, &since)
            .items
            .into_iter()
            .filter(|item| item.reason == ReviewReason::DependencyChanged)
            .collect();
        // Only the memory with something new since the cursor is listed...
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].members[0].id, b);
        // ...with BOTH of its pending events, the older one included.
        let events: Vec<_> = items[0]
            .dependencies
            .iter()
            .map(|e| (e.id.clone(), e.event))
            .collect();
        assert_eq!(
            events,
            vec![
                (a, DependencyEventKind::Archived),
                (d, DependencyEventKind::MarkedWrong)
            ]
        );
        // So keeping it as listed leaves nothing of b's unseen behind, and
        // the other memory is still pending for an unrestricted review.
        store
            .record_review_resolution_up_to(
                &ns(),
                &items[0].key,
                "{}",
                chrono::Utc::now(),
                items[0].reviewed_seq(),
            )
            .unwrap();
        let rest = flagged(&store);
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].0, quiet);
    }

    #[test]
    fn a_dependency_summary_is_bounded_on_the_item() {
        use rb_types::{LinkType, REVIEW_DEPENDENCY_SUMMARY_CHARS};
        let store = SqliteStore::open_in_memory(8).unwrap();
        let long = "\u{1F9E0}".repeat(REVIEW_DEPENDENCY_SUMMARY_CHARS * 3);
        let dependency = plain(&store, &long);
        let dependent = plain(&store, "depends on a memory with a very long summary");
        link(&store, &dependent, &dependency, LinkType::Extends);
        store.archive_memory(&dependency).unwrap();
        let item = dependency_items(&store).remove(0);
        assert_eq!(
            item.dependencies[0].summary.chars().count(),
            REVIEW_DEPENDENCY_SUMMARY_CHARS
        );
        assert_eq!(item.dependencies[0].id, dependency);
    }

    /// The queue reads inside one snapshot, and still works for a caller
    /// that is already inside a transaction.
    #[test]
    fn the_queue_reads_in_one_snapshot_and_nests_in_a_callers_transaction() {
        use rb_types::LinkType;
        let store = SqliteStore::open_in_memory(8).unwrap();
        let dependency = plain(&store, "a dependency");
        let dependent = plain(&store, "its dependent");
        link(&store, &dependent, &dependency, LinkType::Extends);
        store.archive_memory(&dependency).unwrap();

        let standalone = queue(&store, &with_evidence());
        assert!(store.conn.is_autocommit(), "the snapshot is released");
        let nested = super::super::internal::immediate_tx(&store.conn, || {
            store.review_queue(&ns(), &with_evidence(), chrono::Utc::now())
        })
        .unwrap();
        assert_eq!(nested.totals, standalone.totals);
        assert_eq!(nested.items.len(), standalone.items.len());
        assert!(!standalone.truncated);
    }

    /// PR #120 review: a namespace merge can bring a long-retired dependency
    /// into scope at an oplog position below what its dependent was already
    /// reviewed up to. That event was never shown, so it must be listed.
    #[test]
    fn a_namespace_merge_relists_dependents_with_newly_in_scope_evidence() {
        use rb_types::{DependencyEventKind, LinkType};
        let store = SqliteStore::open_in_memory(8).unwrap();
        let elsewhere = Namespace::Project("elsewhere".into());
        let foreign = insert(
            &store,
            &elsewhere,
            "a dependency in another namespace",
            |_| {},
        );
        let local = plain(&store, "a dependency in this namespace");
        let b = plain(&store, "depends on both");
        link(&store, &b, &foreign, LinkType::Extends);
        link(&store, &b, &local, LinkType::Extends);
        // The foreign dependency is retired first, out of scope...
        store.archive_memory(&foreign).unwrap();
        // ...then the local one, which is listed and kept.
        store.archive_memory(&local).unwrap();
        let shown = dependency_items(&store).remove(0);
        assert_eq!(shown.dependencies.len(), 1);
        assert_eq!(shown.dependencies[0].id, local);
        store
            .record_review_resolution_up_to(
                &ns(),
                &shown.key,
                "{}",
                chrono::Utc::now(),
                shown.reviewed_seq(),
            )
            .unwrap();
        assert_eq!(flagged(&store), vec![]);

        // Merging the other namespace in brings the foreign retirement into
        // scope. Its position is below the reviewed one; it is listed anyway.
        store.rename_namespace(&elsewhere, &ns(), true).unwrap();
        let after = flagged(&store);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].0, b);
        assert!(after[0]
            .1
            .contains(&(foreign.clone(), DependencyEventKind::Archived)));
        assert!(store
            .pending_dependency_reviews(&ns(), std::slice::from_ref(&b))
            .unwrap()
            .contains(&b));
    }
}
