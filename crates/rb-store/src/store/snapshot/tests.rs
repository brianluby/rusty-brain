use super::*;
use rb_types::{
    AnchorKind, AnchorObservation, AnchorStatus, ForgetMode, LinkType, MemoryAnchor,
    ObservedRepoState, RequestKey, RetentionPolicy,
};
use std::io::Cursor;
#[test]
fn unclassified_schema_or_field_cannot_be_silently_dropped() {
    for ddl in [
        "ALTER TABLE memories ADD COLUMN extra_evidence TEXT",
        "CREATE TABLE extra_evidence(memory_id TEXT)",
        "CREATE TABLE memory_vectors_extra_evidence(memory_id TEXT)",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("source");
        let source = SqliteStore::open_with_model(&db, 4, "test").unwrap();
        source.conn.execute_batch(ddl).unwrap();
        assert!(SnapshotReader::open(&db)
            .and_then(|reader| reader.write_recovery(&Namespace::Global, Vec::new()))
            .is_err());
    }
}

#[test]
fn recovery_refuses_a_pre_choice_key_store_without_upgrading_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    register_vec().unwrap();
    let conn = Connection::open(&path).unwrap();
    crate::migrations::run_migrations_up_to(&conn, 18).unwrap();
    conn.execute_batch("INSERT INTO meta VALUES ('embedding_model','test'),('embedding_dim','4'),('vector_schema_version','2'),('vector_metric','cosine'),('site_id','12345678-0000-4000-8000-000000000000');").unwrap();
    let err = SnapshotReader::open(&path).err().unwrap();
    assert!(err.to_string().contains("unsupported schema"), "{err}");
    assert_eq!(
        conn.query_row("SELECT max(version) FROM _migrations", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        18
    );
}

#[test]
fn supported_schema_prefixes_and_pending_vectors_are_safe() {
    for version in 19..=22 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        register_vec().unwrap();
        let conn = Connection::open(&path).unwrap();
        crate::migrations::run_migrations_up_to(&conn, version).unwrap();
        let id = MemoryId::new();
        conn.execute_batch("INSERT INTO meta VALUES ('embedding_model','test'),('embedding_dim','4'),('vector_schema_version','2'),('vector_metric','cosine'),('site_id','12345678-0000-4000-8000-000000000000');
            CREATE VIRTUAL TABLE memory_vectors USING vec0(memory_id TEXT PRIMARY KEY, namespace TEXT PARTITION KEY, embedding float[4] distance_metric=cosine);").unwrap();
        conn.execute("INSERT INTO memories(memory_id,namespace,created_at,updated_at,content,summary,keywords,tags,memory_type,importance,confidence,embedding_model,embedding_input_version) VALUES (?1,'global',1,2,'historical','summary','[]','[]','insight',7,0.5,'test','')",[id.to_string()]).unwrap();
        conn.execute("INSERT INTO memory_vectors(memory_id,namespace,embedding) VALUES (?1,'global','[1.0,0.0,0.0,0.0]')",[id.to_string()]).unwrap();
        let mut bytes = Vec::new();
        SnapshotReader::open(&path)
            .unwrap()
            .write_recovery(&Namespace::Global, &mut bytes)
            .unwrap();
        let snap = RecoverySnapshot::read(
            Cursor::new(&bytes),
            &Namespace::Global,
            &dir.path().join("stage"),
        )
        .unwrap();
        let target = dir.path().join("dest");
        assert_eq!(
            snap.install(&target, &Namespace::Global, false).unwrap(),
            (1, 0)
        );
        let store = SqliteStore::open_with_model(&target, 4, "test").unwrap();
        assert!(store
            .vector_search(&Namespace::Global, &[1., 0., 0., 0.], 1)
            .unwrap()
            .is_empty());
        assert_eq!(
            store
                .memories_for_reembed("test", "v2-composite", 1)
                .unwrap()[0]
                .id,
            id
        );
        conn.execute(
            "UPDATE _migrations SET checksum='invalid' WHERE version=19",
            [],
        )
        .unwrap();
        assert!(SnapshotReader::open(&path).is_err());
    }
}

