//! Atomic installation of a private, verified, current-schema namespace projection.
use super::{
    internal::immediate_tx, review::DEPENDENCY_EVENT_PREDICATE, snapshot::PURGE_OWNERS, SqliteStore,
};
use crate::error::storage_err;
use rb_types::{Error, Namespace, Result, REQUEST_ID_RETENTION_SECS};
use rusqlite::{params, Connection};

impl SqliteStore {
    /// Merge the decoder's file-backed stage. Return (added, identical) memories.
    /// A preview uses only temporary tables inside a single deferred read snapshot.
    pub(crate) fn recover_namespace(
        &self,
        source: &SqliteStore,
        ns: &Namespace,
        dry_run: bool,
    ) -> Result<(usize, usize)> {
        let path: String = source
            .conn
            .query_row(
                "SELECT file FROM pragma_database_list WHERE name='main'",
                [],
                |r| r.get(0),
            )
            .map_err(storage_err)?;
        if path.is_empty() || self.embedding_dim != source.embedding_dim {
            return Err(Error::InvalidArgument("incompatible recovery stage".into()));
        }
        let conn = &self.conn;
        conn.execute("ATTACH DATABASE ?1 AS stage", [path])
            .map_err(storage_err)?;
        let merge = || install(self, &ns.as_db_string(), dry_run);
        let result = if dry_run {
            conn.unchecked_transaction()
                .map_err(storage_err)
                .and_then(|_read| merge())
        } else {
            immediate_tx(conn, merge)
        };
        let detached = conn
            .execute_batch("DETACH DATABASE stage")
            .map_err(storage_err);
        result.and_then(|counts| detached.map(|()| counts))
    }
}

fn reject(conn: &Connection, sql: &str, reason: &str) -> Result<()> {
    if conn
        .prepare(sql)
        .map_err(storage_err)?
        .exists([])
        .map_err(storage_err)?
    {
        return Err(Error::InvalidArgument(format!(
            "recovery conflict: {reason}"
        )));
    }
    Ok(())
}

