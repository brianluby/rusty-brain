//! Operator drills: do not use the running user's daemon, provider or database.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use rb_store::{SqliteStore, Store};
use rb_types::{MemoryNote, MemoryType, Namespace};
use serde_json::Value;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

struct Reap(std::process::Child);
impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn cli(db: &Path, ns: &str) -> Command {
    let root = db.parent().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rusty-brain"));
    cmd.env_clear()
        .current_dir(root)
        .env("HOME", root)
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("XDG_CONFIG_HOME", root)
        .env("RUSTY_BRAIN_SOCKET", root.join("runtime/test.sock"))
        .env("RUSTY_BRAIN_DB", db)
        .env("RUSTY_BRAIN_NAMESPACE", ns)
        .arg("--json");
    cmd
}
fn json(cmd: &mut Command) -> Value {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn note(name: &str, text: String) -> MemoryNote {
    let mut m = MemoryNote::new(
        Namespace::Project(name.into()),
        text,
        MemoryType::Insight,
        7,
    );
    m.embedding_model = "deterministic".into();
    m.embedding_input_version = "v2-composite".into();
    m
}
#[test]
fn complete_export_and_recovery_do_not_use_bounded_list() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("source.db");
    let store = SqliteStore::open_with_model(&db, 512, "deterministic").unwrap();
    let mut old = note("alpha", "retired".into());
    old.human_curated = true;
    store.insert_memory(&old, None).unwrap();
    store.archive_memory(&old.id).unwrap();
    let mut big = note("alpha", "x".repeat(1_100_000));
    big.created_at -= chrono::Duration::days(1);
    big.tags.push("boundary".into());
    big.legacy_unknown = true;
    big.confidence = 0.07;
    store.insert_memory(&big, None).unwrap();
    let mut ids = vec![big.id.to_string()];
    let mut decision = note("alpha", "ledgerdomains use serialized writes".into());
    decision.memory_type = MemoryType::ArchitectureDecision;
    decision.choice_key = Some("ledgerdomains".into());
    decision.trust_class = rb_types::TrustClass::HumanConfirmed;
    decision.origin_channel = Some(rb_types::WriteChannel::Cli);
    store.insert_memory(&decision, None).unwrap();
    ids.push(decision.id.to_string());
    let disputed = [
        note("alpha", "client uses port 9010".into()),
        note("alpha", "client uses port 9020".into()),
    ];
    let key = rb_types::RequestKey::new("client-port".into(), b"port").unwrap();
    let at = chrono::Utc::now();
    store
        .insert_memory_keyed(&disputed[0], None, None, &key, at.timestamp())
        .unwrap();
    store.insert_memory(&disputed[1], None).unwrap();
    store
        .add_link(&rb_types::MemoryLink {
            source_id: disputed[0].id.clone(),
            target_id: disputed[1].id.clone(),
            link_type: rb_types::LinkType::Contradicts,
            strength: 1.0,
            reason: "inconsistent port".into(),
            created_at: at,
        })
        .unwrap();
    ids.extend(disputed.iter().map(|m| m.id.to_string()));
    for i in 0..1497 {
        let m = note("alpha", format!("snapshot row {i}"));
        store.insert_memory(&m, None).unwrap();
        ids.push(m.id.to_string());
    }
    ids.sort();
    store
        .insert_memory(&note("beta", "private foreign row".into()), None)
        .unwrap();
    let export = json(cli(&db, "alpha").args(["export", "--format", "json"]));
    assert_eq!(export["count"], 1501);
    assert_eq!(
        export["memories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ids
    );
    let filtered =
        json(cli(&db, "alpha").args(["export", "--format", "json", "--tags", "boundary"]));
    assert_eq!(filtered["count"], 1);
    assert_eq!(filtered["memories"][0]["content"], big.content);
    for format in ["markdown", "csv"] {
        let out = cli(&db, "alpha")
            .args(["export", "--format", format])
            .output()
            .unwrap();
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains(&big.id.to_string()) && !text.contains("private foreign row"));
        assert_eq!(text.contains(&big.content), format == "markdown");
    }
    // A second real WAL connection commits after the reader has selected its
    // cut. Exercise the exact same stream and decoder as CLI publication.
    let pinned = rb_store::SnapshotReader::open(&db).unwrap();
    let late = note("alpha", "late arrival".into());
    store.insert_memory(&late, None).unwrap();
    let copy = dir.path().join("concurrent.json");
    let mut file = fs::File::create(&copy).unwrap();
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .unwrap();
    let ns = Namespace::Project("alpha".into());
    assert_eq!(
        pinned
            .write_recovery(&ns, std::io::BufWriter::new(&mut file))
            .unwrap(),
        1502
    );
    drop(pinned);
    drop(file);
    let wal_before = fs::metadata(dir.path().join("source.db-wal"))
        .unwrap()
        .len();
    let started = std::time::Instant::now();
    let backup = json(cli(&db, "alpha").arg("backup"));
    eprintln!(
        "backup elapsed={:?} bytes={} WAL={}",
        started.elapsed(),
        fs::metadata(backup["path"].as_str().unwrap())
            .unwrap()
            .len(),
        fs::metadata(dir.path().join("source.db-wal"))
            .unwrap()
            .len()
    );
    assert_eq!(backup["memories"], 1503);
    assert_eq!(
        wal_before,
        fs::metadata(dir.path().join("source.db-wal"))
            .unwrap()
            .len()
    );
    assert_eq!(
        fs::metadata(backup["path"].as_str().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let path = copy.to_str().unwrap();
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let target = dir.path().join("target.db");
    let preview = json(cli(&target, "alpha").args(["restore", "--recovery", path, "--dry-run"]));
    assert_eq!(preview["new"], 1502);
    assert!(!target.exists());
    assert!(!cli(&target, "beta")
        .args(["restore", "--recovery", path])
        .status()
        .unwrap()
        .success());
    assert!(!target.exists());
    for expected in [1502, 0] {
        let result = json(cli(&target, "alpha").args(["restore", "--recovery", path]));
        assert_eq!(result["new"], expected);
        assert_eq!(result["identical"], 1502 - expected);
    }
    assert!(!dir.path().join("runtime/test.sock").exists());
    let recovered = SqliteStore::open_with_model(&target, 512, "deterministic").unwrap();
    for id in [&old.id, &big.id] {
        assert_eq!(
            recovered.get_memory(id).unwrap(),
            store.get_memory(id).unwrap()
        );
    }
    assert!(recovered
        .list(&Namespace::Project("beta".into()), None, 1)
        .unwrap()
        .is_empty());
    let restored = json(cli(&target, "alpha").args(["export", "--format", "json"]));
    assert_eq!(restored["memories"], export["memories"]);
    assert!(recovered.get_memory(&late.id).unwrap().is_none());
    assert_eq!(
        recovered
            .request_record(&ns, "client-port", at.timestamp())
            .unwrap()
            .unwrap()
            .memory_id,
        disputed[0].id
    );
    for m in &disputed {
        assert!(restored["memories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == m.id.to_string() && v["contested"] == true));
    }
    drop(recovered);
    let incompatible = dir.path().join("mismatch.db");
    drop(SqliteStore::open_with_model(&incompatible, 512, "other-model").unwrap());
    assert!(!cli(&incompatible, "alpha")
        .args(["restore", "--recovery", path])
        .output()
        .unwrap()
        .status
        .success());
    let link = dir.path().join("link.json");
    std::os::unix::fs::symlink(path, &link).unwrap();
    assert!(!cli(&target, "alpha")
        .args(["restore", "--recovery"])
        .arg(link)
        .output()
        .unwrap()
        .status
        .success());
    let preview = json(cli(&target, "alpha").args(["restore", "--recovery", path, "--dry-run"]));
    assert_eq!(preview["identical"], 1502);
    let server = Reap(cli(&target, "alpha").arg("serve").spawn().unwrap());
    let socket = dir.path().join("runtime/test.sock");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(&socket).is_err() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let review = json(cli(&target, "alpha").arg("review"));
    assert!(review["items"].as_array().unwrap().iter().any(|item| {
        let members = item["members"].as_array().unwrap();
        disputed
            .iter()
            .all(|m| members.iter().any(|v| v["id"] == m.id.to_string()))
    }));
    let choices = json(cli(&target, "alpha").args(["choices", "--choice-key", "ledgerdomains"]));
    let detail = json(cli(&target, "alpha").args(["get", &decision.id.to_string()]));
    let history = json(cli(&target, "alpha").args(["history", &old.id.to_string()]));
    let mut mcp = cli(&target, "alpha")
        .arg("mcp")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let mut stdin = mcp.stdin.take().unwrap();
        writeln!(stdin,"{}",serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}})).unwrap();
        for (id, name, args) in [
            (2, "context", serde_json::json!({})),
            (
                3,
                "recall",
                serde_json::json!({"query":"ledgerdomains serialized writes"}),
            ),
        ] {
            writeln!(stdin,"{}",serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
        }
    }
    let replies = mcp.wait_with_output().unwrap();
    drop(server);
    assert_eq!(choices[0]["id"], decision.id.to_string());
    assert_eq!(detail["trust_class"], "human_confirmed");
    assert_eq!(history["chain"][0]["archived"], true);
    let responses: Vec<Value> = std::str::from_utf8(&replies.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    for id in [2, 3] {
        let result = responses.iter().find(|r| r["id"] == id).unwrap()["result"].to_string();
        assert!(result.contains(&decision.id.to_string()), "{result}");
        assert!(!result.contains(&big.id.to_string()) && !result.contains(&old.id.to_string()));
    }
}

#[test]
fn recovery_rejects_orphan_sidecars_and_portable_tag_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.db");
    let target = dir.path().join("target.db");
    let store = SqliteStore::open_with_model(&source, 512, "deterministic").unwrap();
    store
        .insert_memory(&note("alpha", "recover me".into()), None)
        .unwrap();
    let backup = json(cli(&source, "alpha").arg("backup"));
    let path = backup["path"].as_str().unwrap();
    let restore = || {
        let mut cmd = cli(&target, "alpha");
        cmd.args(["restore", "--recovery", path]);
        cmd
    };
    let out = restore().args(["--tags", "extra"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("--tags") && error.contains("--recovery"),
        "{error}"
    );
    assert!(!target.exists());
    for name in ["target.db-wal", "target.db-shm"] {
        let sidecar = dir.path().join(name);
        fs::write(&sidecar, b"untouched").unwrap();
        for preview in [true, false] {
            let mut cmd = restore();
            if preview {
                cmd.arg("--dry-run");
            }
            let out = cmd.output().unwrap();
            assert!(!out.status.success());
            let error = String::from_utf8_lossy(&out.stderr);
            assert!(error.contains("orphan sidecar"), "{error}");
            assert!(!target.exists());
            assert_eq!(fs::read(&sidecar).unwrap(), b"untouched");
        }
        fs::remove_file(sidecar).unwrap();
    }
    assert_eq!(json(&mut restore())["new"], 1);
}

#[test]
fn interrupted_recovery_leaves_no_partial_target_and_allows_retry() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.db");
    let dest = dir.path().join("target.db");
    let store = SqliteStore::open_with_model(&source, 512, "deterministic").unwrap();
    let m = note("alpha", "recover me".into());
    store.insert_memory(&m, None).unwrap();
    let backup = json(cli(&source, "alpha").arg("backup"));
    let path = backup["path"].as_str().unwrap();
    let target = SqliteStore::open_with_model(&dest, 512, "deterministic").unwrap();
    let conn = rusqlite::Connection::open(&dest).unwrap();
    // Keep the writer in the final audit insert until interrupted. A competing
    // immediate transaction signals exactly when recovery owns the writer.
    conn.execute_batch("CREATE TRIGGER hold_recovery BEFORE INSERT ON memory_oplog WHEN NEW.op='recovery' BEGIN SELECT sum(x) FROM (WITH RECURSIVE ticks(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM ticks WHERE x<1000000000) SELECT x FROM ticks); END;").unwrap();
    conn.busy_timeout(std::time::Duration::ZERO).unwrap();
    let mut child = Reap(
        cli(&dest, "alpha")
            .args(["restore", "--recovery", path])
            .spawn()
            .unwrap(),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        assert!(std::time::Instant::now() < deadline && child.0.try_wait().unwrap().is_none());
        match conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK;") {
            Ok(()) => std::thread::sleep(std::time::Duration::from_millis(2)),
            Err(e) => {
                assert_eq!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy)
                );
                break;
            }
        }
    }
    let alias = dir.path().join("alias.db");
    fs::hard_link(&dest, &alias).unwrap();
    let competing = cli(&alias, "alpha")
        .args(["restore", "--recovery", path])
        .output()
        .unwrap();
    assert!(!competing.status.success());
    assert!(String::from_utf8_lossy(&competing.stderr).contains("already admitted"));
    drop(child);
    assert!(target.get_memory(&m.id).unwrap().is_none());
    assert_eq!(target.last_oplog_seq().unwrap(), 0);
    conn.execute_batch("DROP TRIGGER hold_recovery").unwrap();
    drop(conn);
    drop(target);
    for expected in [1, 0] {
        assert_eq!(
            json(cli(&dest, "alpha").args(["restore", "--recovery", path]))["new"],
            expected
        );
    }
}