#[test]
fn vector_absence_and_invalid_archive_state_are_not_silent() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("source");
    let source = SqliteStore::open_with_model(&db, 4, "test").unwrap();
    let mut m = note(&Namespace::Global, "withheld");
    m.id = "ab120000-0000-4000-8000-000000000000".parse().unwrap();
    source.insert_memory(&m, None).unwrap();
    let encode = || {
        let mut bytes = Vec::new();
        SnapshotReader::open(&db)
            .unwrap()
            .write_recovery(&Namespace::Global, &mut bytes)
            .unwrap();
        bytes
    };
    let stage = RecoverySnapshot::read(
        Cursor::new(encode()),
        &Namespace::Global,
        &dir.path().join("valid"),
    )
    .unwrap();
    let path = dir.path().join("target");
    stage.install(&path, &Namespace::Global, false).unwrap();
    let target = SqliteStore::open_with_model(&path, 4, "test").unwrap();
    assert_eq!(
        target
            .namespace_stats(&Namespace::Global, 30, "test", "v2-composite", 1, None)
            .unwrap()
            .reembed_pending,
        1
    );
    assert_eq!(
        target
            .memories_for_reembed("test", "v2-composite", 1)
            .unwrap()
            .len(),
        1
    );
    source
        .conn
        .execute(
            "UPDATE memory_oplog SET op='archive' WHERE memory_id=?1",
            [m.id.to_string()],
        )
        .unwrap();
    assert!(RecoverySnapshot::read(
        Cursor::new(encode()),
        &Namespace::Global,
        &dir.path().join("bad")
    )
    .is_err());
    source.conn.execute_batch("UPDATE memory_oplog SET op='insert',memory_id=upper(memory_id);UPDATE memories SET memory_id=upper(memory_id);").unwrap();
    assert!(RecoverySnapshot::read(
        Cursor::new(encode()),
        &Namespace::Global,
        &dir.path().join("noncanonical")
    )
    .is_err());
}

#[test]
fn recovery_requires_canonical_anchor_values() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("source");
    let source = SqliteStore::open_with_model(&db, 4, "test").unwrap();
    let ns = Namespace::Global;
    let cases = [
        (AnchorKind::File, "src/db.rs", "./src/db.rs"),
        (AnchorKind::Commit, "abc123", " abc123 "),
        (AnchorKind::Symbol, "./Foo::bar", " ./Foo::bar "),
    ];
    let mut m = note(&ns, "anchored");
    for (kind, value, _) in cases {
        m.anchors.push(MemoryAnchor::new(kind, value).unwrap());
    }
    source.insert_memory(&m, None).unwrap();
    let recover = |name: &str| {
        let mut bytes = Vec::new();
        SnapshotReader::open(&db)
            .unwrap()
            .write_recovery(&ns, &mut bytes)
            .unwrap();
        RecoverySnapshot::read(Cursor::new(bytes), &ns, &dir.path().join(name))
    };
    let target = dir.path().join("target");
    recover("valid")
        .unwrap()
        .install(&target, &ns, false)
        .unwrap();
    let restored = SqliteStore::open_with_model(&target, 4, "test").unwrap();
    assert_eq!(
        restored.get_memory(&m.id).unwrap().unwrap().anchors,
        m.anchors
    );
    for (kind, value, malformed) in cases {
        let name = rb_types::anchor_kind_str(kind);
        let update = if kind == AnchorKind::File {
            "UPDATE memory_anchors SET path=?1 WHERE kind=?2"
        } else {
            "UPDATE memory_anchors SET ref=?1 WHERE kind=?2"
        };
        source.conn.execute(update, [malformed, name]).unwrap();
        assert!(recover(name).is_err(), "accepted {name} anchor");
        source.conn.execute(update, [value, name]).unwrap();
    }
}

#[test]
fn only_stored_scrubbed_values_are_published() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("scrub");
    let src = SqliteStore::open_with_model(&db, 4, "test").unwrap();
    let canary = "AKIAABCDEFGHIJKLMNOP";
    let ns = Namespace::Global;
    let m = note(&ns, &format!("service {canary}"));
    src.insert_memory(&m, Some(&[1., 0., 0., 0.])).unwrap();
    src.scrub().unwrap();
    let mut bytes = Vec::new();
    SnapshotReader::open(&db)
        .unwrap()
        .write_recovery(&ns, &mut bytes)
        .unwrap();
    let contents = String::from_utf8(bytes).unwrap();
    assert!(!contents.contains(canary));
    assert!(contents.contains("service "));
}

