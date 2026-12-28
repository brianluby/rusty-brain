use super::*;
use rb_types::{ForgetMode, KeyedWrite, MemoryState, RequestKey, RetentionPolicy};

fn note(key: Option<&str>) -> MemoryNote {
    let mut note = MemoryNote::new(
        Namespace::Global,
        "zebra decision".into(),
        MemoryType::Insight,
        3,
    );
    note.choice_key = key.map(String::from);
    note
}

fn set_key(key: Option<&str>) -> MemoryUpdates {
    MemoryUpdates {
        choice_key: Some(key.map(String::from)),
        ..Default::default()
    }
}

fn stored(s: &SqliteStore, n: &MemoryNote) -> MemoryNote {
    s.get_memory(&n.id).unwrap().unwrap()
}

#[test]
fn insert_update_and_clear_normalize_or_reject_without_partial_writes() {
    let s = SqliteStore::open_in_memory(2).unwrap();
    let bad = note(Some(&"x".repeat(65)));
    assert!(matches!(
        s.insert_memory(&bad, None),
        Err(Error::InvalidArgument(_))
    ));
    assert!(s.get_memory(&bad.id).unwrap().is_none());
    let a = note(Some(" HTTP Client "));
    s.insert_memory(&a, None).unwrap();
    assert_eq!(stored(&s, &a).choice_key.as_deref(), Some("http-client"));
    s.update_memory(&a.id, &set_key(Some(" ID_Format ")))
        .unwrap();
    s.update_memory(
        &a.id,
        &MemoryUpdates {
            importance: Some(4),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(stored(&s, &a).choice_key.as_deref(), Some("id-format"));
    let before = s.last_oplog_seq().unwrap();
    assert!(matches!(
        s.update_memory(&a.id, &set_key(Some("???"))),
        Err(Error::InvalidArgument(_))
    ));
    assert_eq!(s.last_oplog_seq().unwrap(), before);
    assert_eq!(stored(&s, &a).choice_key.as_deref(), Some("id-format"));
    s.update_memory(&a.id, &set_key(None)).unwrap();
    assert!(stored(&s, &a).choice_key.is_none());
    s.insert_memory(&note(Some("id-format")), None).unwrap();
}

#[test]
fn active_conflicts_name_only_the_local_holder_and_restores_can_continue() {
    let s = SqliteStore::open_in_memory(2).unwrap();
    let mut foreign = note(Some("tool"));
    foreign.namespace = Namespace::Project("other".into());
    let mut historical = note(Some("tool"));
    historical.archived_at = Some(chrono::Utc::now());
    let holder = note(Some("tool"));
    for n in [&foreign, &holder, &historical] {
        s.insert_memory(n, None).unwrap();
    }
    let conflict = note(Some(" TOOL "));
    let other = note(Some("other"));
    let before = s.last_oplog_seq().unwrap();
    assert!(
        matches!(s.insert_memory(&conflict, None), Err(Error::ChoiceKeyConflict {key, holder: id}) if key == "tool" && id == holder.id)
    );
    assert!(s.get_memory(&conflict.id).unwrap().is_none());
    assert_eq!(s.last_oplog_seq().unwrap(), before);
    s.insert_memory(&other, None).unwrap();
    let edit = MemoryUpdates {
        importance: Some(10),
        ..set_key(Some(" TOOL "))
    };
    let unchanged = stored(&s, &other);
    assert!(
        matches!(s.update_memory(&other.id, &edit), Err(Error::ChoiceKeyConflict {key, holder: id}) if key == "tool" && id == holder.id)
    );
    assert_eq!(stored(&s, &other), unchanged);
    assert!(
        matches!(s.insert_memory(&other, None), Err(Error::Storage(_))),
        "duplicate memory id is not another holder"
    );
}

#[test]
fn exact_key_and_choices_only_filter_before_list_context_fts_and_knn_limits() {
    let s = SqliteStore::open_in_memory(2).unwrap();
    let ns = Namespace::Global;
    let mut picked = note(Some("HTTP Client"));
    picked.created_at -= chrono::Duration::days(1);
    s.insert_memory(&picked, Some(&[0.0, 1.0])).unwrap();
    let mut retired = note(Some("http-client"));
    retired.superseded_by = Some(picked.id.clone());
    s.insert_memory(&retired, None).unwrap();
    let retired = stored(&s, &retired);
    assert!(RecallFilter::default().matches(&retired));
    for key in [None, Some("http-client.v2")] {
        let mut closer = note(key);
        closer.content = "zebra zebra zebra".into();
        closer.importance = 10;
        s.insert_memory(&closer, Some(&[1.0, 0.0])).unwrap();
        let mut filter = RecallFilter {
            choices_only: key.is_none(),
            choice_key: key.map(|_| " HTTP_Client ".into()),
            ..Default::default()
        };
        for recall in [false, true] {
            filter.recall_eligible = recall;
            let listed = s.list_filtered(&ns, &filter, 1).unwrap();
            assert_eq!(listed, [stored(&s, &picked)]);
            assert!(filter.matches(&listed[0]));
            assert!(!filter.matches(&retired));
        }
        filter.recall_eligible = false;
        let historical = RecallFilter {
            as_of: Some(retired.created_at),
            ..filter.clone()
        };
        assert!(historical.matches(&retired));
        assert!(s
            .list_filtered(&ns, &historical, 10)
            .unwrap()
            .contains(&retired));
        assert_eq!(
            s.keyword_search_filtered(&ns, "zebra", 1, &filter).unwrap(),
            [picked.id.clone()]
        );
        let knn = s
            .vector_search_filtered(&ns, &[1.0, 0.0], 1, &filter)
            .unwrap();
        assert_eq!(knn[0].0, picked.id);
    }
    assert_eq!(
        s.get_many(&ns, &[picked.id]).unwrap()[0]
            .choice_key
            .as_deref(),
        Some("http-client")
    );
}

#[test]
fn supersede_transfers_only_the_same_choice_and_protects_curated_holders() {
    let s = SqliteStore::open_in_memory(2).unwrap();
    let mut old = note(Some("runtime"));
    old.human_curated = true;
    s.insert_memory(&old, None).unwrap();
    let other = note(Some("language"));
    s.insert_memory(&other, None).unwrap();
    let before = s.last_oplog_seq().unwrap();
    let replace = |new: &MemoryNote, allow| {
        s.insert_superseding_memory_recorded_now(new, None, &old.id, allow)
    };
    let new = note(Some(" RUNTIME "));
    assert!(matches!(replace(&new, false), Err(Error::StalePlan(_))));
    assert!(
        matches!(replace(&note(Some("language")), true), Err(Error::ChoiceKeyConflict {key, holder}) if key == "language" && holder == other.id)
    );
    assert!(matches!(
        replace(&note(Some("build")), true),
        Err(Error::InvalidArgument(msg)) if msg.contains("supersede without a key to inherit, then update the key")
    ));
    assert_eq!(s.last_oplog_seq().unwrap(), before);
    assert!(stored(&s, &old).archived_at.is_none());
    assert_eq!(replace(&new, true).unwrap(), (before + 1, Some(before + 2)));
    let archived = stored(&s, &old);
    let active = stored(&s, &new);
    assert_eq!(archived.superseded_by, Some(new.id.clone()));
    assert_eq!(archived.archived_at, Some(active.created_at));
    assert_eq!(archived.choice_key.as_deref(), Some("runtime"));
    assert_eq!(active.choice_key, archived.choice_key);
    let mut filter = RecallFilter {
        choice_key: Some("runtime".into()),
        ..Default::default()
    };
    assert_eq!(
        s.list_filtered(&old.namespace, &filter, 10).unwrap(),
        [active]
    );
    filter.state = MemoryState::Archived;
    assert_eq!(
        s.list_filtered(&old.namespace, &filter, 10).unwrap(),
        [archived]
    );
}

#[test]
fn request_id_supersede_inherits_and_rolls_back_on_mid_handoff_failure() {
    let s = SqliteStore::open_in_memory(2).unwrap();
    let old = note(Some("runtime"));
    let new = note(None);
    s.insert_memory(&old, Some(&[1.0, 0.0])).unwrap();
    let before = s.last_oplog_seq().unwrap();
    let key = RequestKey::new("sup".into(), b"replacement").unwrap();
    let replace = || s.insert_memory_keyed(&new, None, Some((&old.id, false)), &key, 123);
    s.conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_handoff AFTER UPDATE OF superseded_by ON memories
        BEGIN SELECT RAISE(ABORT, 'injected handoff failure'); END;",
        )
        .unwrap();
    assert!(
        matches!(replace(), Err(Error::Storage(msg)) if msg.contains("injected handoff failure"))
    );
    assert_eq!(s.last_oplog_seq().unwrap(), before);
    assert!(s
        .request_record(&old.namespace, &key.id, 123)
        .unwrap()
        .is_none());
    assert!(s.get_memory(&new.id).unwrap().is_none());
    let unchanged = stored(&s, &old);
    assert_eq!(unchanged.choice_key, old.choice_key);
    assert!(unchanged.archived_at.is_none() && unchanged.superseded_by.is_none());
    s.conn
        .execute_batch(
            "DROP TRIGGER fail_handoff;
        CREATE TEMP TRIGGER skip_claim BEFORE UPDATE OF choice_key ON memories
        BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    assert!(matches!(replace(), Err(Error::Storage(_))));
    assert_eq!(stored(&s, &old), unchanged);
    assert!(s.get_memory(&new.id).unwrap().is_none());
    s.conn.execute_batch("DROP TRIGGER skip_claim").unwrap();
    assert_eq!(replace().unwrap().0, KeyedWrite::Stored);
    assert_eq!(stored(&s, &new).choice_key, old.choice_key);
    assert_eq!(stored(&s, &old).choice_key, old.choice_key);
    assert_eq!(replace().unwrap().0, KeyedWrite::Replay(new.id.clone()));
}

fn decision() -> MemoryNote {
    let mut n = note(Some(" Database/Production "));
    n.memory_type = MemoryType::ArchitectureDecision;
    n.context = "Need transactions".into();
    let mut anchor = rb_types::MemoryAnchor::parse_file_spec("src/db.rs").unwrap();
    anchor.file_hash = Some("a".repeat(64));
    n.anchors.push(anchor);
    n
}

#[test]
fn hook_retirement_rechecks_the_key_and_rolls_back_a_missing_archive_event() {
    let s = SqliteStore::open_in_memory(2).unwrap();
    let fact = note(None);
    let ns = &fact.namespace;
    let vector = [1.0, 0.0];
    s.insert_memory(&fact, Some(&vector)).unwrap();
    s.update_memory(&fact.id, &set_key(Some("runtime")))
        .unwrap();
    let keyed = stored(&s, &fact);
    let before = s.last_oplog_seq().unwrap();
    assert!(!s.archive_hook_fact(ns, &fact.id).unwrap());
    assert_eq!(stored(&s, &fact), keyed);
    assert_eq!(s.last_oplog_seq().unwrap(), before);

    s.update_memory(&fact.id, &set_key(None)).unwrap();
    let unkeyed = stored(&s, &fact);
    let before = s.last_oplog_seq().unwrap();
    s.conn
        .execute_batch(
            "CREATE TEMP TRIGGER skip_archive BEFORE INSERT ON memory_oplog
         WHEN NEW.op='archive' BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    assert!(matches!(
        s.archive_hook_fact(ns, &fact.id),
        Err(Error::Storage(_))
    ));
    assert_eq!(stored(&s, &fact), unkeyed);
    assert_eq!(s.last_oplog_seq().unwrap(), before);
    assert_eq!(s.vector_search(ns, &vector, 1).unwrap()[0].0, fact.id);

    s.conn.execute_batch("DROP TRIGGER skip_archive").unwrap();
    assert!(s.archive_hook_fact(ns, &fact.id).unwrap());
    assert!(stored(&s, &fact).archived_at.is_some());
    assert!(s.vector_search(ns, &vector, 1).unwrap().is_empty());
    assert_eq!(s.last_oplog_seq().unwrap(), before + 1);
}

#[test]
fn decision_rolls_back_silently_skipped_receipt_evidence_or_log() {
    for target in [
        "remember_requests",
        "memory_oplog WHEN NEW.op='supersede'",
        "memory_anchors",
    ] {
        let store = SqliteStore::open_in_memory(2).unwrap();
        let old = decision();
        let new = decision();
        store.insert_memory(&old, None).unwrap();
        let before = store.last_oplog_seq().unwrap();
        store.conn.execute_batch(&format!("CREATE TEMP TRIGGER skip BEFORE INSERT ON {target} BEGIN SELECT RAISE(IGNORE); END;")).unwrap();
        let key = RequestKey::new("replace".into(), b"handoff").unwrap();
        assert!(
            matches!(
                store.insert_decision(&new, None, Some(&old.id), &key, 100),
                Err(Error::Storage(_))
            ),
            "{target}"
        );
        assert_eq!(store.last_oplog_seq().unwrap(), before);
        assert!(stored(&store, &old).superseded_by.is_none());
        assert!(store.get_memory(&new.id).unwrap().is_none());
        assert!(store
            .request_record(&old.namespace, &key.id, 100)
            .unwrap()
            .is_none());
    }
}

#[test]
fn decision_requires_the_current_eligible_local_holder_and_rolls_back_failed_transfers() {
    let s = SqliteStore::open_in_memory(2).unwrap();
    let first = decision();
    let mut foreign = decision();
    foreign.namespace = Namespace::Project("other".into());
    let create = RequestKey::new("create".into(), b"create").unwrap();
    let replace = RequestKey::new("replace".into(), b"replace").unwrap();
    let next = decision();
    let attempt =
        |old: Option<&MemoryId>| s.insert_decision(&next, Some(&[0., 1.]), old, &replace, 124);
    // Compare persisted rows, including relations and lineage, and the vector index.
    let snapshot = || {
        let rows = s
            .list_filtered(
                &Namespace::Global,
                &RecallFilter {
                    state: MemoryState::All,
                    ..Default::default()
                },
                20,
            )
            .unwrap();
        let mut stmt = s
            .conn
            .prepare("SELECT memory_id, embedding FROM memory_vectors ORDER BY memory_id")
            .unwrap();
        let vectors = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let counts: (i64, i64) = s.conn.query_row(
            "SELECT (SELECT count(*) FROM memory_anchors), (SELECT count(*) FROM remember_requests)",
            [], |r| Ok((r.get(0)?, r.get(1)?))
        ).unwrap();
        (rows, vectors, counts, s.last_oplog_seq().unwrap())
    };
    let stale = |id: &MemoryId| {
        let before = snapshot();
        assert!(matches!(attempt(Some(id)), Err(Error::StalePlan(_))));
        assert_eq!(snapshot(), before);
    };
    stale(&MemoryId::new());
    for n in [&foreign, &first] {
        let before = s.last_oplog_seq().unwrap();
        assert_eq!(
            s.insert_decision(n, Some(&[1., 0.]), None, &create, 123)
                .unwrap(),
            (KeyedWrite::Stored, Some((before + 1, None, vec![])))
        );
        stale(&foreign.id);
    }
    let before = snapshot();
    assert!(
        matches!(attempt(None), Err(Error::ChoiceKeyConflict { key, holder })
        if key == "database/production" && holder == first.id)
    );
    assert_eq!(snapshot(), before);
    for key in [None, Some("database/dev")] {
        s.update_memory(&first.id, &set_key(key)).unwrap();
        stale(&first.id);
    }
    s.update_memory(&first.id, &set_key(Some("database/production")))
        .unwrap();
    for protection in [
        "human_curated=1",
        "legacy_unknown=1",
        "origin_channel='http'",
        "confidence=0",
    ] {
        s.conn
            .execute(
                &format!("UPDATE memories SET {protection} WHERE memory_id=?1"),
                [first.id.to_string()],
            )
            .unwrap();
        stale(&first.id);
        s.conn.execute("UPDATE memories SET human_curated=0,legacy_unknown=0,origin_channel=NULL,confidence=1 WHERE memory_id=?1", [first.id.to_string()]).unwrap();
    }
    s.archive_memory(&first.id).unwrap();
    stale(&first.id);
    let reclaimed = decision();
    s.insert_memory(&reclaimed, Some(&[1., 0.])).unwrap();
    stale(&first.id);
    let before = snapshot();
    s.conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_transfer BEFORE UPDATE OF choice_key ON memories
        BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    assert!(matches!(
        attempt(Some(&reclaimed.id)),
        Err(Error::Storage(_))
    ));
    assert_eq!(snapshot(), before);
    s.conn.execute_batch("DROP TRIGGER fail_transfer").unwrap();
    assert_eq!(
        attempt(Some(&reclaimed.id)).unwrap(),
        (
            KeyedWrite::Stored,
            Some((before.3 + 1, Some(before.3 + 2), vec![]))
        )
    );
    assert_eq!(stored(&s, &reclaimed).superseded_by, Some(next.id.clone()));
    assert_eq!(
        stored(&s, &next).choice_key.as_deref(),
        Some("database/production")
    );
    let replaced = snapshot();
    assert_eq!(
        attempt(Some(&reclaimed.id)).unwrap(),
        (KeyedWrite::Replay(next.id.clone()), None)
    );
    let loser = RequestKey::new("loser".into(), b"different").unwrap();
    assert!(matches!(
        s.insert_decision(&decision(), None, Some(&reclaimed.id), &loser, 125),
        Err(Error::StalePlan(_))
    ));
    assert_eq!(snapshot(), replaced);
    assert!(s
        .request_record(&first.namespace, &loser.id, 125)
        .unwrap()
        .is_none());
}

#[test]
fn automatic_duplicates_keep_the_sole_holder_in_either_direction() {
    for reverse in [false, true] {
        let s = SqliteStore::open_in_memory(2).unwrap();
        let mut holder = note(Some("runtime"));
        let mut other = note(None);
        holder.origin_source = Some("hook".into());
        other.origin_source = Some("hook".into());
        for n in [&holder, &other] {
            s.insert_memory(n, Some(&[1.0, 0.0])).unwrap();
        }
        let candidates = s.candidates_for_consolidation(2).unwrap();
        assert!(candidates
            .iter()
            .any(|m| m.id == holder.id && m.choice_key == holder.choice_key));
        let (a, b) = if reverse {
            (&holder, &other)
        } else {
            (&other, &holder)
        };
        assert_eq!(
            s.equivalent_duplicates(&a.namespace, &a.id, 0.9, 5, DuplicateIntent::Consolidation)
                .unwrap()[0]
                .0,
            b.id
        );
        let receipt = s
            .supersede_duplicate(&a.namespace, &a.id, &b.id)
            .unwrap()
            .unwrap();
        assert_eq!(receipt.survivor, holder.id);
        assert_eq!(receipt.archived, other.id);
        assert!(stored(&s, &holder).archived_at.is_none());
        assert_eq!(stored(&s, &holder).choice_key, holder.choice_key);
        assert_eq!(stored(&s, &other).superseded_by, Some(holder.id));
    }
}

#[test]
fn automatic_duplicates_skip_two_keys_or_a_competing_curated_survivor() {
    for curated in [false, true] {
        let s = SqliteStore::open_in_memory(2).unwrap();
        let mut a = note(Some("runtime"));
        let mut b = note(None);
        a.origin_source = Some("hook".into());
        b.origin_source = Some("hook".into());
        let ns = &a.namespace;
        for n in [&a, &b] {
            s.insert_memory(n, Some(&[1.0, 0.0])).unwrap();
        }
        assert_eq!(
            s.equivalent_duplicates(ns, &a.id, 0.9, 5, DuplicateIntent::Consolidation)
                .unwrap()
                .len(),
            1
        );
        let edit = if curated {
            MemoryUpdates {
                human_curated: Some(true),
                ..Default::default()
            }
        } else {
            set_key(Some("compiler"))
        };
        s.update_memory(&b.id, &edit).unwrap();
        let before = s.last_oplog_seq().unwrap();
        for (old, new) in [(&a.id, &b.id), (&b.id, &a.id)] {
            assert!(s
                .equivalent_duplicates(ns, old, 0.9, 5, DuplicateIntent::Consolidation)
                .unwrap()
                .is_empty());
            assert!(s.supersede_duplicate(ns, old, new).unwrap().is_none());
        }
        assert_eq!(s.last_oplog_seq().unwrap(), before);
        assert!(stored(&s, &a).archived_at.is_none());
        assert!(stored(&s, &b).archived_at.is_none());
    }
}

#[test]
fn planned_duplicate_rechecks_loser_key_without_reversing_the_plan() {
    let s = SqliteStore::open_in_memory(2).unwrap();
    let loser = note(None);
    let survivor = note(None);
    let sibling = note(None);
    let ns = &loser.namespace;
    for n in [&loser, &survivor, &sibling] {
        s.insert_memory(n, Some(&[1.0, 0.0])).unwrap();
    }
    assert_eq!(
        s.equivalent_duplicates(ns, &survivor.id, 0.9, 5, DuplicateIntent::Consolidation)
            .unwrap()
            .len(),
        2
    );
    s.update_memory(&loser.id, &set_key(Some("runtime")))
        .unwrap();
    let before = s.last_oplog_seq().unwrap();
    assert!(matches!(
        s.supersede_duplicate_planned(ns, &loser.id, &survivor.id, 0.9),
        Err(Error::StalePlan(_))
    ));
    assert_eq!(s.last_oplog_seq().unwrap(), before);
    assert!(stored(&s, &loser).archived_at.is_none());
    assert!(stored(&s, &survivor).archived_at.is_none());
    let receipt = s
        .supersede_duplicate_planned(ns, &sibling.id, &survivor.id, 0.9)
        .unwrap()
        .unwrap();
    assert_eq!(receipt.survivor, survivor.id);
    assert_eq!(receipt.archived, sibling.id);
}

#[test]
fn review_prefilters_keyed_neighbors_before_knn_top_k() {
    let s = SqliteStore::open_in_memory(2).unwrap();
    let a = note(None);
    let b = note(None);
    s.insert_memory(&a, Some(&[1.0, 0.1])).unwrap();
    s.insert_memory(&b, Some(&[1.0, -0.1])).unwrap();
    s.insert_memory(&note(None), None).unwrap();
    // Fill the entire oversampled window with keyed neighbors closer to both anchors.
    for i in 0..90 {
        s.insert_memory(&note(Some(&format!("choice-{i}"))), Some(&[1.0, 0.0]))
            .unwrap();
    }
    let ordinary = s.near_duplicates(&a.namespace, &a.id, 0.95, 1).unwrap();
    assert!(s
        .get_memory(&ordinary[0].0)
        .unwrap()
        .unwrap()
        .choice_key
        .is_some());
    let params = ReviewQueueParams {
        threshold: 0.95,
        limit: 10,
        since: None,
        evidence_items: false,
    };
    let plan = s
        .review_queue(&a.namespace, &params, chrono::Utc::now())
        .unwrap();
    assert_eq!(plan.totals.near_duplicates, 1);
    for id in [a.id, b.id] {
        assert!(plan.items[0].members.iter().any(|m| m.id == id));
    }
}

#[test]
fn review_excludes_keyed_pairs_and_distinguishes_invalid_from_stale_merges() {
    let s = SqliteStore::open_in_memory(2).unwrap();
    let mut old = note(None);
    let other = note(None);
    for n in [&old, &other] {
        s.insert_memory(n, Some(&[1.0, 0.0])).unwrap();
    }
    let ns = &old.namespace;
    let params = ReviewQueueParams {
        threshold: 0.9,
        limit: 10,
        since: None,
        evidence_items: false,
    };
    let pairs = || {
        s.review_queue(ns, &params, chrono::Utc::now())
            .unwrap()
            .totals
            .near_duplicates
    };
    assert_eq!(pairs(), 1);
    old.choice_key = Some("runtime".into());
    s.update_memory(&old.id, &set_key(Some("runtime"))).unwrap();
    assert_eq!(pairs(), 0);
    let before = s.last_oplog_seq().unwrap();
    assert!(matches!(
        s.supersede(&old.id, &other.id),
        Err(Error::InvalidArgument(_))
    ));
    let combined = note(None);
    let merge = |explicit| {
        s.review_merge(
            ns,
            &stored(&s, &other),
            &stored(&s, &old),
            0.9,
            &combined,
            None,
            "{}",
            explicit,
            chrono::Utc::now(),
        )
    };
    assert!(matches!(merge(true), Err(Error::InvalidArgument(_))));
    assert!(matches!(merge(false), Err(Error::StalePlan(_))));
    assert!(s.get_memory(&combined.id).unwrap().is_none());
    assert_eq!(s.last_oplog_seq().unwrap(), before);
    for n in [&old, &other] {
        let current = stored(&s, n);
        assert!(current.archived_at.is_none() && current.superseded_by.is_none());
        assert_eq!(current.choice_key, n.choice_key);
    }
}

#[test]
fn archive_and_forget_release_slots_without_erasing_history() {
    let s = SqliteStore::open_in_memory(2).unwrap();
    let a = note(Some("runtime"));
    s.insert_memory(&a, None).unwrap();
    s.archive_memory(&a.id).unwrap();
    assert_eq!(stored(&s, &a).choice_key, a.choice_key);
    for mode in [ForgetMode::Apply, ForgetMode::Hard] {
        let mut b = note(Some("runtime"));
        b.created_at -= chrono::Duration::days(60);
        s.insert_memory(&b, None).unwrap();
        let policy = RetentionPolicy {
            enabled: true,
            max_age_days: Some(30),
            ..Default::default()
        };
        s.retention_sweep(&b.namespace, &policy, mode, chrono::Utc::now())
            .unwrap();
        if mode == ForgetMode::Hard {
            assert!(s.get_memory(&b.id).unwrap().is_none());
            let key = RequestKey::new("after-purge".into(), b"replacement").unwrap();
            let candidate = note(Some("runtime"));
            let before = s.last_oplog_seq().unwrap();
            assert!(matches!(
                s.insert_decision(&candidate, None, Some(&b.id), &key, 124),
                Err(Error::StalePlan(_))
            ));
            assert!(s.get_memory(&candidate.id).unwrap().is_none());
            assert!(s
                .request_record(&b.namespace, &key.id, 124)
                .unwrap()
                .is_none());
            assert_eq!(s.last_oplog_seq().unwrap(), before);
        } else {
            assert!(stored(&s, &b).archived_at.is_some());
            assert_eq!(stored(&s, &b).choice_key, b.choice_key);
        }
    }
    s.insert_memory(&note(Some("runtime")), None).unwrap();
}

#[test]
fn namespace_merge_cannot_combine_active_holders() {
    let s = SqliteStore::open_in_memory(2).unwrap();
    let mut source = note(Some("runtime"));
    source.namespace = Namespace::Project("other".into());
    let target = note(Some("RUNTIME"));
    let mut unrelated = note(Some("compiler"));
    unrelated.namespace = source.namespace.clone();
    for n in [&unrelated, &source, &target] {
        s.insert_memory(n, Some(&[1.0, 0.0])).unwrap();
    }
    let before = s.last_oplog_seq().unwrap();
    assert!(s
        .rename_namespace(&source.namespace, &target.namespace, true)
        .is_err());
    assert_eq!(s.last_oplog_seq().unwrap(), before);
    for n in [&unrelated, &source, &target] {
        let current = stored(&s, n);
        assert_eq!(current.namespace, n.namespace);
        assert!(current.archived_at.is_none() && current.superseded_by.is_none());
        assert_eq!(
            current.choice_key,
            n.choice_key.as_deref().map(str::to_lowercase)
        );
        assert!(s
            .vector_search(&n.namespace, &[1.0, 0.0], 3)
            .unwrap()
            .iter()
            .any(|(id, _)| *id == n.id));
    }
    s.archive_memory(&source.id).unwrap();
    s.rename_namespace(&source.namespace, &target.namespace, true)
        .unwrap();
    assert_eq!(stored(&s, &source).choice_key.as_deref(), Some("runtime"));
}
