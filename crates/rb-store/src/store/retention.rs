//! Retention/forget sweep (retention PRD): candidate planning and the
//! bounded, guarded sweep over the archive/purge primitives.
//!
//! Preview, selection and per-item rechecks share one predicate. Other
//! connections can interleave between commits; recheck under BEGIN IMMEDIATE.
//!
//! Eligibility guards, all absolute (PRD RET-1/RET-3):
//! - age: `created_at` older than the mode's horizon (apply: the earlier of
//!   `archive_after_days`/`max_age_days`; hard: `max_age_days` only — the
//!   archive horizon must never authorize a purge);
//! - importance floor over BOTH the effective importance and the author
//!   prior (`COALESCE(base_importance, importance)`) — the W1.9 author-intent
//!   clamp productized: a signal-degraded effective value can never defeat
//!   author intent, so an authored importance-10 memory is never eligible;
//! - protected tags (any match exempts);
//! - contested exclusion: the SQL predicate below is the third expression of
//!   the ONE `active_contradicts` semantics (with `list_filtered` and the
//!   stats aggregate), pinned by
//!   `contested_memory_survives_sweep_and_agrees_with_active_contradicts`.

use super::internal::*;
use super::*;
use crate::error::storage_err;
use rb_types::{
    ForgetCandidate, ForgetMode, ForgetOutcome, ForgetPlan, ForgetRule, RetentionPolicy,
};

/// Ids a sweep actually touched, for the daemon to publish change events.
/// Store-internal (not a wire shape): the wire carries [`ForgetOutcome`].
#[derive(Debug, Clone, Default)]
pub struct RetentionSweepEffects {
    /// Each committed disappearance with its own oplog position.
    pub committed: Vec<(MemoryId, u64)>,
}

/// A built WHERE fragment: the SQL text plus its positional params.
type WhereClause = (String, Vec<Box<dyn rusqlite::ToSql>>);

/// Fold a post-batch failure into the sweep's failure slot without ever
/// displacing (or being hidden by) an earlier one — the operator sees the
/// full chain, and a trailing cleanup error never erases a successful batch.
fn append_failure(slot: &mut Option<String>, msg: String) {
    *slot = Some(match slot.take() {
        Some(prev) => format!("{prev}; then {msg}"),
        None => msg,
    });
}

/// The WHERE clause + params shared by the plan SELECT, the total COUNT, and
/// the stats eligibility gauge — one builder so they cannot diverge.
/// `Ok(None)` means the policy has no age rule for this mode ⇒ empty set
/// (apply with neither horizon set); hard mode without `max_age_days` is a
/// fail-closed error instead (an absent forget horizon must never default).
fn retention_where(
    ns: &Namespace,
    policy: &RetentionPolicy,
    mode: ForgetMode,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<WhereClause>> {
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(ns.as_db_string())];
    let mut sql = String::from("m.namespace = ?1 AND m.human_curated = 0");

    // Horizon cutoffs. `days as i64 * 86_400 <= u32::MAX * 86_400 ≈ 3.7e14`
    // and `now.timestamp() ≈ 1.8e9`, so the subtraction cannot overflow i64
    // (a huge horizon just yields a far-negative cutoff that matches nothing).
    let cutoff = |days: u32| now.timestamp() - i64::from(days) * 86_400;
    let forget_cutoff = policy.max_age_days.map(cutoff);
    match mode {
        ForgetMode::Apply => {
            // Apply archives ACTIVE rows past the earlier horizon (validation
            // guarantees archive_after_days <= max_age_days when both exist).
            let horizon = policy.archive_after_days.or(policy.max_age_days);
            let Some(days) = horizon else {
                return Ok(None);
            };
            params.push(Box::new(cutoff(days)));
            sql.push_str(&format!(
                " AND m.archived_at IS NULL AND m.created_at < ?{}",
                params.len()
            ));
        }
        ForgetMode::Hard => {
            let Some(bound) = forget_cutoff else {
                return Err(Error::InvalidArgument(
                    "hard forget requires retention.max_age_days: the archive horizon \
                     never authorizes a purge"
                        .to_string(),
                ));
            };
            // Active AND already-archived rows: hard is the terminal stage of
            // the archive-then-purge lifecycle.
            params.push(Box::new(bound));
            sql.push_str(&format!(" AND m.created_at < ?{}", params.len()));
        }
    }

    // Importance floor over the effective value AND the author prior (W1.9).
    params.push(Box::new(i64::from(policy.importance_floor)));
    let floor_param = params.len();
    sql.push_str(&format!(
        " AND m.importance < ?{floor_param} \
         AND COALESCE(m.base_importance, m.importance) < ?{floor_param}"
    ));

    // Protected tags: any match exempts the memory entirely.
    if !policy.protected_tags.is_empty() {
        // SQLite's default trim only strips spaces. Use Unicode White_Space
        // (Rust str::trim) and the same ASCII fold on both raw inputs.
        params.push(Box::new(WHITESPACE));
        let ws = params.len();
        sql.push_str(&format!(
            " AND NOT EXISTS (SELECT 1 FROM json_each(m.tags) \
             WHERE lower(trim(json_each.value, ?{ws})) IN ("
        ));
        for (index, tag) in policy.protected_tags.iter().enumerate() {
            if index != 0 {
                sql.push_str(", ");
            }
            params.push(Box::new(tag.clone()));
            sql.push_str(&format!("lower(trim(?{}, ?{ws}))", params.len()));
        }
        sql.push_str("))");
    }

    // Contested exclusion — the `list_filtered` predicate verbatim (an active
    // `contradicts` edge whose far endpoint is active AND in-namespace, local
    // endpoint active). An archived row is never contested, so `NOT (...)`
    // correctly admits archived rows in hard mode. Kept in lockstep with
    // `active_contradicts` by the sweep drift test.
    params.push(Box::new(ns.as_db_string()));
    let ns_param = params.len();
    sql.push_str(&format!(
        " AND NOT (m.archived_at IS NULL AND (EXISTS (
             SELECT 1 FROM memory_links l
               JOIN memories far ON far.memory_id = l.target_id
             WHERE l.link_type = 'contradicts'
               AND l.source_id = m.memory_id
               AND far.archived_at IS NULL
               AND far.namespace = ?{ns_param}
         ) OR EXISTS (
             SELECT 1 FROM memory_links l
               JOIN memories far ON far.memory_id = l.source_id
             WHERE l.link_type = 'contradicts'
               AND l.target_id = m.memory_id
               AND far.archived_at IS NULL
               AND far.namespace = ?{ns_param}
         )))"
    ));

    Ok(Some((sql, params)))
}