fn note(ns: &Namespace, text: &str) -> MemoryNote {
    let mut m = MemoryNote::new(ns.clone(), text.into(), MemoryType::Insight, 7);
    m.embedding_model = "test".into();
    m.embedding_input_version = "v2-composite".into();
    m
}
fn edge(a: &MemoryNote, b: &MemoryNote, kind: LinkType) -> MemoryLink {
    MemoryLink {
        source_id: a.id.clone(),
        target_id: b.id.clone(),
        link_type: kind,
        strength: 0.8,
        reason: "similar".into(),
        created_at: chrono::Utc::now(),
    }
}
#[test]
fn snapshot_cut_survives_concurrent_changes_and_corruption_is_detected() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("source");
    let ns = Namespace::Project("cut".into());
    assert!(SnapshotReader::open(&db).is_err());
    assert!(!db.exists());
    let source = SqliteStore::open_with_model(&db, 4, "test").unwrap();
    let a = note(&ns, "one");
    let b = note(&ns, "two");
    source.insert_memory(&a, None).unwrap();
    source.insert_memory(&b, None).unwrap();
    source
        .add_link(&edge(&a, &b, LinkType::Contradicts))
        .unwrap();
    let reader = SnapshotReader::open(&db).unwrap();
    source.archive_memory(&a.id).unwrap();
    let count = reader
        .visit_active(&ns, |m, _| {
            assert!(m.contested);
            Ok(())
        })
        .unwrap();
    assert_eq!(count, 2);
    let mut short = [0; 64];
    assert!(reader.write_recovery(&ns, &mut short[..]).is_err());
    assert_eq!(&short[..2], b"[\n");
    let mut bytes = Vec::new();
    reader.write_recovery(&ns, &mut bytes).unwrap();
    let read = |name: &str, buf: &[u8]| {
        RecoverySnapshot::read(Cursor::new(buf), &ns, &tmp.path().join(name))
    };
    let valid = read("stage", &bytes).unwrap();
    let frames: Vec<_> = bytes.split_inclusive(|b| *b == b'\n').collect();
    let mut missing = frames.clone();
    missing.remove(2);
    assert!(read("missing", &missing.concat()).is_err());
    let mut doubled = frames.clone();
    doubled.insert(3, frames[2]);
    assert!(read("duplicate", &doubled.concat()).is_err());
    let alter = |needle: &str, replacement: &str| {
        String::from_utf8_lossy(&bytes).replacen(needle, replacement, 1)
    };
    assert!(read("wrong-count", alter("\"rows\":2", "\"rows\":1").as_bytes()).is_err());
    assert!(read(
        "wrong-model",
        alter("\"model\":\"test\"", "\"model\":\"other\"").as_bytes()
    )
    .is_err());
    let target = tmp.path().join("target");
    assert_eq!(valid.install(&target, &ns, false).unwrap(), (2, 0));
    let target = SqliteStore::open_with_model(&target, 4, "test").unwrap();
    assert_eq!(
        target.active_contradicts(&ns, &[a.id, b.id]).unwrap().len(),
        2
    );
    let pos = bytes.windows(5).position(|w| w == b"\"one\"").unwrap();
    bytes[pos + 1] = b'O';
    assert!(read("damaged", &bytes).is_err());
    bytes[pos + 1] = b'o';
    bytes.push(b' ');
    assert!(read("extra", &bytes).is_err());
    let foreign = note(&Namespace::Global, "foreign");
    source.insert_memory(&foreign, None).unwrap();
    source
        .add_link(&edge(
            &note_from(&source, &ns),
            &foreign,
            LinkType::References,
        ))
        .unwrap();
    assert!(SnapshotReader::open(&db)
        .unwrap()
        .write_recovery(&ns, Vec::new())
        .is_err());
}
fn note_from(store: &SqliteStore, ns: &Namespace) -> MemoryNote {
    store.list(ns, None, 1).unwrap().pop().unwrap()
}