#[test]
fn purged_foreign_link_is_rejected_before_output_or_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("source.db");
    let store = SqliteStore::open_with_model(&db, 512, "deterministic").unwrap();
    let local = note("alpha", "local decision".into());
    let mut foreign = note("beta", "foreign evidence".into());
    foreign.importance = 2;
    store.insert_memory(&local, None).unwrap();
    store.insert_memory(&foreign, None).unwrap();
    let prior = json(cli(&db, "alpha").arg("backup"));
    let path = Path::new(prior["path"].as_str().unwrap());
    let bytes = fs::read(path).unwrap();
    store
        .add_link(&rb_types::MemoryLink {
            source_id: local.id.clone(),
            target_id: foreign.id.clone(),
            link_type: rb_types::LinkType::Extends,
            strength: 1.0,
            reason: "evidence".into(),
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let policy = rb_types::RetentionPolicy {
        enabled: true,
        max_age_days: Some(1),
        ..Default::default()
    };
    let (outcome, _) = store
        .retention_sweep(
            &foreign.namespace,
            &policy,
            rb_types::ForgetMode::Hard,
            chrono::Utc::now() + chrono::Duration::days(2),
        )
        .unwrap();
    assert_eq!(outcome.purged, 1);
    let mut output = Vec::new();
    let error = rb_store::SnapshotReader::open(&db)
        .unwrap()
        .write_recovery(&local.namespace, &mut output)
        .unwrap_err();
    assert!(output.is_empty());
    assert!(error.to_string().contains("historical reference"));
    assert!(!error.to_string().contains(&foreign.id.to_string()));
    let failed = cli(&db, "alpha")
        .args(["backup", "--retention", "1"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(!String::from_utf8_lossy(&failed.stderr).contains(&foreign.id.to_string()));
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn backup_list_follows_dangling_relative_and_absolute_database_links() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    fs::create_dir(&data).unwrap();
    let target = data.join("brain.db");
    drop(SqliteStore::open_with_model(&target, 512, "deterministic").unwrap());
    let absolute = dir.path().join("absolute.db");
    let relative = dir.path().join("relative.db");
    let chained = dir.path().join("chained.db");
    symlink(&target, &absolute).unwrap();
    symlink("data/brain.db", &relative).unwrap();
    symlink("relative.db", &chained).unwrap();
    let backup = json(cli(&relative, "alpha").arg("backup"));
    json(cli(&relative, "beta").arg("backup"));
    fs::rename(&target, data.join("lost")).unwrap();
    for alias in [&relative, &absolute, &chained] {
        let listed = json(cli(alias, "alpha").args(["backup", "--list"]));
        let entries = listed["backups"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["path"], backup["path"]);
        assert_eq!(entries[0]["kind"], "recovery-v2");
        assert!(alias.is_symlink() && !target.exists());
    }
}

#[test]
fn backup_list_sorts_formats_incarnations_and_legacy_files_together() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let save = |format: &str| {
        let report = json(cli(&db, "alpha").args(["backup", "--format", format]));
        std::path::PathBuf::from(report["path"].as_str().unwrap())
    };
    drop(SqliteStore::open_with_model(&db, 512, "deterministic").unwrap());
    let recovery = save("json");
    let markdown = save("markdown");
    fs::rename(&db, dir.path().join("previous.db")).unwrap();
    drop(SqliteStore::open_with_model(&db, 512, "deterministic").unwrap());
    let csv = save("csv");
    let legacy = dir
        .path()
        .join("backups/backup-20260702T210230.123456789.json");
    fs::write(&legacy, "legacy").unwrap();
    let expected = [markdown, csv, legacy, recovery];
    for (i, path) in expected.iter().rev().enumerate() {
        fs::File::open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(100 + i as u64))
            .unwrap();
    }
    let list = json(cli(&db, "alpha").args(["backup", "--list"]));
    let paths: Vec<_> = list["backups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| Path::new(item["path"].as_str().unwrap()))
        .collect();
    assert_eq!(paths, expected);
}

#[test]
fn backup_without_retention_never_opens_previous_portable_files() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    drop(SqliteStore::open_with_model(&db, 512, "deterministic").unwrap());
    for format in ["markdown", "csv"] {
        let save = || json(cli(&db, "alpha").args(["backup", "--format", format]));
        let first = save();
        let prior = Path::new(first["path"].as_str().unwrap());
        // A private_file read would reject this mode, even for a privileged test runner.
        fs::set_permissions(prior, fs::Permissions::from_mode(0o644)).unwrap();
        let next = save();
        assert_ne!(next["path"], first["path"]);
        assert!(prior.is_file());
        fs::set_permissions(prior, fs::Permissions::from_mode(0o600)).unwrap();
        let rotated =
            json(cli(&db, "alpha").args(["backup", "--format", format, "--retention", "1"]));
        assert_eq!(rotated["pruned"], 2);
        assert!(!prior.exists() && !Path::new(next["path"].as_str().unwrap()).exists());
    }
}

#[test]
fn retention_and_damage_preserve_previous_copies() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.db");
    drop(SqliteStore::open_with_model(&db, 512, "deterministic").unwrap());
    let backup = |ns: &str| {
        json(cli(&db, ns).args(["backup", "--retention", "1"]))["path"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let beta = backup("beta");
    let first = backup("alpha");
    assert!(!cli(&db, "alpha")
        .args(["backup", "--retention", "0"])
        .status()
        .unwrap()
        .success());
    assert!(Path::new(&first).exists());
    let copied = dir.path().join("copy.db");
    fs::copy(&db, &copied).unwrap();
    let other = json(cli(&copied, "alpha").args(["backup", "--retention", "1"]));
    let bucket = Path::new(&first).parent().unwrap();
    let legacy = bucket
        .parent()
        .unwrap()
        .join("backup-20260702T210230.123456789.json");
    fs::write(&legacy, "legacy file").unwrap();
    let temp = bucket.join("backup-00000000000000000001.json.tmp");
    fs::write(&temp, "unfinished").unwrap();
    let alias = bucket.join("backup-00000000000000000002.json");
    std::os::unix::fs::symlink(&beta, &alias).unwrap();
    let held = fs::File::open(bucket).unwrap();
    held.lock().unwrap();
    let mut interrupted = cli(&db, "alpha")
        .args(["backup", "--retention", "1"])
        .spawn()
        .unwrap();
    interrupted.kill().unwrap();
    interrupted.wait().unwrap();
    drop(held);
    assert!(Path::new(&first).exists());
    let current = backup("alpha");
    assert!(
        Path::new(&current).exists() && Path::new(&beta).exists() && !Path::new(&first).exists()
    );
    assert!(
        Path::new(other["path"].as_str().unwrap()).exists() && temp.exists() && alias.is_symlink()
    );
    let list = json(cli(&db, "alpha").args(["backup", "--list"]));
    let listed = list["backups"].as_array().unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed
        .iter()
        .any(|item| item["path"] == legacy.to_str().unwrap() && item["kind"] == "legacy-unscoped"));
    assert_eq!(fs::read(&legacy).unwrap(), b"legacy file");
    let portable = json(cli(&db, "alpha").args(["backup", "--format", "csv"]));
    let portable = Path::new(portable["path"].as_str().unwrap());
    let unrelated = portable
        .parent()
        .unwrap()
        .join("backup-00000000000000000001.csv");
    fs::write(&unrelated, "unrelated").unwrap();
    fs::set_permissions(&unrelated, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(portable, "damaged").unwrap();
    json(cli(&db, "alpha").args(["backup", "--format", "csv", "--retention", "1"]));
    assert!(unrelated.exists() && portable.exists());
    fs::rename(&db, dir.path().join("lost")).unwrap();
    let discovered = json(cli(&db, "alpha").args(["backup", "--list"]));
    assert!(discovered["backups"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["path"] == current && b["kind"] == "recovery-v2"));
    assert!(!db.exists());
    let mut data = fs::read(&current).unwrap();
    data.truncate(data.len() - 10);
    fs::write(&current, data).unwrap();
    let target = dir.path().join("target.db");
    assert!(!cli(&target, "alpha")
        .args(["restore", "--recovery", &current])
        .status()
        .unwrap()
        .success());
    assert!(!target.exists());
}