impl SqliteStore {
    /// Archive only an uncurated row from an unattended review policy.
    /// Namespace and curation are rechecked by the UPDATE in the transaction.
    pub fn archive_unattended(&self, ns: &Namespace, id: &MemoryId) -> Result<bool> {
        archive_with_details(&self.conn, &self.site_id, id, "", true, Some(ns))
    }
    /// A previously captured fact can acquire a choice key before a later correction.
    pub fn archive_hook_fact(&self, ns: &Namespace, id: &MemoryId) -> Result<bool> {
        immediate_tx(&self.conn, || {
            let keyed: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM memories WHERE memory_id=?1 AND namespace=?2 AND choice_key IS NOT NULL)",
                rusqlite::params![id.to_string(), ns.as_db_string()], |row| row.get(0)
            ).map_err(storage_err)?;
            if keyed {
                return Ok(false);
            }
            archive_in_tx(&self.conn, &self.site_id, id, "", true, Some(ns))
        })
    }

    /// The forget plan: exactly the candidate set one sweep pass in `mode`
    /// would touch (bounded by `batch_limit`, oldest first) plus the total
    /// eligible count. Read-only — this IS the dry-run (RET-2), and
    /// [`Self::retention_sweep`] calls it for the execute path, so preview
    /// and mutation share one query. Allowed for a disabled policy (previews
    /// are read-only); the policy is still validated fail-closed.
    pub fn retention_candidates(
        &self,
        ns: &Namespace,
        policy: &RetentionPolicy,
        mode: ForgetMode,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<ForgetPlan> {
        policy.validate()?;
        let clause = retention_where(ns, policy, mode, now)?;
        self.retention_plan(policy, mode, now, clause.as_ref())
    }

    fn retention_plan(
        &self,
        policy: &RetentionPolicy,
        mode: ForgetMode,
        now: chrono::DateTime<chrono::Utc>,
        clause: Option<&WhereClause>,
    ) -> Result<ForgetPlan> {
        let Some((where_sql, params)) = clause else {
            return Ok(ForgetPlan {
                mode,
                ..ForgetPlan::default()
            });
        };
        let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|b| b.as_ref()).collect();

        let total: i64 = self
            .conn
            .query_row(
                &format!("SELECT COUNT(*) FROM memories m WHERE {where_sql}"),
                refs.as_slice(),
                |r| r.get(0),
            )
            .map_err(storage_err)?;

        let forget_cutoff = policy
            .max_age_days
            .map(|days| now.timestamp() - i64::from(days) * 86_400);
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT m.memory_id, m.summary, m.created_at, m.importance,
                        COALESCE(m.base_importance, m.importance),
                        m.last_accessed_at, m.archived_at IS NOT NULL
                 FROM memories m WHERE {where_sql}
                 ORDER BY m.created_at ASC LIMIT {}",
                i64::from(policy.batch_limit)
            ))
            .map_err(storage_err)?;
        let mut rows = stmt.query(refs.as_slice()).map_err(storage_err)?;
        let mut candidates = Vec::new();
        while let Some(row) = rows.next().map_err(storage_err)? {
            let id: String = row.get(0).map_err(storage_err)?;
            let summary: String = row.get(1).map_err(storage_err)?;
            let created_at: i64 = row.get(2).map_err(storage_err)?;
            let importance: i64 = row.get(3).map_err(storage_err)?;
            let base_importance: i64 = row.get(4).map_err(storage_err)?;
            let last_accessed_at: Option<i64> = row.get(5).map_err(storage_err)?;
            let archived: bool = row.get(6).map_err(storage_err)?;
            let rule = match forget_cutoff {
                Some(bound) if created_at < bound => ForgetRule::MaxAge,
                _ => ForgetRule::ArchiveAge,
            };
            candidates.push(ForgetCandidate {
                id: parse_id(&id)?,
                summary,
                created_at,
                age_days: u32::try_from((now.timestamp() - created_at) / 86_400).unwrap_or(0),
                importance: u8::try_from(importance).unwrap_or(u8::MAX),
                base_importance: u8::try_from(base_importance).unwrap_or(u8::MAX),
                last_accessed_at,
                archived,
                rule,
            });
        }
        Ok(ForgetPlan {
            mode,
            candidates,
            total_eligible: u64::try_from(total).unwrap_or(0),
        })
    }

    /// Execute one bounded forget pass (RET-2/RET-3): recompute the candidate
    /// set with the same query the dry-run showed, then archive (apply) or
    /// purge (hard) each candidate — one transaction per memory, so a failure
    /// mid-pass leaves every earlier item durably committed and the pass
    /// re-runnable. Refuses a disabled policy outright (off-by-default is
    /// enforced here as the last line of defense; the daemon refuses earlier).
    /// Appends one bulk `retention_sweep` oplog row (namespace-stamped, empty
    /// memory-id sentinel so replay skips it). Every hard pass then attempts
    /// one checked WAL truncation, independently of logical success.
    pub fn retention_sweep(
        &self,
        ns: &Namespace,
        policy: &RetentionPolicy,
        mode: ForgetMode,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(ForgetOutcome, RetentionSweepEffects)> {
        self.retention_sweep_with(ns, policy, mode, now, || {})
    }

    fn retention_sweep_with(
        &self,
        ns: &Namespace,
        policy: &RetentionPolicy,
        mode: ForgetMode,
        now: chrono::DateTime<chrono::Utc>,
        after_selection: impl FnOnce(),
    ) -> Result<(ForgetOutcome, RetentionSweepEffects)> {
        policy.validate()?;
        if !policy.enabled {
            return Err(Error::InvalidArgument(
                "retention is not enabled (retention.enabled = false): refusing to mutate; use a dry-run to preview, or enable it in [retention]".into(),
            ));
        }
        let clause = retention_where(ns, policy, mode, now)?;
        let plan = self.retention_plan(policy, mode, now, clause.as_ref())?;
        after_selection();
        let hard = mode == ForgetMode::Hard;
        let mut failure = None;
        let mut effects = RetentionSweepEffects::default();
        let mut skipped = 0_u64;
        // Never return early after changing the connection or committing an item.
        let mut previous = None;
        if hard {
            match self
                .conn
                .query_row("PRAGMA secure_delete", [], |r| r.get::<_, i64>(0))
            {
                Ok(value @ 0..=2) => {
                    previous = Some(value);
                    if !self.set_secure_delete(1) {
                        failure = Some("cannot enable secure_delete; no items purged".into());
                    }
                }
                _ => failure = Some("cannot read secure_delete; no items purged".into()),
            }
        }
        if let Some((predicate, params)) = clause.filter(|_| failure.is_none()) {
            let sql = format!(
                "SELECT EXISTS (SELECT 1 FROM memories m WHERE {predicate} AND m.memory_id = ?)"
            );
            for cand in plan.candidates {
                let id = cand.id.to_string();
                let result = immediate_tx(&self.conn, || {
                    let args = params
                        .iter()
                        .map(|p| p.as_ref())
                        .chain(std::iter::once(&id as &dyn rusqlite::ToSql));
                    let eligible: bool = self
                        .conn
                        .query_row(&sql, rusqlite::params_from_iter(args), |r| r.get(0))
                        .map_err(storage_err)?;
                    if !eligible {
                        return Ok(None);
                    }
                    let details = serde_json::json!({
                        "cause": "retention", "mode": mode.as_str(), "rule": cand.rule,
                    })
                    .to_string();
                    if hard {
                        self.purge_memory_for_retention(ns, &cand.id, &details, now.timestamp())
                            .map(Some)
                    } else if archive_in_tx(
                        &self.conn,
                        &self.site_id,
                        &cand.id,
                        &details,
                        true,
                        Some(ns),
                    )? {
                        self.retirement_position(&cand.id).map(Some)
                    } else {
                        Ok(None)
                    }
                });
                match result {
                    Ok(Some(seq)) => effects.committed.push((cand.id, seq)),
                    Ok(None) => skipped += 1,
                    Err(error) => {
                        // Hard errors must not echo deleted content from a trigger.
                        failure = Some(if hard {
                            format!("hard purge of {} failed: storage error", cand.id)
                        } else {
                            format!("apply of {} failed: {error}", cand.id)
                        });
                        break;
                    }
                }
            }
        }
        if previous.is_some_and(|value| !self.set_secure_delete(value)) {
            append_failure(&mut failure, "resetting secure_delete failed".into());
        }
        let count = effects.committed.len() as u64;
        let (archived, purged) = if hard { (0, count) } else { (count, 0) };
        // The bulk row records the RUN unconditionally (PR #60 review): a
        // zero-change pass still advances last_forget_at, and a partial pass
        // records exactly what committed (plus the failure, for history).
        let details = serde_json::json!({
            "mode": mode.as_str(),
            "archived": archived,
            "purged": purged,
            "eligible": plan.total_eligible,
            "skipped": skipped,
            "failure": failure,
        })
        .to_string();
        if !matches!(
            self.conn.execute(
                "INSERT INTO memory_oplog (site_id, op, memory_id, namespace, at, details)
             VALUES (?1, 'retention_sweep', '', ?2, ?3, ?4)",
                rusqlite::params![self.site_id, ns.as_db_string(), now.timestamp(), details],
            ),
            Ok(1)
        ) {
            append_failure(&mut failure, "recording the sweep run failed".into());
        }
        let mut outcome = ForgetOutcome {
            mode,
            archived,
            purged,
            skipped,
            total_eligible: plan.total_eligible,
            // Guard refusals are counted separately; remaining covers
            // eligible work left unprocessed by the pass.
            remaining: plan
                .total_eligible
                .saturating_sub(archived + purged + skipped),
            failure,
            ..Default::default()
        };
        if hard {
            match self.truncate_wal() {
                Ok(row) => {
                    outcome.wal_checkpoint = Some(row);
                    if !row.complete(self.conn.path() == Some("")) {
                        let status = if row.busy { "busy" } else { "unverified" };
                        append_failure(&mut outcome.failure, format!("WAL cleanup {status}"));
                    }
                }
                Err(err) => {
                    outcome.wal_checkpoint_error = Some(err.to_string());
                    append_failure(&mut outcome.failure, "WAL cleanup unverified".into());
                }
            }
        }
        Ok((outcome, effects))
    }

    fn set_secure_delete(&self, value: i64) -> bool {
        let setting = match value {
            0 => "OFF",
            1 => "ON",
            _ => "FAST",
        };
        self.conn
            .query_row(&format!("PRAGMA secure_delete = {setting}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .is_ok_and(|v| v == value)
    }

    fn retirement_position(&self, id: &MemoryId) -> Result<u64> {
        self.latest_oplog_seq_for(id)?
            .ok_or_else(|| Error::Storage("missing retirement marker".into()))
    }

    /// Apply-mode eligible count under `policy` — the stats gauge (RET-4).
    /// Shares `retention_where` with the plan/sweep so the reported number
    /// can never disagree with what a sweep would actually touch.
    pub(crate) fn retention_eligible_count(
        &self,
        ns: &Namespace,
        policy: &RetentionPolicy,
    ) -> Result<u64> {
        policy.validate()?;
        let Some((where_sql, params)) =
            retention_where(ns, policy, ForgetMode::Apply, chrono::Utc::now())?
        else {
            return Ok(0);
        };
        let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|b| b.as_ref()).collect();
        let total: i64 = self
            .conn
            .query_row(
                &format!("SELECT COUNT(*) FROM memories m WHERE {where_sql}"),
                refs.as_slice(),
                |r| r.get(0),
            )
            .map_err(storage_err)?;
        Ok(u64::try_from(total).unwrap_or(0))
    }

    /// Latest oplog seq recorded for `id` — the row the sweep just wrote for
    /// it. Lets the daemon stamp each per-memory change event with its OWN
    /// replay cursor instead of the batch-final `last_oplog_seq()`: stamping
    /// a whole burst with the final seq would let a subscriber that cursors
    /// past it mid-burst skip replaying a later item it never received.
    pub fn latest_oplog_seq_for(&self, id: &MemoryId) -> Result<Option<u64>> {
        let seq: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(seq) FROM memory_oplog WHERE memory_id = ?1",
                rusqlite::params![id.to_string()],
                |r| r.get(0),
            )
            .map_err(storage_err)?;
        Ok(seq.and_then(|s| u64::try_from(s).ok()))
    }

    /// Every namespace that still has memory rows — the scheduled retention
    /// job iterates these, applying the one user-global policy per namespace
    /// (the sweep itself is strictly namespace-scoped). Unparseable namespace
    /// strings fail closed rather than being silently skipped.
    pub fn retention_namespaces(&self) -> Result<Vec<Namespace>> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT namespace FROM memories ORDER BY namespace")
            .map_err(storage_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(storage_err)?;
        let mut out = Vec::new();
        for row in rows {
            let s = row.map_err(storage_err)?;
            out.push(Namespace::parse_db_string(&s)?);
        }
        Ok(out)
    }

    /// Hard-purge one memory and every sidecar in ONE transaction: links
    /// (both directions — the FK has no ON DELETE), dangling `superseded_by`
    /// references, the vec0 row, feedback rows, the memory's own oplog
    /// history, and the row itself (the `mem_ad` trigger cascades the FTS
    /// delete). Leaves exactly one namespace-stamped `purge` oplog marker so
    /// history can explain the disappearance (RET-4). Called only in the
    /// immediate transaction after rechecking the whole policy.
    fn purge_memory_for_retention(
        &self,
        ns: &Namespace,
        id: &MemoryId,
        details: &str,
        at: i64,
    ) -> Result<u64> {
        let id_str = id.to_string();
        self.conn
            .execute("DELETE FROM memory_oplog WHERE memory_id = ?1", [&id_str])
            .map_err(storage_err)?;
        self.conn
            .execute(
                "INSERT INTO memory_oplog (site_id, op, memory_id, namespace, at, details)
                 VALUES (?1, 'purge', ?2, ?3, ?4, ?5)",
                rusqlite::params![self.site_id, id_str, ns.as_db_string(), at, details],
            )
            .map_err(storage_err)?;
        let seq = self.retirement_position(id)?;
        self.conn
            .execute(
                &format!(
                    "INSERT INTO purged_dependencies (dependent_id, source_id, purge_seq, at)
                    SELECT DISTINCT l.source_id, l.target_id, ?3, ?4
                    FROM memory_links l JOIN memories m ON m.memory_id = l.source_id
                    WHERE l.target_id = ?1 AND m.namespace = ?2 AND {}",
                    super::review::DEPENDENCY_LINK_PREDICATE
                ),
                rusqlite::params![id_str, ns.as_db_string(), seq, at],
            )
            .map_err(storage_err)?;
        self.conn
            .execute(
                "DELETE FROM memory_links WHERE source_id = ?1 OR target_id = ?1",
                rusqlite::params![id_str],
            )
            .map_err(storage_err)?;
        // Rows archived-by-supersession point at their successor; a
        // purged successor must not leave an FK-dangling pointer.
        self.conn
            .execute(
                "UPDATE memories SET superseded_by = NULL WHERE superseded_by = ?1",
                rusqlite::params![id_str],
            )
            .map_err(storage_err)?;
        self.conn
            .execute(
                "DELETE FROM memory_vectors WHERE memory_id = ?1",
                rusqlite::params![id_str],
            )
            .map_err(storage_err)?;
        self.conn
            .execute(
                "DELETE FROM memory_feedback WHERE memory_id = ?1",
                rusqlite::params![id_str],
            )
            .map_err(storage_err)?;
        // Anchors and their observations reference the memory row, so
        // they go first (the FK would otherwise refuse the purge of any
        // anchored memory).
        self.conn
            .execute(
                "DELETE FROM anchor_observations WHERE memory_id = ?1",
                rusqlite::params![id_str],
            )
            .map_err(storage_err)?;
        self.conn
            .execute(
                "DELETE FROM memory_anchors WHERE memory_id = ?1",
                rusqlite::params![id_str],
            )
            .map_err(storage_err)?;
        if self
            .conn
            .execute("DELETE FROM memories WHERE memory_id = ?1", [&id_str])
            .map_err(storage_err)?
            != 1
        {
            return Err(Error::Storage("purge did not remove one victim".into()));
        }
        Ok(seq)
    }
}