// Match occurrences, not timestamps. Preserve each existing prefix, assigning
// fresh keys to its missing suffix in original order (even across memories).
fn map_occurrences(conn: &Connection, table: &str, key: &str, fields: &str) -> Result<()> {
    let map = format!("map_{table}");
    let sql = format!("
        CREATE TEMP TABLE {map}(src INTEGER PRIMARY KEY, dst INTEGER UNIQUE, fresh INTEGER NOT NULL);
        CREATE TEMP TABLE existing AS
          SELECT {key},memory_id,row_number() OVER (PARTITION BY memory_id ORDER BY {key}) AS n
          FROM main.{table} WHERE memory_id IN recovered_ids;
        CREATE UNIQUE INDEX temp.by_occurrence ON existing(memory_id,n);
        WITH incoming AS (
          SELECT {key},memory_id,row_number() OVER (PARTITION BY memory_id ORDER BY {key}) AS n
          FROM stage.{table} WHERE memory_id<>''
        ) INSERT INTO {map}
          SELECT s.{key},coalesce(t.{key},
            coalesce((SELECT seq FROM main.sqlite_sequence WHERE name='{table}'),0)
              + sum(t.{key} IS NULL) OVER (ORDER BY s.{key})), t.{key} IS NULL
          FROM incoming s LEFT JOIN existing t USING(memory_id,n);
        DROP TABLE existing;");
    conn.execute_batch(&sql).map_err(storage_err)?;
    reject(conn, &format!("
        SELECT {key},{fields} FROM main.{table} WHERE memory_id IN recovered_ids
        EXCEPT SELECT m.dst,{fields} FROM stage.{table} s JOIN {map} m ON m.src=s.{key} WHERE NOT m.fresh"), table)
}

fn install(store: &SqliteStore, scope: &str, dry_run: bool) -> Result<(usize, usize)> {
    let conn = &store.conn;
    let now = chrono::Utc::now().timestamp();
    let cutoff = now - REQUEST_ID_RETENTION_SECS;
    conn.execute_batch(
        "CREATE TEMP TABLE recovered_ids(memory_id TEXT PRIMARY KEY);
        INSERT INTO recovered_ids SELECT memory_id FROM stage.memories
          UNION SELECT memory_id FROM stage.memory_oplog WHERE op='purge';",
    )
    .map_err(storage_err)?;
    if conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM stage.memories WHERE namespace<>?1)",
            [scope],
            |r| r.get::<_, bool>(0),
        )
        .map_err(storage_err)?
    {
        return Err(Error::InvalidArgument("recovery namespace mismatch".into()));
    }
    reject(
        conn,
        "SELECT * FROM main.memories WHERE memory_id IN recovered_ids
         EXCEPT SELECT * FROM stage.memories",
        "memory identity or restrictions",
    )?;
    reject(
        conn,
        "SELECT 1 FROM stage.memories s JOIN main.memories t USING(namespace,choice_key)
        WHERE s.archived_at IS NULL AND s.superseded_by IS NULL AND t.archived_at IS NULL
          AND t.superseded_by IS NULL AND t.memory_id<>s.memory_id",
        "active choice",
    )?;
    reject(
        conn,
        &format!(
            "SELECT memory_id,namespace FROM ({PURGE_OWNERS}) WHERE memory_id IN recovered_ids
        EXCEPT SELECT memory_id,namespace FROM stage.memory_oplog WHERE op='purge'"
        ),
        "purge ownership",
    )?;
    reject(conn,"SELECT * FROM main.memory_links WHERE source_id IN recovered_ids OR target_id IN recovered_ids
        EXCEPT SELECT * FROM stage.memory_links", "relationship")?;
    reject(conn,"SELECT 1 FROM main.memories WHERE superseded_by IN recovered_ids AND memory_id NOT IN recovered_ids", "successor history")?;
    map_occurrences(
        conn,
        "memory_anchors",
        "id",
        "memory_id,namespace,kind,path,start_line,end_line,ref,file_hash,range_hash",
    )?;
    map_occurrences(conn, "memory_feedback", "id", "memory_id,kind,principal,at")?;
    map_occurrences(
        conn,
        "memory_oplog",
        "seq",
        "memory_id,site_id,op,at,details",
    )?;
    conn.execute_batch("CREATE TEMP VIEW restored_observations AS
         SELECT m.dst AS anchor_id,o.namespace,o.memory_id,o.status,o.current_hash,o.current_range_hash,o.head_commit,o.worktree_clean,o.observed_at
         FROM stage.anchor_observations o JOIN map_memory_anchors m ON m.src=o.anchor_id;
        CREATE TEMP VIEW restored_purges AS
         SELECT p.dependent_id,p.source_id,m.dst AS purge_seq,p.at
         FROM stage.purged_dependencies p JOIN map_memory_oplog m ON m.src=p.purge_seq;
        CREATE TEMP TABLE restored_reviews AS
         SELECT item_key,namespace,reviewed_at,snooze_until,
           CASE WHEN reviewed_seq IS NOT NULL THEN coalesce((SELECT dst FROM map_memory_oplog WHERE src<=reviewed_seq ORDER BY src DESC LIMIT 1),0) END AS reviewed_seq
         FROM stage.review_state;
        CREATE UNIQUE INDEX temp.by_item ON restored_reviews(item_key);").map_err(storage_err)?;
    reject(conn,"SELECT * FROM main.anchor_observations WHERE memory_id IN recovered_ids EXCEPT SELECT * FROM restored_observations", "anchor observation")?;
    reject(conn,"SELECT * FROM main.purged_dependencies WHERE dependent_id IN recovered_ids OR source_id IN recovered_ids
          EXCEPT SELECT * FROM restored_purges", "purge evidence")?;
    reject(conn,"SELECT item_key FROM main.review_state WHERE (substr(item_key,instr(item_key,':')+1,36) IN recovered_ids OR substr(item_key,-36) IN recovered_ids)
          EXCEPT SELECT item_key FROM restored_reviews", "review state")?;
    reject(conn,"SELECT t.item_key,t.namespace,t.reviewed_at,t.snooze_until,
          CASE WHEN t.reviewed_seq IS NOT NULL THEN coalesce((SELECT max(dst) FROM map_memory_oplog WHERE NOT fresh AND dst<=t.reviewed_seq),0) END
          FROM main.review_state t JOIN restored_reviews s USING(item_key)
          EXCEPT SELECT * FROM restored_reviews", "review cutoff")?;
    reject(conn,"SELECT 1 FROM restored_reviews r WHERE NOT EXISTS (SELECT 1 FROM main.review_state t WHERE t.item_key=r.item_key)
        AND (r.snooze_until IS NOT NULL OR r.reviewed_seq IS NOT NULL)
        AND substr(r.item_key,instr(r.item_key,':')+1,36) IN (SELECT memory_id FROM main.memories)
        AND substr(r.item_key,-36) IN (SELECT memory_id FROM main.memories)","incoming review would acknowledge existing evidence")?;
    reject(conn,"SELECT v.memory_id,v.namespace,v.embedding FROM main.memory_vectors v JOIN stage.memories s USING(memory_id)
         EXCEPT SELECT memory_id,namespace,embedding FROM stage.memory_vectors", "vector")?;
    if conn.query_row("SELECT EXISTS(SELECT 1 FROM stage.remember_requests s JOIN main.remember_requests t USING(namespace,request_id)
        WHERE s.created_at>=?1 AND t.created_at>=?1 AND (s.memory_id,s.args_digest,s.created_at)<>(t.memory_id,t.args_digest,t.created_at))", [cutoff], |r|r.get::<_,bool>(0)).map_err(storage_err)? {
        return Err(Error::InvalidArgument("recovery conflict: request receipt".into()));
    }
    check_evidence(conn)?;
    let counts: (usize,usize) = conn.query_row("SELECT count(*)-count(t.memory_id),count(t.memory_id) FROM stage.memories s LEFT JOIN main.memories t USING(memory_id)", [], |r| Ok((r.get(0)?,r.get(1)?))).map_err(storage_err)?;
    if dry_run {
        return Ok(counts);
    }
    conn.execute_batch("PRAGMA defer_foreign_keys=ON")
        .map_err(storage_err)?;
    let mut added = conn.execute("INSERT INTO main.memories SELECT s.* FROM stage.memories s WHERE NOT EXISTS(SELECT 1 FROM main.memories t WHERE t.memory_id=s.memory_id)",[]).map_err(storage_err)?;
    if added != counts.0 {
        return Err(Error::Storage("recovery row count mismatch".into()));
    }
    // A trigger can silently IGNORE an insertion; foreign keys cannot detect
    // a relationship that disappeared. Check the expected count for each set.
    for (target,projection) in [
        ("memory_links", "SELECT * FROM stage.memory_links EXCEPT SELECT * FROM main.memory_links WHERE source_id IN recovered_ids"),
        ("memory_anchors", "SELECT m.dst,s.memory_id,s.namespace,s.kind,s.path,s.start_line,s.end_line,s.ref,s.file_hash,s.range_hash FROM stage.memory_anchors s JOIN map_memory_anchors m ON m.src=s.id WHERE m.fresh"),
        ("anchor_observations", "SELECT * FROM restored_observations WHERE anchor_id NOT IN (SELECT anchor_id FROM main.anchor_observations)"),
        ("memory_feedback", "SELECT m.dst,s.memory_id,s.namespace,s.kind,s.principal,s.at FROM stage.memory_feedback s JOIN map_memory_feedback m ON m.src=s.id WHERE m.fresh"),
        ("memory_oplog", "SELECT m.dst,s.site_id,s.op,s.memory_id,s.namespace,s.at,s.details FROM stage.memory_oplog s JOIN map_memory_oplog m ON m.src=s.seq WHERE m.fresh ORDER BY m.dst"),
        ("review_state", "SELECT * FROM restored_reviews WHERE item_key NOT IN (SELECT item_key FROM main.review_state)"),
        ("purged_dependencies", "SELECT * FROM restored_purges EXCEPT SELECT * FROM main.purged_dependencies WHERE dependent_id IN recovered_ids"),
        ("memory_vectors(memory_id,namespace,embedding)", "SELECT s.memory_id,s.namespace,s.embedding FROM stage.memory_vectors s WHERE NOT EXISTS(SELECT 1 FROM main.memory_vectors t WHERE t.memory_id=s.memory_id)"),
    ] {
        let expected:usize=conn.query_row(&format!("SELECT count(*) FROM ({projection})"),[],|r|r.get(0)).map_err(storage_err)?;
        if expected==0 {continue;}
        let inserted=conn.execute(&format!("INSERT INTO main.{target} {projection}"),[]).map_err(storage_err)?;
        if inserted!=expected {return Err(Error::Storage(format!("incomplete recovery: {target}")));}
        added+=inserted;
    }
    added += conn.execute("INSERT INTO main.remember_requests SELECT * FROM stage.remember_requests WHERE created_at>=?1
         ON CONFLICT(namespace,request_id) DO UPDATE SET memory_id=excluded.memory_id,args_digest=excluded.args_digest,created_at=excluded.created_at WHERE remember_requests.created_at<?1", [cutoff]).map_err(storage_err)?;
    if conn.query_row("SELECT EXISTS(SELECT * FROM stage.remember_requests WHERE created_at>=?1 EXCEPT SELECT * FROM main.remember_requests WHERE namespace=?2)",params![cutoff,scope],|r|r.get::<_,bool>(0)).map_err(storage_err)? {
        return Err(Error::Storage("incomplete recovery receipts".into()));
    }
    if added > 0 && conn.execute(
        "INSERT INTO main.memory_oplog(site_id,op,memory_id,namespace,at) VALUES (?1,'recovery','',?2,?3)",
        params![store.site_id,scope,now],
    ).map_err(storage_err)? != 1 {
        return Err(Error::Storage("missing recovery marker".into()));
    }
    reject(conn, "PRAGMA main.foreign_key_check", "foreign key")?;
    conn.execute_batch("DROP VIEW restored_purges; DROP VIEW restored_observations; DROP TABLE restored_reviews;
        DROP TABLE map_memory_oplog; DROP TABLE map_memory_feedback; DROP TABLE map_memory_anchors; DROP TABLE recovered_ids;").map_err(storage_err)?;
    Ok(counts)
}

fn check_evidence(conn: &Connection) -> Result<()> {
    reject(conn,"SELECT 1 FROM stage.memory_links l JOIN stage.memories a ON a.memory_id=l.source_id JOIN stage.memories b ON b.memory_id=l.target_id
         WHERE l.link_type='contradicts' AND a.archived_at IS NULL AND b.archived_at IS NULL
           AND (a.memory_id IN (SELECT memory_id FROM main.memories) OR b.memory_id IN (SELECT memory_id FROM main.memories))
           AND NOT EXISTS(SELECT 1 FROM main.memory_links t WHERE t.source_id=l.source_id AND t.target_id=l.target_id AND t.link_type=l.link_type)","active dispute")?;
    let pending = |db: &str| {
        let predicate =
            DEPENDENCY_EVENT_PREDICATE.replace("memory_oplog", &format!("{db}.memory_oplog"));
        format!("SELECT l.source_id AS id,o.seq FROM {db}.memory_links l JOIN {db}.memories d ON d.memory_id=l.target_id
            JOIN {db}.memory_oplog o ON o.memory_id=l.target_id WHERE {predicate}
            UNION SELECT dependent_id,purge_seq FROM {db}.purged_dependencies")
    };
    let from_stage = pending("stage");
    let from_target = pending("main");
    let expected = format!("SELECT e.id,m.dst FROM ({from_stage}) e JOIN map_memory_oplog m ON m.src=e.seq
        JOIN main.memories a ON a.memory_id=e.id WHERE a.archived_at IS NULL AND e.seq>coalesce((SELECT reviewed_seq FROM stage.review_state WHERE item_key='dependency_changed:'||e.id),0)");
    let actual = format!("SELECT e.id,e.seq FROM ({from_target}) e JOIN main.memories a ON a.memory_id=e.id WHERE a.archived_at IS NULL AND e.id IN recovered_ids AND e.seq>coalesce((SELECT reviewed_seq FROM main.review_state WHERE item_key='dependency_changed:'||e.id),0)");
    reject(
        conn,
        &format!("{expected} EXCEPT {actual}"),
        "pending dependency",
    )?;
    reject(
        conn,
        &format!("{actual} EXCEPT {expected}"),
        "pending dependency",
    )?;
    reject(conn,"SELECT 1 FROM stage.memory_links l JOIN stage.memory_oplog a ON a.memory_id=l.source_id JOIN stage.memory_oplog b ON b.memory_id=l.target_id
        JOIN map_memory_oplog x ON x.src=a.seq JOIN map_memory_oplog y ON y.src=b.seq
        WHERE l.link_type IN ('extends','implements','derived_from') AND a.op='link' AND json_extract(a.details,'$.target')=l.target_id AND json_extract(a.details,'$.type')=l.link_type
          AND b.op IN ('feedback','supersede','archive') AND (a.seq<b.seq)<>(x.dst<y.dst)","dependency order")?;
    reject(conn,&format!("SELECT 1 FROM ({from_stage}) e JOIN map_memory_oplog m ON m.src=e.seq
        JOIN stage.review_state s ON s.item_key='dependency_changed:'||e.id JOIN restored_reviews t USING(item_key)
        WHERE (e.seq>s.reviewed_seq)<>(m.dst>t.reviewed_seq)"),"dependency cutoff")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::*;
    use rb_types::{
        AnchorKind, AnchorObservation, AnchorStatus, FeedbackKind, LinkType, MemoryAnchor,
        ObservedRepoState, RequestKey, WriteChannel,
    };

    fn ns() -> Namespace {
        Namespace::Project("recovered".into())
    }

    fn note(text: &str) -> MemoryNote {
        let mut n = MemoryNote::new(ns(), text.into(), MemoryType::Insight, 5);
        n.embedding_model = "test".into();
        n.embedding_input_version = "v2-composite".into();
        n
    }

    fn open(dir: &std::path::Path, name: &str) -> SqliteStore {
        SqliteStore::open_with_model(&dir.join(name), 4, "test").unwrap()
    }

    fn link(s: &SqliteStore, a: &MemoryNote, b: &MemoryNote, kind: LinkType) {
        s.add_link(&MemoryLink {
            source_id: a.id.clone(),
            target_id: b.id.clone(),
            link_type: kind,
            strength: 0.75,
            reason: "evidence".into(),
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    }

    fn purge(store: &SqliteStore, id: &MemoryId) {
        store.conn.execute("UPDATE memories SET created_at=1, importance=2, base_importance=2 WHERE memory_id=?1", [id.to_string()]).unwrap();
        let policy = rb_types::RetentionPolicy {
            enabled: true,
            max_age_days: Some(30),
            ..Default::default()
        };
        let (outcome, _) = store
            .retention_sweep(
                &ns(),
                &policy,
                rb_types::ForgetMode::Hard,
                chrono::Utc::now(),
            )
            .unwrap();
        assert_eq!(outcome.failure, None);
        assert!(store.get_memory(id).unwrap().is_none());
    }

    fn scalar(s: &SqliteStore, sql: &str) -> i64 {
        s.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn populated_merge_rebuilds_indexes_and_reuses_occurrences_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let source = open(dir.path(), "source");
        let target = open(dir.path(), "target");
        let site = target.site_id().to_string();
        let mut active = note("penguin");
        let mut anchor = MemoryAnchor::new(AnchorKind::File, "db.rs").unwrap();
        anchor.file_hash = Some("a".repeat(64));
        active.anchors.push(anchor.clone());
        let mut unrelated = note("unrelated");
        unrelated.anchors.push(anchor.clone());
        target.insert_memory(&unrelated, None).unwrap();
        target
            .record_feedback(&unrelated.id, FeedbackKind::Helpful, None)
            .unwrap();
        let vector = [1., 0., 0., 0.];
        source.insert_memory(&active, Some(&vector)).unwrap();
        let observation = AnchorObservation::of(
            active.id.clone(),
            &anchor,
            AnchorStatus::Missing,
            None,
            None,
        );
        source
            .record_anchor_observations(
                &ns(),
                std::slice::from_ref(&observation),
                &ObservedRepoState::default(),
                123,
            )
            .unwrap();
        assert_eq!(
            target.recover_namespace(&source, &ns(), true).unwrap(),
            (1, 0)
        );
        assert!(target.get_memory(&active.id).unwrap().is_none());
        assert_eq!(
            target.recover_namespace(&source, &ns(), false).unwrap(),
            (1, 0)
        );
        let mut restricted = note("penguin hidden");
        restricted.origin_channel = Some(WriteChannel::Http);
        restricted.confidence = 0.3;
        restricted.human_curated = true;
        source.insert_memory(&restricted, None).unwrap();
        for _ in 0..2 {
            source
                .record_feedback(&restricted.id, FeedbackKind::Wrong, Some("local"))
                .unwrap();
        }
        link(&source, &restricted, &active, LinkType::References);
        source
            .conn
            .execute(
                "UPDATE memory_links SET base_strength=0.9, reason='similar', is_similarity_hint=1",
                [],
            )
            .unwrap();
        let mut old = note("old choice");
        old.choice_key = Some("runtime".into());
        source.insert_memory(&old, None).unwrap();
        let new = note("new choice");
        source
            .insert_superseding_memory_recorded_now(&new, None, &old.id, false)
            .unwrap();
        assert_eq!(
            target.recover_namespace(&source, &ns(), false).unwrap(),
            (3, 1)
        );
        let seq = target.last_oplog_seq().unwrap();
        drop(target);
        let target = open(dir.path(), "target");
        assert_eq!(target.site_id(), site);
        assert_eq!(
            target.recover_namespace(&source, &ns(), false).unwrap(),
            (0, 4)
        );
        assert_eq!(target.last_oplog_seq().unwrap(), seq);
        assert_eq!(
            target.get_memory(&restricted.id).unwrap(),
            source.get_memory(&restricted.id).unwrap()
        );
        assert_eq!(
            target.get_memory(&old.id).unwrap().unwrap().superseded_by,
            Some(new.id)
        );
        assert_eq!(
            target.get_memory(&unrelated.id).unwrap().unwrap().content,
            "unrelated"
        );
        assert_eq!(
            target.anchor_observations(&ns(), &active.id).unwrap()[0].observation,
            observation
        );
        assert_eq!(
            scalar(
                &target,
                "SELECT count(*) FROM memory_feedback WHERE kind='wrong'"
            ),
            2
        );
        assert_eq!(scalar(&target, "SELECT count(*) FROM memory_links WHERE is_similarity_hint=1 AND base_strength=0.9 AND strength=0.75"), 1);
        assert_eq!(
            scalar(&target, "SELECT count(*) FROM pragma_foreign_key_check"),
            0
        );
        let filter = RecallFilter {
            recall_eligible: true,
            ..Default::default()
        };
        assert_eq!(
            target
                .keyword_search_filtered(&ns(), "penguin", 5, &filter)
                .unwrap(),
            [active.id.clone()]
        );
        assert_eq!(
            target.vector_search(&ns(), &vector, 8).unwrap(),
            [(active.id, 0.)]
        );
        target.insert_memory(&note("after"), None).unwrap();
        assert!(target.last_oplog_seq().unwrap() > seq);
    }

    #[test]
    fn same_second_order_review_cutoffs_purge_and_receipt_age_survive() {
        let dir = tempfile::tempdir().unwrap();
        let source = open(dir.path(), "source");
        let target = open(dir.path(), "target");
        target.insert_memory(&note("unrelated"), None).unwrap();
        let a = note("dependent");
        let b = note("dependency");
        let c = note("purged");
        source.insert_memory(&a, None).unwrap();
        source.insert_memory(&b, None).unwrap();
        let key = RequestKey::new("receipt".into(), b"args").unwrap();
        let now = chrono::Utc::now();
        let created = now.timestamp() - 3600;
        source
            .insert_memory_keyed(&c, None, None, &key, created)
            .unwrap();
        source
            .record_feedback(&b.id, FeedbackKind::Wrong, None)
            .unwrap();
        link(&source, &a, &b, LinkType::Extends);
        link(&source, &a, &c, LinkType::DerivedFrom);
        source
            .record_feedback(&b.id, FeedbackKind::Wrong, None)
            .unwrap();
        let review = format!("dependency_changed:{}", a.id);
        source
            .record_review_resolution(&ns(), &review, "{}", now)
            .unwrap();
        source
            .snooze_review_item(&ns(), &review, 1, "{}", now)
            .unwrap();
        purge(&source, &c.id);
        source
            .conn
            .execute("UPDATE memory_oplog SET at=?1", [now.timestamp()])
            .unwrap();
        target.recover_namespace(&source, &ns(), false).unwrap();
        assert_eq!(
            target.recover_namespace(&source, &ns(), false).unwrap(),
            (0, 2)
        );
        assert!(target.get_memory(&c.id).unwrap().is_none());
        assert_eq!(
            target
                .request_record(&ns(), &key.id, now.timestamp())
                .unwrap()
                .unwrap()
                .memory_id,
            c.id
        );
        assert!(target
            .request_record(
                &ns(),
                &key.id,
                created + rb_types::REQUEST_ID_RETENTION_SECS + 1
            )
            .unwrap()
            .is_none());
        assert_eq!(scalar(&target, "SELECT count(*) FROM memory_oplog WHERE op='feedback' AND seq < (SELECT min(seq) FROM memory_oplog WHERE op='link')"), 1);
        assert_eq!(scalar(&target, "SELECT count(*) FROM review_state r JOIN purged_dependencies p JOIN memory_oplog o ON o.seq=p.purge_seq AND o.memory_id=p.source_id AND o.op='purge' WHERE r.reviewed_seq < p.purge_seq AND r.reviewed_seq=(SELECT max(seq) FROM memory_oplog WHERE op='feedback') AND r.snooze_until IS NOT NULL"), 1);
        assert!(target
            .pending_dependency_reviews(&ns(), std::slice::from_ref(&a.id))
            .unwrap()
            .contains(&a.id));
    }

    #[test]
    fn revalidates_conflicts_after_preview_without_partial_additions() {
        for change in [
            "update", "archive", "purge", "link", "review", "receipt", "choice", "dispute", "event",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let source = open(dir.path(), "source");
            let target = open(dir.path(), "target");
            let a = note("existing");
            let b = note("dependency");
            source.insert_memory(&a, None).unwrap();
            source.insert_memory(&b, None).unwrap();
            link(&source, &a, &b, LinkType::Extends);
            target.recover_namespace(&source, &ns(), false).unwrap();
            let mut addition = note("addition");
            addition.choice_key = Some("runtime".into());
            let key = RequestKey::new("id".into(), b"args").unwrap();
            let now = chrono::Utc::now();
            source
                .insert_memory_keyed(&addition, None, None, &key, now.timestamp())
                .unwrap();
            assert_eq!(
                target.recover_namespace(&source, &ns(), true).unwrap(),
                (1, 2)
            );
            let writer = open(dir.path(), "target");
            let mut other = note("independent");
            match change {
                "update" => {
                    writer
                        .conn
                        .execute("UPDATE memories SET legacy_unknown=1", [])
                        .unwrap();
                }
                "archive" => writer.archive_memory(&a.id).unwrap(),
                "purge" => purge(&writer, &a.id),
                "link" => {
                    writer
                        .conn
                        .execute("UPDATE memory_links SET base_strength=0.1", [])
                        .unwrap();
                }
                "review" => {
                    writer
                        .snooze_review_item(
                            &ns(),
                            &format!("dependency_changed:{}", a.id),
                            1,
                            "{}",
                            now,
                        )
                        .unwrap();
                }
                "receipt" => {
                    writer
                        .insert_memory_keyed(&other, None, None, &key, now.timestamp())
                        .unwrap();
                }
                "choice" => {
                    other.choice_key = addition.choice_key.clone();
                    writer.insert_memory(&other, None).unwrap();
                }
                "dispute" => {
                    writer.insert_memory(&other, None).unwrap();
                    link(&writer, &other, &a, LinkType::Contradicts);
                }
                _ => {
                    writer.conn.execute("INSERT INTO memory_oplog(site_id,op,memory_id,namespace,at,details) VALUES (?1,'feedback',?2,?3,?4,'{\"kind\":\"wrong\"}')", rusqlite::params![writer.site_id(), b.id.to_string(), ns().as_db_string(), now.timestamp()]).unwrap();
                }
            }
            let before = writer.last_oplog_seq().unwrap();
            for dry in [true, false] {
                let err = target.recover_namespace(&source, &ns(), dry).unwrap_err();
                assert!(err.to_string().contains("conflict"), "{change}: {err}");
                assert!(!err.to_string().contains(&other.id.to_string()));
            }
            assert_eq!(target.last_oplog_seq().unwrap(), before);
            assert!(target.get_memory(&addition.id).unwrap().is_none());
        }
    }

    #[test]
    fn missing_contradiction_is_not_a_complete_restore() {
        let dir = tempfile::tempdir().unwrap();
        let source = open(dir.path(), "source");
        let target = open(dir.path(), "target");
        let a = note("one");
        let b = note("two");
        source.insert_memory(&a, None).unwrap();
        source.insert_memory(&b, None).unwrap();
        link(&source, &a, &b, LinkType::Contradicts);
        target.conn.execute_batch("CREATE TRIGGER skip_edge BEFORE INSERT ON memory_links BEGIN SELECT RAISE(IGNORE); END;").unwrap();
        assert!(target.recover_namespace(&source, &ns(), false).is_err());
        assert!(target.get_memory(&a.id).unwrap().is_none());
        assert_eq!(target.last_oplog_seq().unwrap(), 0);
    }

    #[test]
    fn source_review_cannot_silence_target_dispute() {
        let dir = tempfile::tempdir().unwrap();
        let source = open(dir.path(), "source");
        let target = open(dir.path(), "target");
        let a = note("one");
        let b = note("two");
        source.insert_memory(&a, None).unwrap();
        source.insert_memory(&b, None).unwrap();
        link(&source, &a, &b, LinkType::Contradicts);
        target.recover_namespace(&source, &ns(), false).unwrap();
        let key = rb_types::review_item_key(rb_types::ReviewReason::Contradiction, &[a.id, b.id]);
        source.conn.execute("INSERT INTO review_state(item_key,namespace,reviewed_at,snooze_until) VALUES(?1,?2,1,4102444800)",rusqlite::params![key,ns().as_db_string()]).unwrap();
        for preview in [true, false] {
            assert!(target.recover_namespace(&source, &ns(), preview).is_err());
        }
        assert_eq!(scalar(&target, "SELECT count(*) FROM review_state"), 0);
    }

    #[test]
    fn aborting_recovery_marker_rolls_back_indexes_and_rows() {
        let dir = tempfile::tempdir().unwrap();
        let source = open(dir.path(), "source");
        let target = open(dir.path(), "target");
        let n = note("rollback");
        source.insert_memory(&n, Some(&[1., 0., 0., 0.])).unwrap();
        target.conn.execute_batch("CREATE TRIGGER abort_recovery BEFORE INSERT ON memory_oplog WHEN new.op='recovery' BEGIN SELECT RAISE(ABORT,'late recovery failure'); END").unwrap();
        assert!(target
            .recover_namespace(&source, &ns(), false)
            .unwrap_err()
            .to_string()
            .contains("late recovery failure"));
        drop(target);
        let target = open(dir.path(), "target");
        assert!(target.get_memory(&n.id).unwrap().is_none());
        assert_eq!(target.last_oplog_seq().unwrap(), 0);
        assert_eq!(scalar(&target, "SELECT count(*) FROM memory_vectors"), 0);
        assert!(target
            .keyword_search(&ns(), "rollback", 3)
            .unwrap()
            .is_empty());
        target
            .conn
            .execute_batch("DROP TRIGGER abort_recovery")
            .unwrap();
        assert_eq!(
            target.recover_namespace(&source, &ns(), false).unwrap(),
            (1, 0)
        );
    }
}
