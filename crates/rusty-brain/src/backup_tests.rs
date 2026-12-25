#![allow(clippy::unwrap_used)]
use super::*;

#[test]
fn private_publication_does_not_prune_on_fault_or_overwrite_a_collision() {
    for point in ["write", "verify", "sync", "collision", "prune"] {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("store.db");
        let store = rb_store::SqliteStore::open_with_model(&db, 4, "test").unwrap();
        let ns = Namespace::Global;
        let dir = bucket(&db, store.site_id(), &ns).unwrap();
        let run = || backup(&db, None, &ns, ExportFormat::Json, Some(1), false);
        run().unwrap();
        let old = entries(&dir, "json", true).unwrap().1.remove(0);
        let bytes = fs::read(&old).unwrap();
        FAILURE.with(|slot| slot.set(Some(point)));
        let error = run().unwrap_err();
        FAILURE.with(|slot| slot.set(None));
        assert_eq!(bytes, fs::read(&old).unwrap());
        let (_, current) = entries(&dir, "json", true).unwrap();
        match point {
            "collision" => assert_eq!(fs::read(&current[0]).unwrap(), b"another publisher"),
            "prune" => {
                assert!(error.to_string().contains("published"));
                assert_eq!(current.len(), 2);
                verify(
                    &mut private_file(&current[0]).unwrap(),
                    &ns,
                    store.site_id(),
                )
                .unwrap();
            }
            _ => assert_eq!(current.len(), 1),
        }
    }
}

#[test]
fn reader_checks_the_open_file_not_just_the_current_path() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("source.db");
    drop(rb_store::SqliteStore::open_with_model(&db, 4, "test").unwrap());
    let replacement = tmp.path().join("replacement.db");
    fs::copy(&db, &replacement).unwrap();
    let original = fs::metadata(&db).unwrap();
    let reader = SnapshotReader::open(&db).unwrap();
    assert_eq!(
        reader.file_identity().unwrap(),
        (original.dev(), original.ino())
    );
    fs::rename(&replacement, &db).unwrap();
    assert!(reader.file_identity().is_err());
    assert!(open_reader(&db, Some((original.dev(), original.ino()))).is_err());
}

#[test]
fn simultaneous_backups_do_not_regress_when_clock_moves_backwards() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("store.db");
    let store = rb_store::SqliteStore::open_with_model(&db, 4, "test").unwrap();
    let ns = Namespace::Global;
    let dir = bucket(&db, store.site_id(), &ns).unwrap();
    let run = || backup(&db, None, &ns, ExportFormat::Json, Some(1), false).unwrap();
    run();
    let old = entries(&dir, "json", true).unwrap().1.remove(0);
    let future = 10_000_000_000_000_000_000u64;
    fs::rename(old, dir.join(format!("backup-{future}.json"))).unwrap();
    let (pinned, wait_pin) = std::sync::mpsc::channel();
    let (resume, wait_write) = std::sync::mpsc::channel();
    let deadline = std::time::Duration::from_secs(5);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            AFTER_PIN.set(Some(Box::new(move || {
                pinned.send(()).unwrap();
                wait_write.recv_timeout(deadline).unwrap();
            })));
            run();
        });
        wait_pin.recv_timeout(deadline).unwrap();
        use rb_store::Store;
        let note = rb_types::MemoryNote::new(
            ns.clone(),
            "later commit".into(),
            rb_types::MemoryType::Insight,
            7,
        );
        store.insert_memory(&note, None).unwrap();
        scope.spawn(run);
        resume.send(()).unwrap();
    });
    let (last, remaining) = entries(&dir, "json", true).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(last, future + 2);
    assert_eq!(
        verify(
            &mut private_file(&remaining[0]).unwrap(),
            &ns,
            store.site_id()
        )
        .unwrap(),
        1
    );
}