#[cfg(test)]
mod retention_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::super::*;
    use rb_types::{
        ForgetMode, ForgetRule, MemoryId, MemoryNote, MemoryType, Namespace, RetentionPolicy,
    };

    fn ns() -> Namespace {
        Namespace::Project("retention".into())
    }

    fn policy() -> RetentionPolicy {
        RetentionPolicy {
            enabled: true,
            max_age_days: Some(30),
            ..RetentionPolicy::default()
        }
    }

    fn insert_aged(
        store: &SqliteStore,
        days: i64,
        importance: u8,
        f: impl FnOnce(&mut MemoryNote),
    ) -> MemoryId {
        let mut m = MemoryNote::new(
            ns(),
            format!("retention note aged {days}d importance {importance}"),
            MemoryType::Insight,
            importance,
        );
        m.created_at = chrono::Utc::now() - chrono::Duration::days(days);
        f(&mut m);
        let id = m.id.clone();
        store.insert_memory(&m, None).unwrap();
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

    fn candidate_ids(
        store: &SqliteStore,
        policy: &RetentionPolicy,
        mode: ForgetMode,
    ) -> Vec<MemoryId> {
        store
            .retention_candidates(&ns(), policy, mode, chrono::Utc::now())
            .unwrap()
            .candidates
            .into_iter()
            .map(|c| c.id)
            .collect()
    }

    fn is_archived(store: &SqliteStore, id: &MemoryId) -> bool {
        store
            .get_memory(id)
            .unwrap()
            .expect("memory exists")
            .archived_at
            .is_some()
    }

    #[test]
    fn retention_recheck_skips_new_protections_without_backfill() {
        for mode in [ForgetMode::Apply, ForgetMode::Hard] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("race.db");
            let store = SqliteStore::open(&path, 8).unwrap();
            let other = SqliteStore::open(&path, 8).unwrap();
            let ids: Vec<_> = (0..11)
                .map(|i| insert_aged(&store, 90 - i, 2, |_| {}))
                .collect();
            let policy = RetentionPolicy {
                batch_limit: 10,
                protected_tags: vec!["safe".into()],
                ..policy()
            };
            let now = chrono::Utc::now();
            let (out, effects) = store
                .retention_sweep_with(&ns(), &policy, mode, now, || {
                    for (id, update) in ids.iter().zip([
                        "namespace='global'",
                        "human_curated=1",
                        "created_at=4102444800",
                        "base_importance=8",
                        "importance=8",
                        r#"tags='["\tSAFE\u3000"]'"#,
                    ]) {
                        other
                            .conn
                            .execute(
                                &format!("UPDATE memories SET {update} WHERE memory_id=?1"),
                                [id.to_string()],
                            )
                            .unwrap();
                    }
                    let young = insert_aged(&other, 1, 3, |_| {});
                    contradict(&other, &ids[6], &young);
                    other
                        .conn
                        .execute(
                            "DELETE FROM memories WHERE memory_id=?1",
                            [ids[7].to_string()],
                        )
                        .unwrap();
                    other.archive_memory(&ids[8]).unwrap();
                })
                .unwrap();
            assert_eq!(out.failure, None);
            assert_eq!(out.remaining, 1);
            if mode == ForgetMode::Apply {
                assert_eq!(out.skipped, 9);
                assert_eq!(
                    effects
                        .committed
                        .iter()
                        .map(|e| e.0.clone())
                        .collect::<Vec<_>>(),
                    ids[9..10]
                );
            } else {
                assert_eq!(out.skipped, 8);
                assert_eq!(
                    effects
                        .committed
                        .iter()
                        .map(|e| e.0.clone())
                        .collect::<Vec<_>>(),
                    ids[8..10]
                );
            }
            for id in ids[..7].iter().chain(&ids[10..]) {
                assert!(!is_archived(&store, id));
            }
        }
    }

    #[test]
    fn hard_checkpoint_requires_conclusive_frame_counts() {
        let dir = tempfile::tempdir().unwrap();
        let file = SqliteStore::open(&dir.path().join("nonwal.db"), 8).unwrap();
        file.conn
            .execute_batch("PRAGMA journal_mode=DELETE")
            .unwrap();
        let memory = SqliteStore::open_in_memory(8).unwrap();
        for (store, verified) in [(&file, false), (&memory, true)] {
            let (out, _) = store
                .retention_sweep(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
                .unwrap();
            let row = out.wal_checkpoint.unwrap();
            assert_eq!((row.log_frames, row.checkpointed_frames), (-1, -1));
            assert_eq!(out.failure.is_none(), verified);
            assert!(!row.complete(false));
        }
        for (busy, log_frames, checkpointed_frames) in [
            (true, 0, 0),
            (true, 3, 3),
            (false, 1, 1),
            (false, -1, 0),
            (false, 0, 1),
        ] {
            let row = rb_types::WalCheckpointOutcome {
                busy,
                log_frames,
                checkpointed_frames,
            };
            assert!(!row.complete(true));
        }
    }

    #[test]
    fn hard_checkpoint_reports_pinned_plaintext_even_on_empty_pass() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pinned.db");
        let store = SqliteStore::open(&path, 8).unwrap();
        store.conn.busy_timeout(std::time::Duration::ZERO).unwrap();
        let token = "wal-canary-purge-78a41";
        let id = insert_aged(&store, 60, 2, |m| m.content = token.into());
        let reader = rusqlite::Connection::open(&path).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let pinned = || {
            reader
                .query_row("SELECT content FROM memories", [], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap()
        };
        assert_eq!(pinned(), token);
        assert!(contains_token(&read_db_bytes(&path), token));
        let sweep = || {
            store
                .retention_sweep(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
                .unwrap()
                .0
        };
        for count in [1, 0] {
            let out = sweep();
            assert_eq!(out.purged, count);
            assert_eq!(pinned(), token);
            assert!(store.get_memory(&id).unwrap().is_none());
            assert!(
                out.failure.as_deref().is_some_and(|f| f.contains("busy")),
                "{out:?}"
            );
            assert_eq!(
                serde_json::to_value(out).unwrap()["wal_checkpoint"]["busy"],
                true
            );
        }
        reader.execute_batch("COMMIT").unwrap();
        let out = sweep();
        assert_eq!(out.failure, None);
        assert_eq!(
            serde_json::to_value(out).unwrap()["wal_checkpoint"]["log_frames"],
            0
        );
        assert!(!contains_token(&read_db_bytes(&path), token));
    }

    #[test]
    fn hard_checkpoint_and_run_failure_preserve_committed_positions_without_leaking_errors() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open(&dir.path().join("locked.db"), 8).unwrap();
        let first = insert_aged(&store, 90, 2, |_| {});
        let blocked = insert_aged(&store, 80, 2, |_| {});
        let third = insert_aged(&store, 70, 2, |_| {});
        store
            .conn
            .execute_batch(&format!(
                "PRAGMA secure_delete = FAST;
            CREATE TRIGGER stop_item BEFORE DELETE ON memories WHEN OLD.memory_id = '{blocked}'
            BEGIN SELECT RAISE(ABORT, 'secret-sentinel'); END;
            CREATE TRIGGER stop_log BEFORE INSERT ON memory_oplog WHEN NEW.op = 'retention_sweep'
            BEGIN SELECT RAISE(ABORT, 'secret-sentinel'); END;"
            ))
            .unwrap();
        // An open statement on this connection makes checkpoint execution fail
        // with SQLITE_LOCKED, distinct from a different connection's busy row.
        let mut statement = store
            .conn
            .prepare("SELECT memory_id FROM memories")
            .unwrap();
        let mut rows = statement.query([]).unwrap();
        assert!(rows.next().unwrap().is_some());
        let (out, effects) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
            .unwrap();
        assert_eq!((out.purged, out.remaining), (1, 2));
        assert_eq!(
            effects.committed,
            vec![(
                first.clone(),
                store.latest_oplog_seq_for(&first).unwrap().unwrap()
            )]
        );
        assert!(store.get_memory(&third).unwrap().is_some());
        assert!(
            out.wal_checkpoint.is_none() && out.wal_checkpoint_error.is_some(),
            "{out:?}"
        );
        assert!(!serde_json::to_string(&out)
            .unwrap()
            .contains("secret-sentinel"));
        let failure = out.failure.unwrap();
        assert!(
            failure.contains(&blocked.to_string())
                && failure.contains("recording")
                && failure.contains("WAL")
        );
        assert_eq!(
            store
                .conn
                .query_row("PRAGMA secure_delete", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        drop(rows);
        assert!(store.truncate_wal().unwrap().complete(false));
    }

    #[test]
    fn purged_dependency_rolls_back_marker_links_and_warnings_on_each_failure() {
        for stage in [
            "INSERT ON memory_oplog WHEN NEW.op='purge'",
            "INSERT ON purged_dependencies",
            "DELETE ON memories",
        ] {
            let store = SqliteStore::open_in_memory(8).unwrap();
            let a = insert_aged(&store, 60, 2, |_| {});
            let b = insert_aged(&store, 1, 2, |_| {});
            store
                .add_link(&rb_types::MemoryLink {
                    source_id: b.clone(),
                    target_id: a.clone(),
                    link_type: rb_types::LinkType::Extends,
                    strength: 1.0,
                    reason: "fixture".into(),
                    created_at: chrono::Utc::now(),
                })
                .unwrap();
            let old = store.latest_oplog_seq_for(&a).unwrap();
            store.conn.execute_batch(&format!("CREATE TRIGGER abort_stage BEFORE {stage} BEGIN SELECT RAISE(ABORT, 'blocked'); END;")).unwrap();
            let (out, effects) = store
                .retention_sweep(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
                .unwrap();
            assert!(out.failure.is_some() && effects.committed.is_empty());
            assert!(store.get_memory(&a).unwrap().is_some());
            assert_eq!(store.latest_oplog_seq_for(&a).unwrap(), old);
            assert_eq!(
                store
                    .conn
                    .query_row("SELECT COUNT(*) FROM memory_links", [], |r| r
                        .get::<_, i64>(0))
                    .unwrap(),
                1
            );
            assert_eq!(
                store
                    .conn
                    .query_row("SELECT COUNT(*) FROM purged_dependencies", [], |r| r
                        .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    }

    #[test]
    fn purged_dependency_migration_preserves_prior_rows_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prior.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        crate::migrations::run_migrations_up_to(&conn, 20).unwrap();
        conn.execute_batch("INSERT INTO memories (memory_id,namespace,created_at,updated_at,content,summary,keywords,tags,memory_type,importance,confidence,embedding_model)
            VALUES ('existing','global',1,1,'prior content','','[]','[]','insight',2,1.0,'');").unwrap();
        drop(conn);
        for _ in 0..2 {
            let conn = rusqlite::Connection::open(&path).unwrap();
            crate::run_migrations(&conn).unwrap();
            let prior: (String, i64) = conn
                .query_row(
                    "SELECT content,(SELECT COUNT(*) FROM purged_dependencies) FROM memories",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(prior, ("prior content".into(), 0));
        }
    }

    // Baseline eligibility: old + below-floor is swept; young or at/above the
    // floor SURVIVES the same sweep.
    #[test]
    fn sweep_archives_only_old_low_importance_memories() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let old_low = insert_aged(&store, 60, 3, |_| {});
        let young_low = insert_aged(&store, 5, 3, |_| {});
        let old_high = insert_aged(&store, 60, 6, |_| {}); // == floor: protected

        let (outcome, _) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!(outcome.archived, 1);
        assert_eq!(outcome.purged, 0, "apply never purges");
        assert!(is_archived(&store, &old_low));
        assert!(!is_archived(&store, &young_low), "young memory survives");
        assert!(
            !is_archived(&store, &old_high),
            "importance at the floor survives regardless of age"
        );
    }

    #[test]
    fn retention_excludes_curated_rows_and_hard_purge_rechecks_curation() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let curated = insert_aged(&store, 60, 3, |note| note.human_curated = true);
        let ordinary = insert_aged(&store, 60, 3, |_| {});

        let preview = store
            .retention_candidates(&ns(), &policy(), ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert!(!preview.candidates.iter().any(|item| item.id == curated));
        assert!(preview.candidates.iter().any(|item| item.id == ordinary));

        let (outcome, _) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!(outcome.archived, 1);
        assert!(!is_archived(&store, &curated));
        assert!(is_archived(&store, &ordinary));
        let (out, _) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
            .unwrap();
        assert_eq!(out.purged, 1);
        assert!(store.get_memory(&curated).unwrap().is_some());
    }

    // W1.9 author-intent clamp productized: eligibility gates on the AUTHOR
    // prior as well as the effective importance, so a signal-degraded
    // effective value can never defeat author intent.
    #[test]
    fn author_high_importance_survives_even_when_effective_drops_below_floor() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        // Author said 10; recalibration (clamped to prior-2 by W1.9) dragged
        // the effective importance to 8.
        let authored_ten = insert_aged(&store, 400, 10, |_| {});
        store
            .set_recalibrated_importance(&ns(), &authored_ten, 8)
            .unwrap();
        // Control: authored low, effective low — eligible.
        let authored_low = insert_aged(&store, 400, 3, |_| {});

        let mut p = policy();
        p.importance_floor = 9; // would take effective-8 if only effective gated
        let (outcome, _) = store
            .retention_sweep(&ns(), &p, ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert!(
            !is_archived(&store, &authored_ten),
            "author-set importance 10 must survive even with effective 8 < floor 9"
        );
        assert!(is_archived(&store, &authored_low), "control was swept");
        assert_eq!(outcome.archived, 1);

        // Acceptance criterion: an importance-10 memory is NEVER eligible,
        // regardless of age, for every legal floor.
        for floor in 1..=10u8 {
            let mut p = policy();
            p.importance_floor = floor;
            assert!(
                !candidate_ids(&store, &p, ForgetMode::Apply).contains(&authored_ten),
                "importance-10 memory must never be eligible (floor {floor})"
            );
            assert!(
                !candidate_ids(&store, &p, ForgetMode::Hard).contains(&authored_ten),
                "importance-10 memory must never be hard-eligible (floor {floor})"
            );
        }
    }

    // Protected tags are absolute: same age/importance twin without the tag
    // is swept, the tagged one SURVIVES.
    #[test]
    fn protected_tag_survives_sweep() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let protected = insert_aged(&store, 90, 2, |m| {
            m.tags = vec!["architecture_decision".to_string()];
        });
        let twin = insert_aged(&store, 90, 2, |m| {
            m.tags = vec!["scratch".to_string()];
        });

        let mut p = policy();
        p.protected_tags = vec!["architecture_decision".to_string()];
        let (outcome, _) = store
            .retention_sweep(&ns(), &p, ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!(outcome.archived, 1);
        assert!(
            !is_archived(&store, &protected),
            "protected tag must survive the sweep"
        );
        assert!(is_archived(&store, &twin), "unprotected twin was swept");
    }

    // PR #60 review (HIGH): the protected-tag guard is an ABSOLUTE guard, so
    // it must be robust to user-typed variance — stored tags are raw input
    // (no write-side normalization exists). Comparison is trimmed and
    // ASCII-case-insensitive on BOTH sides.
    #[test]
    fn protected_tag_unicode_whitespace_blocks_both_preview_and_hard_purge() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let mut p = policy();
        p.protected_tags = vec!["\u{a0}safe\r\n".into()];
        let guarded = insert_aged(&store, 90, 2, |m| {
            m.tags = vec!["\tSAFE\u{3000}".into()];
        });
        let control = insert_aged(&store, 90, 2, |m| m.tags = vec!["sa fe".into()]);
        assert_eq!(
            candidate_ids(&store, &p, ForgetMode::Hard),
            std::slice::from_ref(&control)
        );
        let (out, _) = store
            .retention_sweep(&ns(), &p, ForgetMode::Hard, chrono::Utc::now())
            .unwrap();
        assert_eq!(out.purged, 1);
        assert!(!is_archived(&store, &guarded));
        assert!(store.get_memory(&control).unwrap().is_none());
    }

    #[test]
    fn protected_tag_guard_survives_case_and_whitespace_variance() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        // Stored tag differs from the policy tag by case.
        let cased = insert_aged(&store, 90, 2, |m| {
            m.tags = vec!["Architecture_Decision".to_string()];
        });
        // Policy tag carries stray whitespace + different case.
        let spaced = insert_aged(&store, 90, 2, |m| {
            m.tags = vec!["postmortem".to_string()];
        });
        // Stored tag carries stray whitespace.
        let stored_spaced = insert_aged(&store, 90, 2, |m| {
            m.tags = vec![" architecture_decision ".to_string()];
        });
        let twin = insert_aged(&store, 90, 2, |m| {
            m.tags = vec!["scratch".to_string()];
        });

        let mut p = policy();
        p.protected_tags = vec![
            "architecture_decision".to_string(),
            "  POSTMORTEM ".to_string(),
        ];
        let (outcome, _) = store
            .retention_sweep(&ns(), &p, ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!(outcome.archived, 1, "only the unprotected twin is swept");
        assert!(
            !is_archived(&store, &cased),
            "case-variant stored tag must still protect"
        );
        assert!(
            !is_archived(&store, &spaced),
            "whitespace/case-variant policy tag must still protect"
        );
        assert!(
            !is_archived(&store, &stored_spaced),
            "whitespace-variant stored tag must still protect"
        );
        assert!(is_archived(&store, &twin), "control twin was swept");
    }

    // Contested exclusion: a contested memory must never be swept. The fixture
    // mirrors `contested_filter_agrees_with_active_contradicts` (far-archived
    // and cross-namespace edges do NOT protect) so the candidate query stays
    // in lockstep with `active_contradicts` — the drift-test pattern.
    #[test]
    fn contested_memory_survives_sweep_and_agrees_with_active_contradicts() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let a = insert_aged(&store, 60, 2, |_| {});
        let b = insert_aged(&store, 61, 2, |_| {});
        let c = insert_aged(&store, 62, 2, |_| {});
        let gone = insert_aged(&store, 63, 2, |_| {});
        let mut foreign =
            MemoryNote::new(Namespace::Global, "foreign".into(), MemoryType::Insight, 2);
        foreign.created_at = chrono::Utc::now() - chrono::Duration::days(64);
        let foreign_id = foreign.id.clone();
        store.insert_memory(&foreign, None).unwrap();

        contradict(&store, &a, &b); // both active, in-ns -> contested, protected
        contradict(&store, &c, &gone); // far endpoint archived -> NOT contested
        contradict(&store, &c, &foreign_id); // far endpoint out-of-ns -> NOT contested
        store.archive_memory(&gone).unwrap();

        let all = vec![a.clone(), b.clone(), c.clone()];
        let expected_contested = store.active_contradicts(&ns(), &all).unwrap();
        assert_eq!(
            expected_contested,
            [a.clone(), b.clone()].into_iter().collect(),
            "precondition: active_contradicts flags exactly a and b"
        );

        // Drift guard: candidates = eligible-by-age/floor MINUS the contested
        // set, exactly as active_contradicts defines it.
        let got = candidate_ids(&store, &policy(), ForgetMode::Apply);
        assert_eq!(
            got,
            vec![c.clone()],
            "only the uncontested memory is eligible"
        );

        let (outcome, _) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!(outcome.archived, 1);
        assert!(!is_archived(&store, &a), "contested memory a survives");
        assert!(!is_archived(&store, &b), "contested memory b survives");
        assert!(is_archived(&store, &c), "uncontested c was swept");
    }

    // Dry-run fidelity: the plan IS the set apply touches — same query, no
    // writes on the plan path.
    #[test]
    fn dry_run_plan_matches_apply_sweep_exactly() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let e1 = insert_aged(&store, 40, 2, |_| {});
        let e2 = insert_aged(&store, 50, 4, |_| {});
        insert_aged(&store, 5, 2, |_| {}); // young: not a candidate
        insert_aged(&store, 50, 7, |_| {}); // above floor: not a candidate

        let plan = store
            .retention_candidates(&ns(), &policy(), ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        let planned: Vec<MemoryId> = plan.candidates.iter().map(|c| c.id.clone()).collect();
        assert_eq!(plan.total_eligible, 2);
        assert_eq!(planned.len(), 2);
        assert!(planned.contains(&e1) && planned.contains(&e2));
        // Planning wrote nothing.
        assert!(!is_archived(&store, &e1) && !is_archived(&store, &e2));

        let (outcome, effect_ids) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!(outcome.archived, 2);
        assert_eq!(
            effect_ids
                .committed
                .into_iter()
                .map(|e| e.0)
                .collect::<std::collections::HashSet<_>>(),
            planned
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
            "apply touched exactly the planned set"
        );
    }

    // Off-by-default: a disabled policy refuses to mutate (the daemon refuses
    // earlier too — this is the last line of defense).
    #[test]
    fn sweep_refuses_disabled_policy_and_mutates_nothing() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let old_low = insert_aged(&store, 60, 2, |_| {});
        let mut p = policy();
        p.enabled = false;
        let err = store
            .retention_sweep(&ns(), &p, ForgetMode::Apply, chrono::Utc::now())
            .unwrap_err();
        assert!(
            err.to_string().contains("enabled"),
            "error must say retention is disabled: {err}"
        );
        assert!(!is_archived(&store, &old_low), "nothing was mutated");

        // Dry-run previews are allowed for a disabled policy (read-only).
        assert_eq!(candidate_ids(&store, &p, ForgetMode::Apply), vec![old_low]);
    }

    // Hard mode needs an explicit forget horizon; archive_after_days alone
    // must never authorize a purge.
    #[test]
    fn hard_mode_requires_max_age_days() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        insert_aged(&store, 60, 2, |_| {});
        let p = RetentionPolicy {
            enabled: true,
            archive_after_days: Some(30),
            max_age_days: None,
            ..RetentionPolicy::default()
        };
        let err = store
            .retention_candidates(&ns(), &p, ForgetMode::Hard, chrono::Utc::now())
            .unwrap_err();
        assert!(err.to_string().contains("max_age_days"), "{err}");
        let err = store
            .retention_sweep(&ns(), &p, ForgetMode::Hard, chrono::Utc::now())
            .unwrap_err();
        assert!(err.to_string().contains("max_age_days"), "{err}");
    }

    // The two horizons report distinct reasons, and only the forget horizon
    // feeds hard mode.
    #[test]
    fn archive_and_forget_horizons_report_rules_and_gate_hard_mode() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let archive_aged = insert_aged(&store, 40, 2, |_| {});
        let forget_aged = insert_aged(&store, 100, 2, |_| {});
        let p = RetentionPolicy {
            enabled: true,
            archive_after_days: Some(30),
            max_age_days: Some(90),
            ..RetentionPolicy::default()
        };

        let plan = store
            .retention_candidates(&ns(), &p, ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!(plan.candidates.len(), 2);
        let rule_of = |id: &MemoryId| {
            plan.candidates
                .iter()
                .find(|c| &c.id == id)
                .expect("candidate present")
                .rule
        };
        assert_eq!(rule_of(&archive_aged), ForgetRule::ArchiveAge);
        assert_eq!(rule_of(&forget_aged), ForgetRule::MaxAge);

        // Hard mode: only past the forget horizon.
        let hard = candidate_ids(&store, &p, ForgetMode::Hard);
        assert_eq!(hard, vec![forget_aged]);
    }

    // Hard sweep purges the row and every sidecar: vectors, links, feedback,
    // FTS, and the memory's own oplog history — leaving exactly one `purge`
    // marker so history can explain the disappearance (RET-4).
    #[test]
    fn hard_sweep_purges_row_vectors_links_feedback_fts_and_history() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let victim = insert_aged(&store, 100, 2, |m| {
            m.content = "purge-target zebra-quixotic-token".to_string();
        });
        // Give it every sidecar: a vector, a link, feedback, oplog rows.
        let neighbor = insert_aged(&store, 1, 8, |_| {});
        store
            .add_link(&rb_types::MemoryLink {
                source_id: victim.clone(),
                target_id: neighbor.clone(),
                link_type: rb_types::LinkType::References,
                strength: 0.5,
                reason: "sidecar".to_string(),
                created_at: chrono::Utc::now(),
            })
            .unwrap();
        store
            .record_feedback(&victim, rb_types::FeedbackKind::Helpful, None)
            .unwrap();

        // Re-insert with an embedding is awkward; instead assert vectors via a
        // second victim stored WITH an embedding.
        let embedded = insert_aged_with_embedding(&store, 100, 2);

        let count = |sql: &str, id: &MemoryId| -> i64 {
            store
                .conn
                .query_row(sql, rusqlite::params![id.to_string()], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM memory_vectors WHERE memory_id = ?1",
                &embedded
            ),
            1,
            "precondition: embedded victim has a vector row"
        );

        let (outcome, effects) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
            .unwrap();
        assert_eq!(outcome.purged, 2);
        assert_eq!(outcome.archived, 0);
        assert!(effects.committed.iter().any(|e| e.0 == victim));

        // Row gone (FTS row cascades via the mem_ad trigger).
        assert!(store.get_memory(&victim).unwrap().is_none());
        assert!(store
            .keyword_search(&ns(), "zebra-quixotic-token", 10)
            .unwrap()
            .is_empty());
        // Sidecars gone.
        for (sql, label) in [
            (
                "SELECT COUNT(*) FROM memory_links WHERE source_id = ?1 OR target_id = ?1",
                "links",
            ),
            (
                "SELECT COUNT(*) FROM memory_vectors WHERE memory_id = ?1",
                "vectors",
            ),
            (
                "SELECT COUNT(*) FROM memory_feedback WHERE memory_id = ?1",
                "feedback",
            ),
        ] {
            assert_eq!(count(sql, &victim), 0, "{label} must be purged");
        }
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM memory_vectors WHERE memory_id = ?1",
                &embedded
            ),
            0,
            "vector row must be purged"
        );
        // History: the memory's own rows are gone; exactly one purge marker
        // remains, namespace-stamped.
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM memory_oplog WHERE memory_id = ?1 AND op <> 'purge'",
                &victim
            ),
            0,
            "pre-purge history must be gone"
        );
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM memory_oplog WHERE memory_id = ?1 AND op = 'purge'",
                &victim
            ),
            1,
            "exactly one purge marker remains"
        );
        let marker_ns: String = store
            .conn
            .query_row(
                "SELECT namespace FROM memory_oplog WHERE memory_id = ?1 AND op = 'purge'",
                rusqlite::params![victim.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(marker_ns, ns().as_db_string());
        // One bulk sweep row records the pass (drives stats last_forget_at).
        let bulk: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM memory_oplog WHERE op = 'retention_sweep' AND namespace = ?1",
                rusqlite::params![ns().as_db_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(bulk, 1);
        // The untouched neighbor survives with its history.
        assert!(store.get_memory(&neighbor).unwrap().is_some());
    }

    fn insert_aged_with_embedding(store: &SqliteStore, days: i64, importance: u8) -> MemoryId {
        let mut m = MemoryNote::new(
            ns(),
            format!("embedded retention note aged {days}d"),
            MemoryType::Insight,
            importance,
        );
        m.created_at = chrono::Utc::now() - chrono::Duration::days(days);
        let id = m.id.clone();
        store.insert_memory(&m, Some(&[0.5f32; 8])).unwrap();
        id
    }

    // Raw-bytes drill (the scrub precedent): after a hard sweep + checkpoint,
    // the purged content no longer exists anywhere in the db/-wal files.
    #[test]
    fn hard_sweep_removes_content_from_db_bytes_at_rest() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("retention.db");
        let token = "kraken-obsidian-canary-77";
        {
            let store = SqliteStore::open(&db, 8).unwrap();
            let mut m = MemoryNote::new(
                ns(),
                format!("secret pattern {token} lives here"),
                MemoryType::Insight,
                2,
            );
            m.created_at = chrono::Utc::now() - chrono::Duration::days(100);
            store.insert_memory(&m, Some(&[0.25f32; 8])).unwrap();

            let bytes_before = read_db_bytes(&db);
            assert!(
                contains_token(&bytes_before, token),
                "precondition: token present at rest"
            );

            let (outcome, _) = store
                .retention_sweep(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
                .unwrap();
            assert_eq!(outcome.purged, 1);

            let bytes_after = read_db_bytes(&db);
            assert!(
                !contains_token(&bytes_after, token),
                "purged content must not survive at rest"
            );
        }
    }

    fn read_db_bytes(db: &std::path::Path) -> Vec<u8> {
        let mut bytes = std::fs::read(db).unwrap();
        for suffix in ["-wal", "-shm"] {
            let side = std::path::PathBuf::from(format!("{}{suffix}", db.display()));
            if let Ok(more) = std::fs::read(side) {
                bytes.extend(more);
            }
        }
        bytes
    }

    fn contains_token(haystack: &[u8], token: &str) -> bool {
        haystack.windows(token.len()).any(|w| w == token.as_bytes())
    }

    // Already-archived rows: hard mode may purge them (the archive-then-purge
    // lifecycle), apply mode has nothing left to do with them.
    #[test]
    fn hard_includes_already_archived_rows_but_apply_does_not() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let archived_old = insert_aged(&store, 100, 2, |_| {});
        store.archive_memory(&archived_old).unwrap();

        assert!(
            candidate_ids(&store, &policy(), ForgetMode::Apply).is_empty(),
            "apply has nothing to do with an archived row"
        );
        let hard_plan = store
            .retention_candidates(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
            .unwrap();
        assert_eq!(hard_plan.candidates.len(), 1);
        assert!(
            hard_plan.candidates[0].archived,
            "flagged as already archived"
        );

        let (outcome, _) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
            .unwrap();
        assert_eq!(outcome.purged, 1);
        assert!(store.get_memory(&archived_old).unwrap().is_none());
    }

    // PR #60 review (HIGH): a mid-batch failure must NOT discard the effects
    // of items that already durably committed — the outcome carries the
    // partial counts plus the failure, the bulk oplog row covers what
    // succeeded, and a re-run (after the cause is fixed) completes the rest.
    #[test]
    fn mid_batch_failure_reports_partial_effects_and_stays_rerunnable() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let first = insert_aged(&store, 90, 2, |_| {});
        let blocked = insert_aged(&store, 80, 2, |_| {});
        store
            .conn
            .execute_batch("PRAGMA secure_delete=FAST")
            .unwrap();
        let third = insert_aged(&store, 70, 2, |_| {});

        // Injected failure: a test-local trigger makes the SECOND-oldest
        // candidate un-purgeable (its per-item tx rolls back).
        store
            .conn
            .execute_batch(&format!(
                "CREATE TRIGGER test_block_purge BEFORE DELETE ON memories
                 WHEN old.memory_id = '{blocked}'
                 BEGIN SELECT RAISE(ABORT, 'injected purge failure'); END;"
            ))
            .unwrap();

        let (outcome, effects) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
            .unwrap();
        assert_eq!(outcome.purged, 1, "the first item committed durably");
        assert_eq!(
            effects.committed,
            vec![(
                first.clone(),
                store.latest_oplog_seq_for(&first).unwrap().unwrap()
            )]
        );
        let setting: i64 = store
            .conn
            .query_row("PRAGMA secure_delete", [], |r| r.get(0))
            .unwrap();
        assert_eq!(setting, 2);
        let failure = outcome.failure.expect("failure surfaced");
        assert!(
            failure.contains(&blocked.to_string()) && !failure.contains("injected"),
            "failure names the item and cause: {failure}"
        );
        assert!(store.get_memory(&first).unwrap().is_none(), "first purged");
        assert!(
            store.get_memory(&blocked).unwrap().is_some(),
            "blocked kept"
        );
        assert!(store.get_memory(&third).unwrap().is_some(), "loop stopped");

        // The bulk row covers the PARTIAL pass (last_forget_at moves).
        let details: String = store
            .conn
            .query_row(
                "SELECT details FROM memory_oplog WHERE op = 'retention_sweep'
                 AND namespace = ?1 ORDER BY seq DESC LIMIT 1",
                rusqlite::params![ns().as_db_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(details.contains("\"purged\":1"), "{details}");

        // Re-runnable: drop the failpoint, re-run, the rest completes.
        store
            .conn
            .execute_batch("DROP TRIGGER test_block_purge;")
            .unwrap();
        let (outcome, _) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
            .unwrap();
        assert_eq!(outcome.purged, 2);
        assert_eq!(outcome.failure, None);
        assert!(store.get_memory(&blocked).unwrap().is_none());
    }

    // PR #60 review (Copilot): a zero-change sweep still records the RUN, so
    // stats' last_forget_at reflects the last pass, not the last mutation.
    #[test]
    fn zero_change_sweep_still_records_the_run() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        insert_aged(&store, 1, 8, |_| {}); // nothing eligible
        let (outcome, _) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!((outcome.archived, outcome.purged), (0, 0));
        let stats = store
            .namespace_stats(&ns(), 30, "m", "v", 5, Some(&policy()))
            .unwrap();
        assert!(
            stats.last_forget_at.is_some(),
            "the run itself must advance last_forget_at"
        );
    }

    // Bounded per pass and re-runnable (PRD RET-2).
    #[test]
    fn sweep_is_bounded_by_batch_limit_and_rerunnable() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        for i in 0..5 {
            insert_aged(&store, 60 + i, 2, |_| {});
        }
        let mut p = policy();
        p.batch_limit = 2;

        let (first, _) = store
            .retention_sweep(&ns(), &p, ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!(
            (first.archived, first.total_eligible, first.remaining),
            (2, 5, 3)
        );

        let (second, _) = store
            .retention_sweep(&ns(), &p, ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!(
            (second.archived, second.total_eligible, second.remaining),
            (2, 3, 1)
        );

        let (third, _) = store
            .retention_sweep(&ns(), &p, ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!(
            (third.archived, third.total_eligible, third.remaining),
            (1, 1, 0)
        );

        let plan = store
            .retention_candidates(&ns(), &p, ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!(plan.total_eligible, 0, "nothing left after three passes");
    }

    // Namespace isolation: a sweep never crosses namespaces.
    #[test]
    fn sweep_is_namespace_scoped() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        insert_aged(&store, 60, 2, |_| {});
        let mut foreign = MemoryNote::new(
            Namespace::Global,
            "old foreign".into(),
            MemoryType::Insight,
            2,
        );
        foreign.created_at = chrono::Utc::now() - chrono::Duration::days(60);
        let foreign_id = foreign.id.clone();
        store.insert_memory(&foreign, None).unwrap();

        let (outcome, _) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        assert_eq!(outcome.archived, 1);
        assert!(
            store
                .get_memory(&foreign_id)
                .unwrap()
                .unwrap()
                .archived_at
                .is_none(),
            "other-namespace memory untouched"
        );
    }

    // Archive-mode sweeps stamp a retention cause in the oplog details so
    // history explains WHY the memory disappeared (RET-4), and the sweep
    // appends one bulk row.
    #[test]
    fn apply_sweep_records_cause_and_bulk_row_in_oplog() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let old_low = insert_aged(&store, 60, 2, |_| {});
        store
            .retention_sweep(&ns(), &policy(), ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        let details: String = store
            .conn
            .query_row(
                "SELECT details FROM memory_oplog WHERE memory_id = ?1 AND op = 'archive'",
                rusqlite::params![old_low.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            details.contains("retention"),
            "archive row must carry the retention cause: {details}"
        );
        let bulk_details: String = store
            .conn
            .query_row(
                "SELECT details FROM memory_oplog WHERE op = 'retention_sweep' AND namespace = ?1",
                rusqlite::params![ns().as_db_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert!(bulk_details.contains("\"archived\":1"), "{bulk_details}");
    }

    // Replay maps a purge to Archived (a disappearance, not an update), and
    // the bulk sweep row is skipped by the empty-id sentinel.
    #[test]
    fn purge_replays_as_archived_and_bulk_row_is_skipped() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let victim = insert_aged(&store, 100, 2, |_| {});
        store
            .retention_sweep(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
            .unwrap();
        let page = store.oplog_changes_since(&ns(), 0, 100).unwrap();
        let purge_events: Vec<_> = page.changes.iter().filter(|c| c.id == victim).collect();
        // The victim's insert row was purged with its history; the only
        // surviving event for it is the purge marker, replayed as Archived.
        assert_eq!(purge_events.len(), 1);
        assert_eq!(purge_events[0].kind, rb_types::ChangeKind::Archived);
    }

    // RET-4 visibility: stats report the apply-mode eligible count under the
    // daemon's policy (None = no policy) and the last sweep timestamp.
    #[test]
    fn stats_report_retention_eligibility_and_last_forget() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        insert_aged(&store, 60, 2, |_| {});
        insert_aged(&store, 1, 2, |_| {}); // young: never eligible

        let stats = store
            .namespace_stats(&ns(), 30, "m", "v", 5, Some(&policy()))
            .unwrap();
        assert_eq!(stats.retention_eligible, Some(1));
        assert_eq!(stats.last_forget_at, None, "never swept yet");

        let without_policy = store.namespace_stats(&ns(), 30, "m", "v", 5, None).unwrap();
        assert_eq!(
            without_policy.retention_eligible, None,
            "no policy is distinguishable from 0 eligible"
        );

        store
            .retention_sweep(&ns(), &policy(), ForgetMode::Apply, chrono::Utc::now())
            .unwrap();
        let stats = store
            .namespace_stats(&ns(), 30, "m", "v", 5, Some(&policy()))
            .unwrap();
        assert_eq!(stats.retention_eligible, Some(0), "candidate was archived");
        assert!(
            stats.last_forget_at.is_some(),
            "sweep row drives last-forget"
        );

        // The timestamp survives even without a policy (history is history).
        let stats = store.namespace_stats(&ns(), 30, "m", "v", 5, None).unwrap();
        assert!(stats.last_forget_at.is_some());
    }

    // The scheduled job sweeps per namespace: the enumeration lists every
    // namespace that still has rows.
    #[test]
    fn retention_namespaces_lists_distinct_namespaces() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        insert_aged(&store, 1, 5, |_| {});
        insert_aged(&store, 2, 5, |_| {});
        let foreign = MemoryNote::new(Namespace::Global, "g".into(), MemoryType::Insight, 5);
        store.insert_memory(&foreign, None).unwrap();

        let mut got = store.retention_namespaces().unwrap();
        got.sort_by_key(|n| n.as_db_string());
        assert_eq!(got, vec![Namespace::Global, ns()]);
    }

    // Purging a memory that superseded another must not leave the old row's
    // `superseded_by` FK dangling (the purge nulls it in the same tx).
    #[test]
    fn purge_clears_dangling_superseded_by_references() {
        let store = SqliteStore::open_in_memory(8).unwrap();
        let old = insert_aged(&store, 200, 2, |_| {});
        let successor = insert_aged(&store, 100, 2, |_| {});
        store.supersede(&old, &successor).unwrap();

        // Both are eligible for hard (old is archived-by-supersession).
        let (outcome, _) = store
            .retention_sweep(&ns(), &policy(), ForgetMode::Hard, chrono::Utc::now())
            .unwrap();
        assert_eq!(outcome.purged, 2, "both rows purged without an FK abort");
        assert!(store.get_memory(&old).unwrap().is_none());
        assert!(store.get_memory(&successor).unwrap().is_none());
    }
}