#[test]
fn renamed_purges_receipts_and_evidence_round_trip_without_reviving_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("source");
    let before = Namespace::Project("old".into());
    let ns = Namespace::Project("new".into());
    let src = SqliteStore::open_with_model(&db, 4, "test").unwrap();
    let mut a = note(&before, "qualified claim");
    let mut anchor = MemoryAnchor::new(AnchorKind::File, "main.rs").unwrap();
    anchor.file_hash = Some("b".repeat(64));
    a.anchors.push(anchor.clone());
    let b = note(&before, "other");
    let mut c = note(&before, "purged canary");
    c.importance = 2;
    let key = RequestKey::new("request".into(), b"body").unwrap();
    let now = chrono::Utc::now();
    src.insert_memory(&a, Some(&[1., 0., 0., 0.])).unwrap();
    src.insert_memory(&b, None).unwrap();
    src.insert_memory_keyed(&c, None, None, &key, now.timestamp())
        .unwrap();
    src.add_generated_link(&edge(&a, &b, LinkType::References))
        .unwrap();
    src.add_link(&edge(&a, &c, LinkType::DerivedFrom)).unwrap();
    src.record_anchor_observations(
        &before,
        &[AnchorObservation::of(
            a.id.clone(),
            &anchor,
            AnchorStatus::Missing,
            None,
            None,
        )],
        &ObservedRepoState::default(),
        now.timestamp(),
    )
    .unwrap();
    src.record_feedback(&b.id, rb_types::FeedbackKind::Wrong, None)
        .unwrap();
    let policy = RetentionPolicy {
        enabled: true,
        max_age_days: Some(1),
        ..Default::default()
    };
    let (out, _) = src
        .retention_sweep(
            &before,
            &policy,
            ForgetMode::Hard,
            now + chrono::Duration::days(2),
        )
        .unwrap();
    assert_eq!(out.purged, 1);
    src.rename_namespace(&before, &ns, false).unwrap();
    let mut bytes = Vec::new();
    SnapshotReader::open(&db)
        .unwrap()
        .write_recovery(&ns, &mut bytes)
        .unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("purged canary"));
    let staged =
        RecoverySnapshot::read(Cursor::new(bytes), &ns, &tmp.path().join("stage")).unwrap();
    let dest = tmp.path().join("populated");
    let target = SqliteStore::open_with_model(&dest, 4, "test").unwrap();
    target
        .insert_memory(&note(&before, "unrelated"), None)
        .unwrap();
    let rev = target.recall_revision().unwrap();
    assert_eq!(staged.install(&dest, &ns, true).unwrap(), (2, 0));
    assert_eq!(rev, target.recall_revision().unwrap());
    assert_eq!(staged.install(&dest, &ns, false).unwrap(), (2, 0));
    let after = target.recall_revision().unwrap();
    assert!(after > rev);
    assert_eq!(staged.install(&dest, &ns, false).unwrap(), (0, 2));
    assert_eq!(target.recall_revision().unwrap(), after);
    assert!(target.get_memory(&c.id).unwrap().is_none());
    assert_eq!(
        target
            .request_record(&ns, "request", now.timestamp())
            .unwrap()
            .unwrap()
            .memory_id,
        c.id
    );
    assert!(target
        .pending_dependency_reviews(&ns, std::slice::from_ref(&a.id))
        .unwrap()
        .contains(&a.id));
    assert_eq!(
        target.anchor_observations(&ns, &a.id).unwrap(),
        src.anchor_observations(&ns, &a.id).unwrap()
    );
    assert_eq!(
        target.vector_search(&ns, &[1., 0., 0., 0.], 1).unwrap()[0].0,
        a.id
    );
    assert_eq!(
        target
            .conn
            .query_row(
                "SELECT count(*) FROM memory_links WHERE is_similarity_hint=1",
                [],
                |r| r.get::<_, usize>(0)
            )
            .unwrap(),
        1
    );
    assert_eq!(
        target
            .conn
            .query_row(
                "SELECT count(*) FROM memory_oplog WHERE namespace='project:old'",
                [],
                |r| r.get::<_, usize>(0)
            )
            .unwrap(),
        1
    );
}
