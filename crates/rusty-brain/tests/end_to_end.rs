//! End-to-end: start the real binary's daemon on a temp socket+DB, then run
//! `remember` and `recall` through the built binary; assert the content returns.
//! Uses the offline DeterministicProvider (VOYAGE_API_KEY is cleared), so CI
//! never contacts a live embedding API.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use assert_cmd::cargo::cargo_bin;
use predicates::prelude::*;
use predicates::Predicate;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[path = "support/abstention.rs"]
mod abstention;

#[tokio::test]
async fn abstain_threshold_foreground_serve() {
    abstention::run_cases(
        |command, socket| {
            let guard = Reap(command.stdout(Stdio::null()).spawn().unwrap());
            assert!(wait_for_socket(socket, Duration::from_secs(10)));
            guard
        },
        true,
    )
    .await;
}

/// Owns the spawned daemon process and reaps it on drop (kill + wait), even if a
/// later assertion panics and unwinds the test.
struct Reap(Child);

impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Block until `path` accepts connections or the deadline passes.
fn wait_for_socket(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

fn spawn_daemon(exe: &Path, socket: &Path, db: &Path, config_home: &Path) -> Reap {
    Reap(
        Command::new(exe)
            .arg("serve")
            .env("RUSTY_BRAIN_SOCKET", socket)
            .env("RUSTY_BRAIN_DB", db)
            .env("XDG_CONFIG_HOME", config_home)
            .env_remove("VOYAGE_API_KEY")
            .env("RUST_LOG", "warn")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn daemon"),
    )
}

fn cli(exe: &Path, socket: &Path, db: &Path, config_home: &Path, namespace: &str) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env("RUSTY_BRAIN_SOCKET", socket)
        .env("RUSTY_BRAIN_DB", db)
        .env("XDG_CONFIG_HOME", config_home)
        .env("RUSTY_BRAIN_NAMESPACE", namespace)
        .env_remove("VOYAGE_API_KEY");
    cmd
}

fn db_family_contains(db: &Path, needle: &[u8]) -> bool {
    let Some(parent) = db.parent() else {
        return false;
    };
    let Some(file_name) = db.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if !name.starts_with(file_name) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.windows(needle.len()).any(|w| w == needle) {
            return true;
        }
    }
    false
}

#[test]
fn remember_then_recall_round_trips_through_the_binary() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");

    let _reap = Reap(
        Command::new(&exe)
            .arg("serve")
            .env("RUSTY_BRAIN_SOCKET", &socket)
            .env("RUSTY_BRAIN_DB", &db)
            // Isolate from any real user config file (C1): empty tempdir => defaults.
            .env("XDG_CONFIG_HOME", dir.path())
            .env_remove("VOYAGE_API_KEY")
            .env("RUST_LOG", "warn")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn daemon"),
    );

    assert!(
        wait_for_socket(&socket, Duration::from_secs(10)),
        "daemon socket never appeared at {}",
        socket.display()
    );

    let remember = Command::new(&exe)
        .args(["remember", "always use one database and one transaction"])
        .args(["--type", "architecture_decision", "--importance", "9"])
        .env("RUSTY_BRAIN_SOCKET", &socket)
        .env("RUSTY_BRAIN_DB", &db)
        // Isolate from any real user config file (C1): empty tempdir => defaults.
        .env("XDG_CONFIG_HOME", dir.path())
        .env_remove("VOYAGE_API_KEY")
        .output()
        .expect("run remember");
    assert!(
        remember.status.success(),
        "remember failed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&remember.stdout),
        String::from_utf8_lossy(&remember.stderr)
    );

    let recall = Command::new(&exe)
        .args(["recall", "one database transaction", "--limit", "10"])
        .env("RUSTY_BRAIN_SOCKET", &socket)
        .env("RUSTY_BRAIN_DB", &db)
        // Isolate from any real user config file (C1): empty tempdir => defaults.
        .env("XDG_CONFIG_HOME", dir.path())
        .env_remove("VOYAGE_API_KEY")
        .output()
        .expect("run recall");
    assert!(
        recall.status.success(),
        "recall failed: stderr={:?}",
        String::from_utf8_lossy(&recall.stderr)
    );
    let stdout = String::from_utf8_lossy(&recall.stdout);
    let found = predicate::str::contains("one database and one transaction");
    assert!(
        found.eval(&stdout),
        "recalled output did not contain the remembered content; got: {stdout}"
    );
}

// PRD 2026-07-02 search-filter parity: the new recall/list filter flags flow
// through the built binary to the daemon and change which rows come back.
#[test]
fn filter_flags_flow_through_the_binary() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let config_home = dir.path();

    let _reap = spawn_daemon(&exe, &socket, &db, config_home);
    assert!(
        wait_for_socket(&socket, Duration::from_secs(10)),
        "daemon socket never appeared at {}",
        socket.display()
    );

    let run = |args: &[&str]| {
        let out = cli(&exe, &socket, &db, config_home, "filter-e2e")
            .args(args)
            .output()
            .expect("run cli");
        assert!(
            out.status.success(),
            "{args:?} failed: stderr={:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    run(&[
        "remember",
        "the flagship decision content",
        "--importance",
        "9",
        "--tags",
        "core",
    ]);
    let low_out = run(&[
        "--json",
        "remember",
        "the low priority scratch content",
        "--importance",
        "3",
        "--tags",
        "scratch",
    ]);
    // Parse the machine-readable output as JSON (the `--json` contract is
    // `{"id":"<uuid>"}`) instead of scanning for a quoted UUID shape.
    let low_id = serde_json::from_str::<serde_json::Value>(low_out.trim())
        .expect("remember --json must print valid JSON")["id"]
        .as_str()
        .expect("remember --json output must carry a string `id`")
        .to_string();

    // Importance range on list.
    let stdout = run(&["list", "--min-importance", "8"]);
    assert!(stdout.contains("flagship decision"), "got: {stdout}");
    assert!(!stdout.contains("low priority"), "got: {stdout}");

    // Source filter: both rows were written by the CLI surface.
    let stdout = run(&["list", "--source", "cli"]);
    assert!(stdout.contains("flagship decision") && stdout.contains("low priority"));
    let stdout = run(&["list", "--source", "hook"]);
    assert!(
        !stdout.contains("flagship decision") && !stdout.contains("low priority"),
        "no row was written by a hook; got: {stdout}"
    );

    // Date window: an --until far in the past excludes everything.
    let stdout = run(&["list", "--until", "2000-01-01"]);
    assert!(!stdout.contains("content"), "got: {stdout}");

    // Recall accepts the same flags (importance range narrows the hits).
    let stdout = run(&["recall", "content", "--min-importance", "8"]);
    assert!(stdout.contains("flagship decision"), "got: {stdout}");
    assert!(!stdout.contains("low priority"), "got: {stdout}");

    // Composition: source + importance + since.
    let stdout = run(&[
        "list",
        "--source",
        "cli",
        "--min-importance",
        "8",
        "--since",
        "2000-01-01",
    ]);
    assert!(stdout.contains("flagship decision") && !stdout.contains("low priority"));

    // Archived state: delete one, then reach it only via --archived.
    run(&["delete", &low_id]);
    let stdout = run(&["list"]);
    assert!(!stdout.contains("low priority"), "got: {stdout}");
    let stdout = run(&["list", "--archived"]);
    assert!(
        stdout.contains("low priority") && !stdout.contains("flagship decision"),
        "--archived must list ONLY archived rows; got: {stdout}"
    );
    let stdout = run(&["recall", "content", "--archived"]);
    assert!(
        stdout.contains("low priority") && !stdout.contains("flagship decision"),
        "recall --archived must reach archived rows via keyword; got: {stdout}"
    );
}

#[test]
fn remember_batch_bulk_loads_lines_from_stdin() {
    use std::io::Write as _;

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");

    let _reap = Reap(
        Command::new(&exe)
            .arg("serve")
            .env("RUSTY_BRAIN_SOCKET", &socket)
            .env("RUSTY_BRAIN_DB", &db)
            .env("XDG_CONFIG_HOME", dir.path())
            .env_remove("VOYAGE_API_KEY")
            .env("RUST_LOG", "warn")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn daemon"),
    );
    assert!(
        wait_for_socket(&socket, Duration::from_secs(10)),
        "daemon socket never appeared at {}",
        socket.display()
    );

    // Three facts plus a blank line (which the batch loop must skip), all stored
    // over a SINGLE process invocation / daemon connection.
    let facts = "the cache eviction policy is lru\n\nthe internal metrics port is 9847\nthe retry budget is three attempts\n";
    let mut child = Command::new(&exe)
        .args(["--json", "remember", "--batch", "--importance", "6"])
        .env("RUSTY_BRAIN_SOCKET", &socket)
        .env("RUSTY_BRAIN_DB", &db)
        .env("XDG_CONFIG_HOME", dir.path())
        .env_remove("VOYAGE_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn batch remember");
    child
        .stdin
        .take()
        .expect("batch stdin")
        .write_all(facts.as_bytes())
        .expect("write batch facts");
    let batch = child.wait_with_output().expect("wait batch remember");
    assert!(
        batch.status.success(),
        "batch remember failed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&batch.stdout),
        String::from_utf8_lossy(&batch.stderr)
    );
    // The blank line is skipped, so exactly three facts are stored.
    let report: serde_json::Value =
        serde_json::from_slice(&batch.stdout).expect("batch --json stdout is an object");
    assert_eq!(
        report["count"].as_u64(),
        Some(3),
        "batch should report 3 stored facts (blank line skipped); got {}",
        String::from_utf8_lossy(&batch.stdout)
    );

    // A fact buried in the batch is retrievable.
    let recall = Command::new(&exe)
        .args(["recall", "internal metrics port", "--limit", "10"])
        .env("RUSTY_BRAIN_SOCKET", &socket)
        .env("RUSTY_BRAIN_DB", &db)
        .env("XDG_CONFIG_HOME", dir.path())
        .env_remove("VOYAGE_API_KEY")
        .output()
        .expect("run recall");
    assert!(
        recall.status.success(),
        "recall failed: stderr={:?}",
        String::from_utf8_lossy(&recall.stderr)
    );
    let stdout = String::from_utf8_lossy(&recall.stdout);
    assert!(
        predicate::str::contains("9847").eval(&stdout),
        "recall did not surface a batch-loaded fact; got: {stdout}"
    );
}

#[test]
fn init_seeds_deduplicates_redacts_and_undoes_project_context() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join("docs")).unwrap();
    let secret = "AKIAABCDEFGHIJKLMNOP";
    std::fs::write(
        project.join("README.md"),
        format!("# Demo\n\nThe durable storage decision is sqlite vec. Secret {secret}\n"),
    )
    .unwrap();
    std::fs::write(
        project.join("CLAUDE.md"),
        "# Policy\nNever commit secrets.\n",
    )
    .unwrap();
    std::fs::write(
        project.join("docs").join("adr-storage.md"),
        "# Storage ADR\nWe adopted sqlite-vec for local-first memory retrieval.\n",
    )
    .unwrap();
    std::fs::write(
        project.join("docs").join("usage.md"),
        "# Usage\nRun rusty-brain init before the first session.\n",
    )
    .unwrap();
    std::fs::write(
        project.join("docs").join("constraints.md"),
        "# Constraints\nThe daemon remains local-first and per-user.\n",
    )
    .unwrap();

    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(
        wait_for_socket(&socket, Duration::from_secs(10)),
        "daemon socket never appeared at {}",
        socket.display()
    );

    let init = cli(&exe, &socket, &db, dir.path(), "init-e2e")
        .current_dir(&project)
        .args(["--json", "init", "--yes"])
        .output()
        .expect("run init");
    assert!(
        init.status.success(),
        "init failed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&init.stdout),
        String::from_utf8_lossy(&init.stderr)
    );
    let first: serde_json::Value = serde_json::from_slice(&init.stdout).unwrap();
    let batch = first["batch"].as_str().unwrap().to_string();
    assert!(
        first["new"].as_u64().unwrap_or(0) >= 5,
        "init should seed well-known files + docs: {}",
        String::from_utf8_lossy(&init.stdout)
    );
    assert!(
        !db_family_contains(&db, secret.as_bytes()),
        "planted secret must be redacted before reaching sqlite files"
    );

    let recall = cli(&exe, &socket, &db, dir.path(), "init-e2e")
        .current_dir(&project)
        .args(["recall", "durable storage decision", "--limit", "10"])
        .output()
        .expect("run recall");
    assert!(recall.status.success());
    let stdout = String::from_utf8_lossy(&recall.stdout);
    assert!(
        stdout.contains("sqlite vec") || stdout.contains("sqlite-vec"),
        "recall should surface seeded context; got: {stdout}"
    );

    let second = cli(&exe, &socket, &db, dir.path(), "init-e2e")
        .current_dir(&project)
        .args(["--json", "init", "--yes"])
        .output()
        .expect("run init second time");
    assert!(second.status.success());
    let second_report: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(
        second_report["new"].as_u64(),
        Some(0),
        "second init should be idempotent: {}",
        String::from_utf8_lossy(&second.stdout)
    );

    let undo = cli(&exe, &socket, &db, dir.path(), "init-e2e")
        .current_dir(&project)
        .args(["--json", "init", "--undo", &batch])
        .output()
        .expect("undo init batch");
    assert!(
        undo.status.success(),
        "undo failed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&undo.stdout),
        String::from_utf8_lossy(&undo.stderr)
    );

    let recall_after_undo = cli(&exe, &socket, &db, dir.path(), "init-e2e")
        .current_dir(&project)
        .args(["recall", "durable storage decision", "--limit", "10"])
        .output()
        .expect("recall after undo");
    assert!(recall_after_undo.status.success());
    let stdout = String::from_utf8_lossy(&recall_after_undo.stdout);
    assert!(
        !stdout.contains("sqlite vec") && !stdout.contains("sqlite-vec"),
        "undo should remove the seeded batch from recall; got: {stdout}"
    );
}

#[test]
fn import_dry_run_prints_plan_and_stores_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let source = project.join("seed.md");
    std::fs::write(
        &source,
        "# Dry Run Seed\nThe dry-run-only sentinel is never stored.\n",
    )
    .unwrap();

    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));

    let dry_run = cli(&exe, &socket, &db, dir.path(), "import-dry-run-e2e")
        .current_dir(&project)
        .args(["--json", "import", source.to_str().unwrap(), "--dry-run"])
        .output()
        .expect("run import dry-run");
    assert!(
        dry_run.status.success(),
        "dry-run failed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&dry_run.stdout),
        String::from_utf8_lossy(&dry_run.stderr)
    );
    let plan: serde_json::Value = serde_json::from_slice(&dry_run.stdout).unwrap();
    assert_eq!(plan["planned"].as_u64(), Some(1));

    let recall = cli(&exe, &socket, &db, dir.path(), "import-dry-run-e2e")
        .current_dir(&project)
        .args(["recall", "dry-run-only sentinel", "--limit", "10"])
        .output()
        .expect("recall dry-run sentinel");
    assert!(recall.status.success());
    let stdout = String::from_utf8_lossy(&recall.stdout);
    // An empty corpus serves no hits — which, since #62, renders as either
    // the plain empty state or an abstention with `no_candidates`. Both
    // prove the dry run stored nothing; neither contains the imported text.
    assert!(
        stdout.contains("No stored memories match") || stdout.contains("abstained (no_candidates)"),
        "dry-run must not store the imported text; got: {stdout}"
    );
    assert!(
        !stdout.contains("dry-run-only sentinel content"),
        "the imported text must never surface; got: {stdout}"
    );
}

#[test]
fn export_then_restore_round_trips_and_redacts() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(
        wait_for_socket(&socket, Duration::from_secs(10)),
        "daemon socket never appeared at {}",
        socket.display()
    );

    // Plant a secret in memory content via the import path (which redacts
    // client-side before the wire/store, so the DB has the redacted form).
    let secret = "AKIAABCDEFGHIJKLMNOP";
    let mut import_child = cli(&exe, &socket, &db, dir.path(), "export-e2e")
        .args([
            "import",
            "-",
            "--type",
            "architecture_decision",
            "--importance",
            "9",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn import");
    use std::io::Write as _;
    import_child
        .stdin
        .take()
        .expect("import stdin")
        .write_all(
            format!(
                "# Storage Decision\nThe durable storage decision is sqlite-wal. Key {secret}\n"
            )
            .as_bytes(),
        )
        .expect("write import stdin");
    let import_out = import_child.wait_with_output().expect("wait import");
    assert!(
        import_out.status.success(),
        "import failed: stderr={:?}",
        String::from_utf8_lossy(&import_out.stderr)
    );

    // Export as JSON.
    let export = cli(&exe, &socket, &db, dir.path(), "export-e2e")
        .args(["--json", "export", "--format", "json"])
        .output()
        .expect("run export");
    assert!(
        export.status.success(),
        "export failed: stderr={:?}",
        String::from_utf8_lossy(&export.stderr)
    );
    let export_text = String::from_utf8_lossy(&export.stdout);
    let parsed: serde_json::Value = serde_json::from_str(&export_text).expect("export is JSON");
    assert!(
        parsed["count"].as_u64().unwrap_or(0) >= 1,
        "export should have at least one memory: {export_text}"
    );
    // The planted secret must be redacted at rest, so the export must not
    // contain it.
    assert!(
        !export_text.contains(secret),
        "export leaked secret: {export_text}"
    );

    // Restore (into the same namespace). Dedup should skip all items since
    // the content is already stored.
    let restore = cli(&exe, &socket, &db, dir.path(), "export-e2e")
        .args(["--json", "restore", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn restore");
    let mut child = restore;
    child
        .stdin
        .take()
        .expect("restore stdin")
        .write_all(export_text.as_bytes())
        .expect("write export to restore stdin");
    let restore_out = child.wait_with_output().expect("wait restore");
    assert!(
        restore_out.status.success(),
        "restore failed: stderr={:?}",
        String::from_utf8_lossy(&restore_out.stderr)
    );
    let restore_report: serde_json::Value =
        serde_json::from_slice(&restore_out.stdout).expect("restore --json stdout is an object");
    assert_eq!(
        restore_report["skipped_duplicate"].as_u64(),
        Some(parsed["count"].as_u64().unwrap()),
        "restore should skip all as duplicates (idempotent): {}",
        String::from_utf8_lossy(&restore_out.stdout)
    );

    // Recall still works.
    let recall = cli(&exe, &socket, &db, dir.path(), "export-e2e")
        .args(["recall", "durable storage decision", "--limit", "10"])
        .output()
        .expect("run recall");
    assert!(recall.status.success());
    let stdout = String::from_utf8_lossy(&recall.stdout);
    assert!(
        stdout.contains("sqlite-wal") || stdout.contains("sqlite"),
        "recall should surface the exported/restored memory; got: {stdout}"
    );
    assert!(
        !stdout.contains(secret),
        "recall must not show the unredacted secret: {stdout}"
    );

    // Backup writes a timestamped file under the data dir.
    let backup = cli(&exe, &socket, &db, dir.path(), "export-e2e")
        .args(["--json", "backup"])
        .output()
        .expect("run backup");
    assert!(
        backup.status.success(),
        "backup failed: stderr={:?}",
        String::from_utf8_lossy(&backup.stderr)
    );
    let backup_report: serde_json::Value =
        serde_json::from_slice(&backup.stdout).expect("backup --json stdout is an object");
    let backup_path = backup_report["path"].as_str().expect("backup path in JSON");
    assert!(Path::new(backup_path).exists(), "backup file exists");
    let backup_content = std::fs::read_to_string(backup_path).unwrap();
    let live = cli(&exe, &socket, &db, dir.path(), "export-e2e")
        .args(["restore", "--recovery", backup_path])
        .output()
        .unwrap();
    assert!(
        !live.status.success(),
        "a live daemon must exclude recovery"
    );
    let other = dir.path().join("other.db");
    drop(rb_store::SqliteStore::open_with_model(&other, 512, "deterministic").unwrap());
    for args in [
        vec!["backup"],
        vec!["backup", "--list"],
        vec!["export"],
        vec!["restore", "--recovery", backup_path],
    ] {
        let mismatch = cli(&exe, &socket, &other, dir.path(), "export-e2e")
            .args(args)
            .output()
            .unwrap();
        assert!(!mismatch.status.success());
        assert!(String::from_utf8_lossy(&mismatch.stderr).contains("database differ"));
    }
    assert!(
        !backup_content.contains(secret),
        "backup file must not contain the secret"
    );
    // The daemon still owns the open database, but its pathname is gone.
    std::fs::rename(&db, dir.path().join("lost.db")).unwrap();
    assert!(std::os::unix::net::UnixStream::connect(&socket).is_ok());
    let list = cli(&exe, &socket, &db, dir.path(), "export-e2e")
        .args(["--json", "backup", "--list"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let listed: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(listed["backups"][0]["path"], backup_path);
    assert!(!db.exists());
}

#[test]
fn backup_rejects_same_site_copy_replacing_the_running_database() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime/rb.sock");
    let db = dir.path().join("rb.db");
    let copy = dir.path().join("copy.db");
    drop(rb_store::SqliteStore::open_with_model(&db, 512, "deterministic").unwrap());
    std::fs::copy(&db, &copy).unwrap();
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let command = || cli(&exe, &socket, &db, dir.path(), "live");
    let first = command().args(["--json", "backup"]).output().unwrap();
    assert!(first.status.success());
    let report: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    let prior = Path::new(report["path"].as_str().unwrap());
    std::fs::rename(copy, &db).unwrap();
    for args in [
        &["backup", "--retention", "1"][..],
        &["export", "--format", "json"],
    ] {
        let failed = command().args(args).output().unwrap();
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("database differ"));
    }
    assert!(prior.is_file());
    assert_eq!(
        std::fs::read_dir(prior.parent().unwrap()).unwrap().count(),
        1
    );
}

#[test]
fn stats_and_status_report_value_signals_through_the_binary() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));

    // Seed two memories and one helpful-feedback event.
    let remembered = cli(&exe, &socket, &db, dir.path(), "stats-e2e")
        .args(["--json", "remember", "alpha decision"])
        .output()
        .expect("run remember");
    assert!(remembered.status.success());
    let id = serde_json::from_slice::<serde_json::Value>(&remembered.stdout).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(cli(&exe, &socket, &db, dir.path(), "stats-e2e")
        .args(["remember", "beta pattern"])
        .output()
        .expect("run remember")
        .status
        .success());
    assert!(cli(&exe, &socket, &db, dir.path(), "stats-e2e")
        .args(["feedback", &id, "--kind", "helpful"])
        .output()
        .expect("run feedback")
        .status
        .success());

    // `stats --json`: the seeded distribution comes back, counts + ids only.
    let stats = cli(&exe, &socket, &db, dir.path(), "stats-e2e")
        .args(["--json", "stats", "--window-days", "7"])
        .output()
        .expect("run stats");
    assert!(
        stats.status.success(),
        "stats failed: stderr={:?}",
        String::from_utf8_lossy(&stats.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(parsed["stats"]["live"].as_u64(), Some(2));
    assert_eq!(parsed["stats"]["window_days"].as_u64(), Some(7));
    assert_eq!(parsed["stats"]["feedback"]["helpful"].as_u64(), Some(1));
    assert_eq!(parsed["stats"]["feedback"]["net"].as_i64(), Some(1));
    assert_eq!(parsed["provider_model"].as_str(), Some("deterministic"));
    assert_eq!(parsed["writer_alive"].as_bool(), Some(true));
    let text = String::from_utf8_lossy(&stats.stdout);
    assert!(
        !text.contains("alpha decision"),
        "stats must never leak memory content: {text}"
    );

    // Extended `status --json` (DOC-1): one health payload.
    let status = cli(&exe, &socket, &db, dir.path(), "stats-e2e")
        .args(["--json", "status"])
        .output()
        .expect("run status");
    assert!(status.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(parsed["ok"].as_bool(), Some(true));
    assert_eq!(parsed["writer_alive"].as_bool(), Some(true));
    assert_eq!(parsed["provider_model"].as_str(), Some("deterministic"));
    assert_eq!(parsed["db"]["file_mode"].as_str(), Some("0600"));
    assert_eq!(parsed["memories"]["live"].as_u64(), Some(2));
    assert_eq!(parsed["namespace"].as_str(), Some("project:stats-e2e"));
}

#[test]
fn doctor_healthy_system_exits_zero() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));

    let doctor = cli(&exe, &socket, &db, dir.path(), "doctor-e2e")
        .arg("doctor")
        .output()
        .expect("run doctor");
    let stdout = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        doctor.status.success(),
        "doctor must exit 0 on a healthy system; stdout={stdout} stderr={:?}",
        String::from_utf8_lossy(&doctor.stderr)
    );
    assert!(stdout.contains("no problems"), "{stdout}");
    // The offline fallback is active in this test env: warned, not failed.
    assert!(stdout.to_lowercase().contains("deterministic"), "{stdout}");
}

#[test]
fn doctor_fails_with_guidance_on_wrong_db_mode() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));

    // A completed round trip proves the daemon is fully initialized (writer
    // AND read pool opened — each open re-tightens the DB to 0600), so the
    // chmod below cannot race a late open that would undo it.
    assert!(cli(&exe, &socket, &db, dir.path(), "doctor-e2e")
        .args(["remember", "mode probe"])
        .output()
        .expect("run remember")
        .status
        .success());

    // Loosen the DB file mode behind the daemon's back.
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();

    let doctor = cli(&exe, &socket, &db, dir.path(), "doctor-e2e")
        .arg("doctor")
        .output()
        .expect("run doctor");
    let stdout = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        !doctor.status.success(),
        "doctor must exit non-zero on a world-readable DB; stdout={stdout}"
    );
    assert!(stdout.contains("db-file-mode"), "{stdout}");
    assert!(stdout.contains("0644"), "observed mode shown: {stdout}");
    assert!(
        stdout.contains(&format!("chmod 600 {}", db.display())),
        "actionable guidance shown: {stdout}"
    );
}

#[test]
fn doctor_fails_with_guidance_on_model_mismatch_against_db_meta() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");

    // A DB whose meta records a real embedding model, with NO daemon running:
    // serve would fail closed (W0.2), and doctor must diagnose exactly that.
    // (This env has no VOYAGE_API_KEY, so the expected provider is the
    // deterministic fallback — a mismatch with the recorded 'voyage-3'.)
    drop(rb_store::SqliteStore::open_with_model(&db, 8, "voyage-3").unwrap());

    let doctor = cli(&exe, &socket, &db, dir.path(), "doctor-e2e")
        .arg("doctor")
        .output()
        .expect("run doctor");
    let stdout = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        !doctor.status.success(),
        "doctor must exit non-zero on a model mismatch; stdout={stdout}"
    );
    assert!(stdout.contains("embedding-model"), "{stdout}");
    assert!(
        stdout.contains("voyage-3"),
        "the recorded model is named: {stdout}"
    );
    assert!(
        stdout.contains("--accept-model-change"),
        "guidance names the opt-in: {stdout}"
    );
}

#[test]
fn review_flow_lists_gates_and_applies_through_the_binary() {
    // PRD 2026-07-02 (contradiction/dedup review) through the real binary:
    // seed a contradiction and a near-dup pair, list the queue (dry-run,
    // zero writes), verify the piped --apply refusal without --yes, then
    // apply auto-merge-dups with --yes and assert the merge + history.
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let ns = "review-e2e";

    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(
        wait_for_socket(&socket, Duration::from_secs(10)),
        "daemon socket never appeared at {}",
        socket.display()
    );

    let remember_json = |text: &str| -> String {
        let out = cli(&exe, &socket, &db, dir.path(), ns)
            .args(["--json", "remember", text])
            .output()
            .expect("run remember");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("remember --json output");
        v["id"].as_str().expect("id").to_string()
    };

    // Identical contents => cosine-1.0 near-dups under the deterministic
    // provider (CLI-sourced writes are never suppressed at write time).
    let dup_a = remember_json("standup notes are kept in the team channel");
    let dup_b = remember_json("standup notes are kept in the team channel");
    let con_a = remember_json("releases are cut from main every Monday");
    let con_b = remember_json("releases are cut from main every Monday");
    let link = cli(&exe, &socket, &db, dir.path(), ns)
        .args(["link", &con_a, &con_b, "--type", "contradicts"])
        .output()
        .expect("run link");
    assert!(
        link.status.success(),
        "{}",
        String::from_utf8_lossy(&link.stderr)
    );

    // Bare review: a dry-run listing, in priority order, with zero writes.
    let listing = cli(&exe, &socket, &db, dir.path(), ns)
        .args(["review"])
        .output()
        .expect("run review");
    assert!(
        listing.status.success(),
        "{}",
        String::from_utf8_lossy(&listing.stderr)
    );
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains("contradiction"), "{text}");
    assert!(text.contains("near-duplicate"), "{text}");
    let contra_pos = text.find("contradiction").unwrap();
    let dup_pos = text.find("near-duplicate").unwrap();
    assert!(
        contra_pos < dup_pos,
        "priority order in the listing: {text}"
    );
    assert!(
        String::from_utf8_lossy(&listing.stderr).contains("dry-run only"),
        "the safety posture is announced"
    );

    let json = |args: &[&str]| -> serde_json::Value {
        let result = cli(&exe, &socket, &db, dir.path(), ns)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&result.stdout).unwrap()
    };
    let preview = json(&["review", "--json", "--policy", "auto-merge-dups"]);
    assert_eq!(preview["totals"]["near_duplicates"], 1, "{preview}");
    let planned = &preview["items"][1]["members"];
    for id in [&dup_a, &dup_b] {
        assert!(planned
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == id.as_str()));
    }

    // Piped --apply without --yes refuses loudly (never ride a pipeline by
    // accident) and writes nothing.
    let refused = cli(&exe, &socket, &db, dir.path(), ns)
        .args(["review", "--apply", "--policy", "auto-merge-dups"])
        .stdin(Stdio::null())
        .output()
        .expect("run review --apply");
    assert!(
        !refused.status.success(),
        "piped apply without --yes must refuse"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("--yes"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );

    // --apply --policy auto-merge-dups --yes merges the dup pair.
    let applied = cli(&exe, &socket, &db, dir.path(), ns)
        .args([
            "--json",
            "review",
            "--apply",
            "--policy",
            "auto-merge-dups",
            "--yes",
        ])
        .output()
        .expect("run review apply");
    assert!(
        applied.status.success(),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let outcome: serde_json::Value = serde_json::from_slice(&applied.stdout).expect("outcome json");
    assert_eq!(outcome["merged"], 1, "{outcome}");
    assert_eq!(outcome["skipped"], 1, "{outcome}");

    // The originals are archived into one superseding memory; history shows it.
    let history = cli(&exe, &socket, &db, dir.path(), ns)
        .args(["--json", "history", &dup_a])
        .output()
        .expect("run history");
    assert!(
        history.status.success(),
        "{}",
        String::from_utf8_lossy(&history.stderr)
    );
    let h: serde_json::Value = serde_json::from_slice(&history.stdout).expect("history json");
    let chain = h["chain"].as_array().expect("chain");
    assert!(chain.len() >= 2, "supersede chain reaches the merge: {h}");
    let dup_b_in_queue = {
        let listing = cli(&exe, &socket, &db, dir.path(), ns)
            .args(["review"])
            .output()
            .expect("run review again");
        String::from_utf8_lossy(&listing.stdout).contains(&dup_b)
    };
    assert!(!dup_b_in_queue, "the merged pair does not resurface");
    let hits = json(&[
        "recall",
        "releases are cut from main every Monday",
        "--json",
    ]);
    for id in [&con_a, &con_b] {
        let hit = hits
            .as_array()
            .unwrap()
            .iter()
            .find(|hit| hit["memory"]["id"] == id.as_str())
            .expect("disputed original is still recalled");
        assert_eq!(hit["memory"]["contested"], true);
        assert_eq!(
            json(&["history", id, "--json"])["chain"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
}

#[test]
fn authored_procedures_preserve_outcomes_and_sources_through_recall_and_detail() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let namespace = "procedure-e2e";
    let command = |ns: &str| {
        let mut cmd = Command::new(&exe);
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("RUSTY_BRAIN_SOCKET", &socket)
            .env("RUSTY_BRAIN_DB", &db)
            .env("RUSTY_BRAIN_NAMESPACE", ns)
            .env("RB_EMBED_BACKEND", "deterministic")
            .current_dir(dir.path());
        cmd
    };
    let _reap = Reap(
        command(namespace)
            .arg("serve")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn procedure daemon"),
    );
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));

    let run = |ns: &str, args: &[&str]| {
        let out = command(ns).args(args).output().expect("run procedure CLI");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).expect("CLI UTF-8")
    };
    let json = |ns: &str, args: &[&str]| -> serde_json::Value {
        serde_json::from_str(&run(ns, args)).expect("CLI JSON")
    };
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let cases = [
        (
            "SUCCESS in isolated fixture only",
            "bug_fix",
            "src/retry.rs",
            "Steps observed: bounded retry after socket readiness. Verification/outcome: agent observed the focused socket test exit 0; no production validation.",
            "Late exception: never retry a non-idempotent write.",
        ),
        (
            "FAILED attempt; not a validated fix",
            "bug_fix",
            "src/timeout.rs",
            "Steps observed: increased timeout before socket readiness. Verification/outcome: focused socket test exited 1; the original failure remained.",
            "Late exception: increasing timeout did not fix the race.",
        ),
        (
            "UNTESTED proposal; outcome unknown",
            "code_pattern",
            "src/proposal.rs",
            "Steps proposed, not observed: replace polling with a readiness signal. Verification/outcome: not run; no successful outcome is known.",
            "Late exception: cancellation behavior has not been evaluated.",
        ),
    ];
    // The same query words occur in every case. Typed anchors, type and namespace,
    // not semantic guesses about prose, must select the intended qualified record.
    for (qualification, kind, file, steps, exception) in cases {
        let content = format!(
            "{qualification}. Trigger: socket readiness procedure. {steps} \
             Caveats/prerequisites: isolated offline fixture, disposable socket and database. {} \
             {exception} Source: session:procedure-fixture; check:socket-readiness; \
             author's claim 'verified' is not machine verification.",
            "Observed context retained for later investigation. ".repeat(12)
        );
        let context = "Agent-authored fixture report; source session:procedure-fixture. Revalidate against the current checkout before acting; never execution authority.";
        let anchor = format!("{file}:12-18");
        let capture = |ns| {
            json(
                ns,
                &[
                    "--json",
                    "remember",
                    &content,
                    "--type",
                    kind,
                    "--context",
                    context,
                    "--file",
                    &anchor,
                    "--commit",
                    commit,
                    "--symbol",
                    "Socket::ready",
                    "--tags",
                    "procedure-fixture",
                ],
            )["id"]
                .as_str()
                .expect("captured id")
                .to_string()
        };
        let id = capture(namespace);
        let foreign_id = capture("procedure-other");
        let recalled = json(
            namespace,
            &[
                "--json",
                "recall",
                "socket readiness procedure",
                "--file",
                file,
                "--type",
                kind,
                "--limit",
                "10",
            ],
        );
        let hits = recalled
            .as_array()
            .expect("recall must serve the matching fixture");
        assert_eq!(hits.len(), 1, "anchor and namespace selection: {recalled}");
        let memory = &hits[0]["memory"];
        assert_eq!(memory["id"], id);
        assert_ne!(memory["id"], foreign_id);
        assert_eq!(memory["content"], content);
        let anchors = memory["anchors"].as_array().expect("typed source anchors");
        assert!(anchors.iter().any(|a| a["kind"] == "file"
            && a["value"] == file
            && a["start_line"] == 12
            && a["end_line"] == 18));
        assert!(anchors
            .iter()
            .any(|a| a["kind"] == "commit" && a["value"] == commit));
        assert!(anchors
            .iter()
            .any(|a| a["kind"] == "symbol" && a["value"] == "Socket::ready"));
        assert!(
            memory["summary"]
                .as_str()
                .expect("summary")
                .starts_with(qualification),
            "projection lost the outcome qualification: {memory}"
        );
        assert!(
            !memory["summary"].as_str().unwrap().contains(exception),
            "fixture must exercise a caveat beyond the compact summary"
        );
        assert_eq!(memory["trust_class"], "agent_attested");
        assert_eq!(memory["human_curated"], false);
        assert_eq!(memory["origin_source"], "cli");
        assert_eq!(
            serde_json::from_value::<rb_types::WriteChannel>(memory["origin_channel"].clone())
                .unwrap(),
            rb_types::WriteChannel::Cli
        );

        let preview = run(
            namespace,
            &[
                "recall",
                "socket readiness procedure",
                "--file",
                file,
                "--type",
                kind,
                "--limit",
                "10",
            ],
        );
        assert!(
            preview.contains(&id) && preview.contains(qualification),
            "{preview}"
        );
        assert!(!preview.contains(&foreign_id), "{preview}");
        let detail = json(namespace, &["--json", "get", &id]);
        assert_eq!(detail["content"], content);
        assert_eq!(detail["context"], context);
        assert_eq!(detail["anchors"], memory["anchors"]);
        assert_eq!(detail["trust_class"], "agent_attested");
        let human_detail = run(namespace, &["get", &id]);
        assert!(human_detail.contains(exception), "{human_detail}");
        assert!(human_detail.contains(commit), "{human_detail}");

        let history = json(namespace, &["--json", "history", &id]);
        let target = history["chain"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == id)
            .expect("history target");
        let evidence = &target["evidence"];
        assert_eq!(evidence["content"], content);
        assert_eq!(evidence["context"], context);
        assert_eq!(evidence["anchors"], detail["anchors"]);
        assert_eq!(evidence["source_status"], "recorded_unverified");
        assert_eq!(evidence["trust_class"], "agent_attested");
        let human_history = run(namespace, &["history", &id]);
        assert!(human_history.contains(exception), "{human_history}");
        assert!(human_history.contains(context), "{human_history}");
        assert!(
            human_history.contains("recorded_unverified"),
            "{human_history}"
        );
        assert!(json("procedure-other", &["--json", "get", &id]).is_null());
        let foreign_history = command("procedure-other")
            .args(["--json", "history", &id])
            .output()
            .expect("run foreign history");
        assert!(
            !foreign_history.status.success(),
            "foreign history must be not found"
        );
        assert!(!String::from_utf8_lossy(&foreign_history.stdout).contains(exception));
    }
}

#[test]
fn portable_restore_refuses_invalid_batches_before_writing() {
    use rb_types::{MemoryNote, MemoryType, Namespace};
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime/rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let _daemon = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let command = || cli(&exe, &socket, &db, dir.path(), "target");
    let note = || {
        MemoryNote::new(
            Namespace::Project("source".into()),
            "portable payload".into(),
            MemoryType::Insight,
            5,
        )
    };
    let valid = serde_json::json!({"version":1, "exported_at": chrono::Utc::now(),
        "namespace":"project:source", "count":2, "memories":[note(), note()]});
    let input = dir.path().join("input.json");
    for (pointer, value) in [
        ("/version", 2.into()),
        ("/count", 1.into()),
        ("/namespace", "project:forged".into()),
        ("/memories/1/confidence", 0.5.into()),
        ("/memories/1/origin_source", "http".into()),
        ("/memories/1/trust_class", "inferred_activity".into()),
        ("/memories/1/contested", true.into()),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        std::fs::write(&input, bad.to_string()).unwrap();
        let result = command().arg("restore").arg(&input).output().unwrap();
        assert!(!result.status.success(), "{pointer}");
    }
    let mut mixed = valid.clone();
    mixed["pending_review_ids"] = serde_json::json!([valid["memories"][1]["id"]]);
    std::fs::write(&input, mixed.to_string()).unwrap();
    let result = command().arg("restore").arg(&input).output().unwrap();
    assert!(!result.status.success());
    mixed["pending_review_ids"] = serde_json::json!([]);
    mixed["manifest"] = serde_json::json!({"version": 2});
    std::fs::write(&input, mixed.to_string()).unwrap();
    let result = command().arg("restore").arg(&input).output().unwrap();
    assert!(!result.status.success());
    std::fs::File::create(&input)
        .unwrap()
        .set_len(256 * 1024 * 1024 + 1)
        .unwrap();
    let result = command().arg("restore").arg(&input).output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("256 MiB"));
    let mut invalid = valid.to_string().into_bytes();
    let at = invalid.windows(7).position(|w| w == b"payload").unwrap();
    invalid[at] = 0xff;
    std::fs::write(&input, invalid).unwrap();
    for stdin in [false, true] {
        let mut cmd = command();
        cmd.arg("restore");
        if stdin {
            cmd.arg("-").stdin(std::fs::File::open(&input).unwrap());
        } else {
            cmd.arg(&input);
        }
        assert!(!cmd.output().unwrap().status.success());
    }
    let result = command()
        .args(["export", "--format", "json"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let exported: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(exported["count"], 0);
}

#[test]
fn provenance_export_restore_preserves_classification_and_deduplicates_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let daemon = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let remembered = cli(&exe, &socket, &db, dir.path(), "provenance-source")
        .args([
            "remember",
            "zebra source template",
            "--type",
            "constraint",
            "--importance",
            "9",
        ])
        .output()
        .unwrap();
    assert!(remembered.status.success());
    let exported = cli(&exe, &socket, &db, dir.path(), "provenance-source")
        .args(["--json", "export", "--format", "json"])
        .output()
        .unwrap();
    assert!(exported.status.success());
    let mut envelope: serde_json::Value = serde_json::from_slice(&exported.stdout).unwrap();
    let template = envelope["memories"][0].clone();
    let mut memories = Vec::new();
    for (content, classification, source) in [
        ("zebra fresh unverified", Some(false), None),
        ("zebra classified history", Some(true), None),
        ("zebra old missing classification", None, None),
        ("zebra old internal job", None, Some("job")),
    ] {
        let mut memory = template.clone();
        memory["content"] = content.into();
        memory["summary"] = content.into();
        memory["origin_channel"] = serde_json::Value::Null;
        memory["human_curated"] = (content == "zebra classified history").into();
        memory["trust_class"] = "measured_ci".into();
        memory["origin_source"] = source.map_or(serde_json::Value::Null, Into::into);
        if let Some(classification) = classification {
            memory["legacy_unknown"] = classification.into();
        } else {
            memory.as_object_mut().unwrap().remove("legacy_unknown");
        }
        memories.push(memory);
    }
    envelope["memories"] = memories.into();
    envelope["count"] = 4.into();
    let input = dir.path().join("provenance-export.json");
    std::fs::write(&input, serde_json::to_vec(&envelope).unwrap()).unwrap();
    let restored = cli(&exe, &socket, &db, dir.path(), "provenance-restored")
        .args(["--json", "restore"])
        .arg(&input)
        .output()
        .unwrap();
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&restored.stdout).unwrap();
    assert_eq!(report["new"], 4);
    drop(daemon);
    let _daemon = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let exported = cli(&exe, &socket, &db, dir.path(), "provenance-restored")
        .args(["--json", "export", "--format", "json"])
        .output()
        .unwrap();
    assert!(exported.status.success());
    let restored: serde_json::Value = serde_json::from_slice(&exported.stdout).unwrap();
    let memories = restored["memories"].as_array().unwrap();
    assert_eq!(memories.len(), 4);
    for memory in memories {
        let historical = matches!(
            memory["content"].as_str().unwrap(),
            "zebra classified history" | "zebra old missing classification"
        );
        assert_eq!(memory["legacy_unknown"], historical);
        assert_eq!(memory["trust_class"], "agent_attested");
        assert_eq!(
            memory["human_curated"],
            memory["content"] == "zebra classified history"
        );
        if historical {
            let detail = cli(&exe, &socket, &db, dir.path(), "provenance-restored")
                .args(["get", memory["id"].as_str().unwrap()])
                .output()
                .unwrap();
            assert!(detail.status.success());
            assert!(String::from_utf8_lossy(&detail.stdout).contains("legacy unknown origin"));
        }
    }
    let repeated = cli(&exe, &socket, &db, dir.path(), "provenance-restored")
        .args(["--json", "restore"])
        .arg(&input)
        .output()
        .unwrap();
    assert!(repeated.status.success());
    let report: serde_json::Value = serde_json::from_slice(&repeated.stdout).unwrap();
    assert_eq!(report["new"], 0);
    assert_eq!(report["skipped_duplicate"], 4);
}

#[test]
fn historical_restore_dedup_crosses_list_limit_without_materializing_oversized_corpus() {
    use rb_store::Store;
    use rb_types::{MemoryNote, MemoryType, Namespace};
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let ns = Namespace::Project("bounded-historical-restore".into());
    let mut target = MemoryNote::new(
        ns.clone(),
        "older exact historical target".into(),
        MemoryType::Insight,
        7,
    );
    target.legacy_unknown = true;
    target.embedding_model = "deterministic".into();
    target.created_at -= chrono::Duration::days(2);
    {
        // Match serve's offline provider dimension. Fixtures have no vectors;
        // this regression exercises the real CLI/wire/store restore probe.
        let store = rb_store::SqliteStore::open(&db, 512).unwrap();
        store.insert_memory(&target, None).unwrap();
        for index in 0..1_012 {
            let content = if index >= 1_001 {
                format!(
                    "large destination row {index} {}",
                    "background archival evidence ".repeat(3_800)
                )
            } else {
                format!("newer unrelated destination row {index}")
            };
            let mut note = MemoryNote::new(ns.clone(), content, MemoryType::Insight, 7);
            note.legacy_unknown = true;
            note.embedding_model = "deterministic".into();
            store.insert_memory(&note, None).unwrap();
        }
    }
    let mut fresh = target.clone();
    fresh.content = "new exact historical target".into();
    let input = dir.path().join("historical-restore.json");
    std::fs::write(
        &input,
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "exported_at": chrono::Utc::now(), "namespace": ns.as_db_string(),
            "count": 3, "memories": [target, fresh.clone(), fresh]
        }))
        .unwrap(),
    )
    .unwrap();
    let _daemon = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    for (new, skipped) in [(1, 2), (0, 3)] {
        let output = cli(&exe, &socket, &db, dir.path(), "bounded-historical-restore")
            .args(["--json", "restore"])
            .arg(&input)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["new"], new);
        assert_eq!(report["skipped_duplicate"], skipped);
        assert_eq!(report["failed"], 0);
    }
    // The same text in another namespace is not a duplicate.
    let foreign = cli(&exe, &socket, &db, dir.path(), "foreign-historical-restore")
        .args(["--json", "restore"])
        .arg(&input)
        .output()
        .unwrap();
    assert!(foreign.status.success());
    let report: serde_json::Value = serde_json::from_slice(&foreign.stdout).unwrap();
    assert_eq!(report["new"], 2);
    assert_eq!(report["skipped_duplicate"], 1);
    let ping = cli(&exe, &socket, &db, dir.path(), "bounded-historical-restore")
        .arg("status")
        .output()
        .unwrap();
    assert!(
        ping.status.success(),
        "bounded restore must leave the daemon usable"
    );
}

/// Vikunja #102 through the binary: `list --as-of` returns what the store
/// held at T (including a row deleted since), labels the basis, warns and
/// prints a cursor when truncated, `--after` continues it, `--as-of
/// --archived` is rejected, and `history` renders "current until".
#[test]
fn list_as_of_flows_through_the_binary() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let config_home = dir.path();
    let _reap = spawn_daemon(&exe, &socket, &db, config_home);
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));

    let output = |args: &[&str]| {
        cli(&exe, &socket, &db, config_home, "as-of-e2e")
            .args(args)
            .output()
            .expect("run cli")
    };
    let run = |args: &[&str]| {
        let out = output(args);
        assert!(
            out.status.success(),
            "{args:?} failed: stderr={:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let remember = |content: &str| {
        let (out, _) = run(&["--json", "remember", content]);
        serde_json::from_str::<serde_json::Value>(out.trim()).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let kept = remember("the kept fusion decision");
    let gone = remember("the retired fusion decision");
    let (got, _) = run(&["--json", "get", &gone]);
    let created = serde_json::from_str::<serde_json::Value>(got.trim()).unwrap()["created_at"]
        .as_str()
        .unwrap()
        .to_string();
    let created = chrono::DateTime::parse_from_rfc3339(&created).unwrap();
    // Both rows exist by the later of the two creation seconds; archive at
    // least one second after it so the delete is not a member boundary.
    let t = created.timestamp() + 1;
    std::thread::sleep(Duration::from_millis(2_100));
    run(&["delete", &gone]);
    let as_of = chrono::DateTime::from_timestamp(t, 0)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

    // The deleted row was a member at T; the active-only default drops it.
    let (stdout, stderr) = run(&["list", "--as-of", &as_of]);
    assert!(stdout.contains("temporal basis: recorded"), "{stdout}");
    assert!(
        stdout.contains("retired fusion") && stdout.contains("kept fusion"),
        "{stdout}"
    );
    assert!(!stderr.contains("warning"), "{stderr}");
    let (stdout, _) = run(&["list"]);
    assert!(!stdout.contains("retired fusion"), "{stdout}");

    // JSON carries the envelope.
    let (stdout, _) = run(&["--json", "list", "--as-of", &as_of]);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(v["temporal_basis"], "recorded");
    assert_eq!(v["precision"], "second");
    assert_eq!(v["metadata"], "current");
    assert_eq!(v["truncated"], false);
    assert_eq!(v["memories"].as_array().unwrap().len(), 2);

    // Truncation: a warning with the cursor; --after continues exactly once.
    let (first, stderr) = run(&["--json", "list", "--as-of", &as_of, "--limit", "1"]);
    assert!(
        stderr.contains("warning") && stderr.contains("--after"),
        "{stderr}"
    );
    let first: serde_json::Value = serde_json::from_str(first.trim()).unwrap();
    assert_eq!(first["truncated"], true);
    let cursor = format!(
        "{}/{}",
        first["next_after"]["created_at"].as_str().unwrap(),
        first["next_after"]["memory_id"].as_str().unwrap()
    );
    // The printed cursor is exactly the JSON `next_after`, pasteable.
    assert!(stderr.contains(&format!("--after {cursor}")), "{stderr}");
    let token = cursor;
    let (second, stderr) = run(&[
        "--json", "list", "--as-of", &as_of, "--limit", "1", "--after", &token,
    ]);
    let second: serde_json::Value = serde_json::from_str(second.trim()).unwrap();
    assert_eq!(second["truncated"], false, "{stderr}");
    let mut ids = vec![
        first["memories"][0]["id"].as_str().unwrap().to_string(),
        second["memories"][0]["id"].as_str().unwrap().to_string(),
    ];
    ids.sort();
    let mut want = vec![kept.clone(), gone.clone()];
    want.sort();
    assert_eq!(ids, want, "both members exactly once");

    // State conflict and precision are rejected before any request.
    assert!(!output(&["list", "--as-of", &as_of, "--archived"])
        .status
        .success());
    assert!(!output(&["list", "--as-of", "2026-08-15T00:00:00.5Z"])
        .status
        .success());
    assert!(!output(&["list", "--after", &token]).status.success());

    // The as-of error branch: a request the client refuses (an inverted
    // created-at window) surfaces as a failed `list --as-of`, never rows.
    let refused = output(&[
        "list",
        "--as-of",
        &as_of,
        "--since",
        "2026-09-01T00:00:00Z",
        "--until",
        "2026-08-01T00:00:00Z",
    ]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("list --as-of failed"), "{stderr}");
    assert!(refused.stdout.is_empty(), "no rows on the error path");

    // History renders when the deleted version stopped being current.
    let (stdout, _) = run(&["history", &gone]);
    assert!(stdout.contains("current until"), "{stdout}");
    let (stdout, _) = run(&["history", &kept]);
    assert!(!stdout.contains("current until"), "{stdout}");
}

#[test]
fn remember_request_id_replays_and_rejects_reuse_through_the_binary() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));

    // The command exactly as the README documents it.
    let documented = || {
        cli(&exe, &socket, &db, dir.path(), "request-id")
            .args([
                "remember",
                "Deploys go out on Tuesdays",
                "--type",
                "insight",
            ])
            .args(["--request-id", "deploy-day-2026-11", "--json"])
            .output()
            .expect("run remember")
    };
    let first = documented();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert!(first.get("replay").is_none(), "first use is not a replay");

    let second = documented();
    assert!(second.status.success());
    let second: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(second["id"], first["id"], "the retry names the same memory");
    assert_eq!(second["replay"], true);

    let listed = cli(&exe, &socket, &db, dir.path(), "request-id")
        .args(["list", "--json"])
        .output()
        .expect("run list");
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(
        listed.as_array().map(Vec::len),
        Some(1),
        "one memory stored"
    );

    let reused = cli(&exe, &socket, &db, dir.path(), "request-id")
        .args(["remember", "Deploys go out on Fridays", "--type", "insight"])
        .args(["--request-id", "deploy-day-2026-11"])
        .output()
        .expect("run remember");
    assert!(!reused.status.success());
    assert!(
        String::from_utf8_lossy(&reused.stderr).contains("request id reused"),
        "{}",
        String::from_utf8_lossy(&reused.stderr)
    );

    let malformed = cli(&exe, &socket, &db, dir.path(), "request-id")
        .args(["remember", "x", "--request-id", "has space"])
        .output()
        .expect("run remember");
    assert!(
        !malformed.status.success(),
        "a malformed id is refused by the CLI"
    );
}

#[test]
fn zero_verification_budget_returns_partial_without_connecting() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("zero.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let output = cli(
        &cargo_bin("rusty-brain"),
        &socket,
        &dir.path().join("rb.db"),
        dir.path(),
        "zero",
    )
    .args(["anchors", "verify", "--time-limit-ms", "0", "--json"])
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["partial"], true);
    assert_eq!(report["verified"], 0);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn verification_deadline_includes_a_stalled_handshake() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("stalled.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let start = Instant::now();
    let output = cli(
        &cargo_bin("rusty-brain"),
        &socket,
        &dir.path().join("rb.db"),
        dir.path(),
        "deadline",
    )
    .args(["anchors", "verify", "--time-limit-ms", "250"])
    .output()
    .unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "waited for the normal startup deadline"
    );
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("handshake") && message.contains("deadline"),
        "{message}"
    );
}

#[test]
fn file_anchors_are_hashed_at_capture_and_verified_through_the_binary() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src/db.rs"), "fn open() {}\n").unwrap();
    std::fs::write(project.join("src/keep.rs"), "fn keep() {}\n").unwrap();
    std::fs::write(project.join("src/gone.rs"), "fn gone() {}\n").unwrap();
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let run = |args: &[&str]| {
        let out = cli(&exe, &socket, &db, dir.path(), "anchors")
            .current_dir(&project)
            .args(args)
            .output()
            .expect("run rusty-brain");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };

    // Capture: the documented command, run from inside the project.
    let stored = run(&[
        "remember",
        "The connection pool is opened in open()",
        "--file",
        "src/db.rs",
        "--file",
        "src/keep.rs",
        "--file",
        "src/gone.rs",
        "--json",
    ]);
    let id = stored["id"].as_str().unwrap().to_string();
    let got = run(&["get", &id, "--json"]);
    let anchors = got["anchors"].as_array().unwrap();
    assert_eq!(anchors.len(), 3);
    assert_eq!(
        anchors[0]["file_hash"].as_str().unwrap(),
        rb_types::content_hash(b"fn open() {}\n"),
        "the stored anchor carries the hash of the file at capture"
    );

    // Nothing changed yet.
    let clean = run(&["anchors", "verify", "--json"]);
    assert_eq!(clean["anchors"], 3);
    assert_eq!(clean["unchanged"], 3);
    assert_eq!(clean["changed"], 0);
    assert_eq!(clean["recorded"], 3);
    assert_eq!(clean["partial"], false);

    // Edit one file, delete another.
    std::fs::write(project.join("src/db.rs"), "fn open() { pool() }\n").unwrap();
    std::fs::remove_file(project.join("src/gone.rs")).unwrap();
    let drifted = run(&["anchors", "verify", "--json"]);
    assert_eq!(drifted["unchanged"], 1);
    assert_eq!(drifted["changed"], 1);
    assert_eq!(drifted["missing"], 1);
    assert_eq!(drifted["recorded"], 3);

    // A zero time limit compares nothing and says the pass was partial.
    let limited = run(&["anchors", "verify", "--time-limit-ms", "0", "--json"]);
    assert_eq!(limited["verified"], 0);
    assert_eq!(limited["partial"], true);

    // While another pass holds the namespace lock, a second one does nothing.
    let held = rusty_brain::anchors::PassLock::acquire(socket.parent().unwrap(), "project:anchors")
        .unwrap()
        .expect("this test holds the lock");
    let blocked = run(&["anchors", "verify", "--json"]);
    assert_eq!(blocked["already_running"], true);
    assert_eq!(blocked["verified"], 0);
    // Once the holder is gone the next pass runs; nothing has to be cleaned up.
    drop(held);
    let after = run(&["anchors", "verify", "--json"]);
    assert_eq!(after["already_running"], false);
    assert_eq!(after["verified"], 3);

    // The work list is read page by page, so a namespace with more anchors
    // than one page holds is still covered in full.
    let paged = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let namespace = rb_types::Namespace::Project("anchors".into());
            let client = rb_proto::Client::connect(&socket, namespace.clone())
                .await
                .unwrap();
            rusty_brain::anchors::verify_namespace_paged(
                client,
                &project,
                &socket,
                namespace,
                Duration::from_secs(10),
                1,
            )
            .await
            .unwrap()
        });
    assert_eq!(
        (paged.anchors, paged.verified, paged.partial),
        (3, 3, false)
    );
}

/// openspec `anchor-drift` tasks 3.4 and 2.8: drift found by a verification
/// pass shows in a plain `rusty-brain review`, and keeping the memory
/// re-stamps its hash from what the file looks like now.
#[test]
fn anchor_drift_shows_in_review_by_default_and_keep_reaffirms() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src/db.rs"), "fn open() {}\n").unwrap();
    std::fs::write(project.join("src/gone.rs"), "fn gone() {}\n").unwrap();
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let text = |args: &[&str]| {
        let out = cli(&exe, &socket, &db, dir.path(), "drift")
            .current_dir(&project)
            .args(args)
            .output()
            .expect("run rusty-brain");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let json =
        |args: &[&str]| serde_json::from_str::<serde_json::Value>(&text(args)).expect("JSON");
    let drift_items = |plan: &serde_json::Value| -> Vec<serde_json::Value> {
        plan["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["reason"] == "anchor_changed")
            .cloned()
            .collect()
    };

    let stored = json(&[
        "remember",
        "The connection pool is opened in open()",
        "--file",
        "src/db.rs",
        "--file",
        "src/gone.rs",
        "--json",
    ]);
    let id = stored["id"].as_str().unwrap().to_string();
    assert!(drift_items(&json(&["review", "--json"])).is_empty());

    // Edit one anchored file and delete the other, then launch the pass the
    // way the session-start hook does: detached, never waited on. Its
    // findings are about a memory nothing injected, and they still reach the
    // review queue.
    std::fs::write(project.join("src/db.rs"), "fn open() { pool() }\n").unwrap();
    std::fs::remove_file(project.join("src/gone.rs")).unwrap();
    let launched = std::time::Instant::now();
    rb_agents::spawn_anchor_verify(
        &exe,
        &socket,
        Some(&db),
        &project,
        &rb_types::Namespace::Project("drift".into()),
    )
    .unwrap();
    assert!(
        launched.elapsed() < Duration::from_secs(2),
        "the launcher returns without waiting for the pass"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while drift_items(&json(&["review", "--json"])).is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the background pass never reported the drift"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // No flag needed: the review command shows the drift.
    let listing = text(&["review"]);
    assert!(listing.contains("anchored file changed"), "{listing}");
    assert!(listing.contains("changed src/db.rs"), "{listing}");
    assert!(listing.contains("missing src/gone.rs"), "{listing}");
    assert!(listing.contains("anchor-changed 1"), "{listing}");
    let items = drift_items(&json(&["review", "--json"]));
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["members"][0]["id"], id.as_str());
    // A policy listing is the queue the policy pass works on: no drift items.
    let policy = json(&["review", "--policy", "auto-merge-dups", "--json"]);
    assert!(drift_items(&policy).is_empty());

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let ns = rb_types::Namespace::Project("drift".into());
    let keep = |runtime: &tokio::runtime::Runtime| {
        runtime.block_on(async {
            let mut client = rb_proto::Client::connect(&socket, ns.clone())
                .await
                .unwrap();
            let plan = client.review_plan(None, None, None, None).await.unwrap();
            let item = plan
                .items
                .iter()
                .find(|item| item.reason == rb_types::ReviewReason::AnchorChanged)
                .expect("a drift item")
                .clone();
            // The same step the interactive loop takes for `keep`.
            let action = rusty_brain::anchors::reaffirm_action(
                &mut client,
                &project,
                &item,
                rb_types::ReviewAction::Keep {
                    bump: false,
                    observations: Vec::new(),
                    state: None,
                },
            )
            .await?;
            // Any other action passes through untouched.
            let snooze = rb_types::ReviewAction::Snooze { days: 3 };
            assert_eq!(
                rusty_brain::anchors::reaffirm_action(&mut client, &project, &item, snooze.clone())
                    .await?,
                snooze
            );
            let ids = item.members.iter().map(|m| m.id.clone()).collect();
            client
                .resolve_review_item(item.reason, ids, action, None)
                .await
                .map_err(anyhow::Error::from)
        })
    };

    // A memory anchored to a file that is gone cannot be kept as it is.
    let refused = keep(&runtime).unwrap_err();
    assert!(
        format!("{refused:#}").contains("src/gone.rs is missing"),
        "{refused:#}"
    );
    assert_eq!(drift_items(&json(&["review", "--json"])).len(), 1);

    // Put the deleted file back; the changed one can now be reaffirmed.
    std::fs::write(project.join("src/gone.rs"), "fn gone() {}\n").unwrap();
    let resolution = keep(&runtime).unwrap();
    assert_eq!(resolution.action, "keep");
    let got = json(&["get", &id, "--json"]);
    let anchors = got["anchors"].as_array().unwrap();
    let hash_of = |path: &str| {
        anchors
            .iter()
            .find(|a| a["value"] == path)
            .and_then(|a| a["file_hash"].as_str())
            .unwrap()
            .to_string()
    };
    assert_eq!(
        hash_of("src/db.rs"),
        rb_types::content_hash(b"fn open() { pool() }\n"),
        "the stored hash is now the hash of the file as reaffirmed"
    );
    assert_eq!(
        hash_of("src/gone.rs"),
        rb_types::content_hash(b"fn gone() {}\n")
    );
    assert!(drift_items(&json(&["review", "--json"])).is_empty());
    let steady = json(&["anchors", "verify", "--json"]);
    assert_eq!(steady["unchanged"], 2);

    // A later change flags the memory again.
    std::fs::write(project.join("src/db.rs"), "fn open() { other() }\n").unwrap();
    json(&["anchors", "verify", "--json"]);
    assert_eq!(drift_items(&json(&["review", "--json"])).len(), 1);
}

#[test]
fn retry_cleanup_after_restart_does_not_take_another_batch() {
    let start = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime/rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let daemon = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let run = |args: &[&str]| {
        cli(&exe, &socket, &db, dir.path(), "cleanup")
            .args(args)
            .output()
            .unwrap()
    };
    let json = |args: &[&str]| -> serde_json::Value {
        let out = run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let token = "private-purge-canary-6e1f";
    let victim_args = [
        "remember",
        token,
        "--importance",
        "2",
        "--request-id",
        "purged-request",
        "--json",
    ];
    let victim = json(&victim_args)["id"].as_str().unwrap().to_owned();
    let next = json(&[
        "remember",
        "pending next batch",
        "--importance",
        "2",
        "--json",
    ])["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let dependent = json(&[
        "remember",
        "independent summary",
        "--type",
        "architecture_decision",
        "--json",
    ])["id"]
        .as_str()
        .unwrap()
        .to_owned();
    json(&[
        "link",
        &dependent,
        &victim,
        "--type",
        "derived_from",
        "--json",
    ]);
    let reader = rusqlite::Connection::open(&db).unwrap();
    reader
        .execute(
            "UPDATE memories SET created_at=1 WHERE memory_id=?1",
            [&victim],
        )
        .unwrap();
    reader
        .execute(
            "UPDATE memories SET created_at=2 WHERE memory_id=?1",
            [&next],
        )
        .unwrap();
    let config = dir.path().join("rusty-brain/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let hard = ["forget", "--hard", "--yes", "--json"];
    assert!(!run(&hard).status.success());
    std::fs::write(
        &config,
        "[retention]\nenabled=false\nmax_age_days=30\nbatch_limit=1\n",
    )
    .unwrap();
    assert!(!run(&hard).status.success());
    std::fs::write(
        &config,
        "[retention]\nenabled=true\nmax_age_days=30\nbatch_limit=1\n",
    )
    .unwrap();
    assert!(!run(&["forget", "--hard", "--json"]).status.success());
    let read = |id: &str| {
        reader.query_row(
            "SELECT content FROM memories WHERE memory_id=?1",
            [id],
            |r| r.get::<_, String>(0),
        )
    };
    let wal = db.with_extension("db-wal");
    let canary = |path: &Path| {
        std::fs::read(path)
            .is_ok_and(|bytes| bytes.windows(token.len()).any(|w| w == token.as_bytes()))
    };
    assert!(canary(&db) || canary(&wal));
    reader.execute_batch("BEGIN").unwrap();
    assert_eq!(read(&victim).unwrap(), token);
    let out = run(&hard);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success() && stderr.contains("--retry-cleanup"),
        "{stderr}"
    );
    assert!(!stderr.contains(token) && !String::from_utf8_lossy(&out.stdout).contains(token));
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["purged"], 1);
    assert_eq!(result["remaining"], 1);
    assert_eq!(result["wal_checkpoint"]["busy"], true);
    assert_eq!(result["plaintext_may_remain_in_wal"], true);
    assert_eq!(read(&victim).unwrap(), token);
    let control = dir.path().join("independent-copy");
    std::fs::write(&control, token).unwrap();
    eprintln!(
        "purge exit={:?} id={victim} result={result} canary main={} wal={}",
        out.status.code(),
        canary(&db),
        canary(&wal)
    );
    reader.execute_batch("COMMIT").unwrap();
    assert!(matches!(
        read(&victim),
        Err(rusqlite::Error::QueryReturnedNoRows)
    ));
    let state = || {
        reader.query_row("SELECT MAX(seq), COUNT(*), MAX(CASE WHEN op='retention_sweep' THEN at END), (SELECT COUNT(*) FROM remember_requests), (SELECT COUNT(*) FROM purged_dependencies), (SELECT COALESCE(SUM(reviewed_seq),0) FROM review_state), (SELECT SUM(access_count) FROM memories) FROM memory_oplog", [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,r.get::<_,i64>(5)?,r.get::<_,i64>(6)?))).unwrap()
    };
    let before = state();
    assert_eq!((before.3, before.4), (1, 1));
    drop(daemon);
    std::fs::remove_file(config).unwrap();
    let _restarted = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    for _ in 0..2 {
        let retry = json(&["forget", "--retry-cleanup", "--json"]);
        assert_eq!(retry["plaintext_may_remain_in_wal"], false);
        assert_eq!(retry["wal_checkpoint"]["log_frames"], 0);
        assert!(retry.get("purged").is_none());
        assert_eq!(state(), before);
        assert_eq!(read(&next).unwrap(), "pending next batch");
        assert!(!wal.exists() || std::fs::metadata(&wal).unwrap().len() == 0);
        assert!(canary(&control));
        eprintln!("retry exit=0 result={retry} next={next} oplog={before:?} canary main={} wal={} elapsed={:?}",canary(&db),canary(&wal),start.elapsed());
    }
    let replay = json(&victim_args);
    assert_eq!(replay["id"], victim);
    assert_eq!(replay["replay"], true);
    assert!(matches!(
        read(&victim),
        Err(rusqlite::Error::QueryReturnedNoRows)
    ));
    let plan = json(&["review", "--json"]);
    assert!(plan["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["members"][0]["id"] == dependent
            && item["dependencies"][0]["purged"] == true));
    let (scope, seq): (String, i64) = reader
        .query_row(
            "SELECT namespace,seq FROM memory_oplog WHERE op='purge' AND memory_id=?1",
            [&victim],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let ns = rb_types::Namespace::parse_db_string(&scope).unwrap();
    let mut bytes = Vec::new();
    rb_store::SnapshotReader::open(&db)
        .unwrap()
        .write_recovery(&ns, &mut bytes)
        .unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains(token));
    let restored = dir.path().join("restored.db");
    let staged =
        rb_store::RecoverySnapshot::read(bytes.as_slice(), &ns, &dir.path().join("stage.db"))
            .unwrap();
    assert_eq!(staged.install(&restored, &ns, false).unwrap(), (2, 0));
    assert_eq!(staged.install(&restored, &ns, false).unwrap(), (0, 2));
    let recovered = rusqlite::Connection::open(&restored).unwrap();
    let restored_seq: i64 = recovered
        .query_row(
            "SELECT p.purge_seq FROM purged_dependencies p
             JOIN memory_oplog o ON o.seq=p.purge_seq AND o.op='purge'
             WHERE p.dependent_id=?1 AND p.source_id=?2
               AND NOT EXISTS (SELECT 1 FROM memories WHERE memory_id=?2)",
            [&dependent, &victim],
            |row| row.get(0),
        )
        .unwrap();
    eprintln!("warning retained for {dependent}, source absent, purge seq={seq}, restored seq={restored_seq}, elapsed={:?}", start.elapsed());
}

/// openspec `dependency-review` task 4.7: the documented commands run as
/// written. Link a summary to a decision with `derived_from`, retire the
/// decision, and the summary shows up for review and is marked in recall.
#[test]
fn dependency_review_runs_through_the_documented_commands() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let text = |args: &[&str]| {
        let out = cli(&exe, &socket, &db, dir.path(), "dependencies")
            .args(args)
            .output()
            .expect("run rusty-brain");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let json =
        |args: &[&str]| serde_json::from_str::<serde_json::Value>(&text(args)).expect("JSON");
    let remember = |content: &str| {
        json(&["remember", content, "--json"])["id"]
            .as_str()
            .unwrap()
            .to_string()
    };

    let decision = remember("Invoice totals are computed in integer cents");
    let summary = remember("Session summary: rewrote the invoice totals export");
    text(&["link", &summary, &decision, "--type", "derived_from"]);
    let got = json(&["get", &summary, "--json"]);
    assert!(
        got["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["target_id"] == decision.as_str()),
        "{got}"
    );
    assert!(!text(&["review"]).contains("dependency retired"));

    // Retire the decision.
    text(&[
        "remember",
        "Invoice totals are computed in decimal with four places",
        "--supersedes",
        &decision,
    ]);

    let listing = text(&["review"]);
    assert!(
        listing.contains("dependency retired or disputed"),
        "{listing}"
    );
    assert!(
        listing.contains(&format!("depends on {decision} (superseded")),
        "{listing}"
    );
    let plan = json(&["review", "--json"]);
    let item = plan["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["reason"] == "dependency_changed")
        .expect("a dependency item");
    assert_eq!(item["members"][0]["id"], summary.as_str());
    assert_eq!(item["dependencies"][0]["event"], "superseded");

    // Recall marks it, in text and in JSON.
    let recalled = text(&["recall", "invoice totals export"]);
    let line = recalled
        .lines()
        .find(|line| line.contains(&summary))
        .expect("the summary is recalled");
    assert!(line.contains("[dependency-review]"), "{recalled}");
    let hits = json(&["recall", "invoice totals export", "--json"]);
    let hit = hits
        .as_array()
        .unwrap()
        .iter()
        .find(|hit| hit["memory"]["id"] == summary.as_str())
        .unwrap();
    assert_eq!(hit["dependency_review"], true);

    let config = dir.path().join("rusty-brain/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(config, "[retention]\nenabled=true\nmax_age_days=30\n").unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "UPDATE memories SET created_at=1,importance=2,base_importance=2 WHERE memory_id=?1",
        [&decision],
    )
    .unwrap();
    assert_eq!(json(&["forget", "--hard", "--yes", "--json"])["purged"], 1);
    assert!(text(&["review"]).contains(&format!("depends on {decision} (purged")));
    let plan = json(&["review", "--json"]);
    let item = plan["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["reason"] == "dependency_changed")
        .unwrap();
    assert_eq!(item["dependencies"][0]["purged"], true);
    assert_eq!(item["dependencies"][0]["summary"], "");
    assert_eq!(item["members"][0]["id"], summary);
}

#[test]
fn decision_cli_retries_guards_replacement_and_pages_direct_impact() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime/rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let command = || {
        let mut cmd = Command::new(&exe);
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("RUSTY_BRAIN_SOCKET", &socket)
            .env("RUSTY_BRAIN_DB", &db)
            .env("RUSTY_BRAIN_NAMESPACE", "decisions")
            .current_dir(dir.path());
        cmd
    };
    let _reap = Reap(
        command()
            .arg("serve")
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let run = |args: &[&str]| command().args(args).output().unwrap();
    let json = |args: &[&str]| -> serde_json::Value {
        let out = run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let key = "database/production";
    let create = [
        "decision",
        "write",
        "Database/Production",
        "Use PostgreSQL",
        "--rationale",
        "Needs\x1b[31m transactions",
        "--file",
        "db.rs:2-4",
        "--request-id",
        "db-a",
        "--json",
    ];
    assert!(!run(&create).status.success());
    assert_eq!(
        json(&["decision", "get", key, "--json"])["status"],
        "absent"
    );
    let evidence = b"one\ntwo\nthree\nfour\n";
    std::fs::write(dir.path().join("db.rs"), evidence).unwrap();
    let first = json(&create);
    let a = first["id"].as_str().unwrap();
    assert_eq!(first["replay"], false);
    let replay = serde_json::json!({"id":a,"replay":true});
    assert_eq!(json(&create), replay);
    let mut changed = create;
    changed[5] = "Different rationale";
    let rejected = run(&changed);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("request_id_reused"));
    let mut dependents = Vec::new();
    for claim in ["Deploy the billing service", "Migrate the reporting tables"] {
        let note = json(&["remember", claim, "--json"]);
        let id = note["id"].as_str().unwrap();
        assert!(run(&["link", id, a, "--type", "derived_from"])
            .status
            .success());
        dependents.push(id.to_owned());
    }
    let rival = json(&["remember", "Use a document database", "--json"]);
    assert!(run(&[
        "link",
        rival["id"].as_str().unwrap(),
        a,
        "--type",
        "contradicts"
    ])
    .status
    .success());
    let current = json(&["decision", "get", key, "--json"]);
    assert_eq!(current["holder"]["id"], a);
    assert_eq!(current["holder"]["context"], create[5]);
    assert_eq!(current["holder"]["contested"], true);
    let human = String::from_utf8(run(&["decision", "get", key]).stdout).unwrap();
    assert!(
        human.contains("contested") && human.contains("history") && human.contains("unverified")
    );
    assert!(!human.contains('\x1b'));
    let mut replace = [
        "decision",
        "write",
        key,
        "Use SQLite",
        "--rationale",
        "Single process",
        "--file",
        "db.rs",
        "--request-id",
        "db-b",
        "--supersedes",
        a,
        "--json",
    ];
    let second = json(&replace);
    assert_eq!(json(&replace)["replay"], true);
    replace[9] = "db-stale";
    let stale = run(&replace);
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("stale_plan"));
    assert_eq!(json(&create), replay);
    assert_eq!(
        json(&["decision", "get", key, "--json"])["holder"]["id"],
        second["id"]
    );
    assert_eq!(
        json(&["choices", "--choice-key", key, "--json"])[0]["id"],
        second["id"]
    );
    let history = json(&["history", a, "--json"]);
    assert_eq!(
        history["chain"][0]["evidence"]["anchors"][0]["file_hash"],
        rb_types::content_hash(evidence)
    );
    assert_eq!(history["chain"][1]["id"], second["id"]);
    let detail = String::from_utf8(run(&["history", a]).stdout).unwrap();
    assert!(detail.contains(&format!("file sha256:{}", rb_types::content_hash(evidence))));
    assert!(detail.contains(&format!(
        "range sha256:{}",
        rb_types::content_hash(b"two\nthree\nfour")
    )));
    assert!(!detail.contains('\x1b'));
    let b = second["id"].as_str().unwrap();
    json(&["update", b, "--confidence", "0", "--json"]);
    let restricted = json(&["decision", "get", key, "--json"]);
    assert_eq!(restricted["status"], "restricted");
    assert!(restricted["holder"].is_null());
    let text = String::from_utf8(run(&["decision", "get", key]).stdout).unwrap();
    assert!(text.contains("restricted"));
    for output in [text, restricted.to_string()] {
        assert!(!output.contains("Use SQLite") && !output.contains("Single process"));
    }
    let mut again = create;
    again[9] = "db-occupied";
    let conflict = run(&again);
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("choice_key_conflict"));
    dependents.sort();
    let page = json(&["decision", "impact", a, "--limit", "1", "--json"]);
    assert_eq!(page["truncated"], true);
    assert_eq!(page["items"][0]["id"], dependents[0]);
    let last = json(&[
        "decision",
        "impact",
        a,
        "--after",
        page["next_after"].as_str().unwrap(),
        "--limit",
        "1",
        "--json",
    ]);
    assert_eq!(last["items"][0]["id"], dependents[1]);
    assert_eq!(last["truncated"], false);
    assert!(!run(&["decision", "impact", a, "--limit", "0"])
        .status
        .success());
}
#[test]
fn choice_keys_filter_update_and_show_supersedes_oldest_first() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime/rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let run = |args: &[&str]| {
        cli(&exe, &socket, &db, dir.path(), "choices")
            .args(args)
            .output()
            .unwrap()
    };
    let json = |args: &[&str]| -> serde_json::Value {
        let out = run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    // README commands. Do not sleep between revisions: timestamps can tie.
    let first = json(&[
        "remember",
        "Use reqwest for HTTP",
        "--choice-key",
        "HTTP Client",
        "--json",
    ]);
    let id = first["id"].as_str().unwrap();
    assert_eq!(json(&["get", id, "--json"])["choice_key"], "http-client");
    let other = json(&["remember", "Use reqwest for HTTP tests", "--json"]);
    let other_id = other["id"].as_str().unwrap();
    let list = json(&["list", "--choice-key", "http-client", "--json"]);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], id);
    let recalled = json(&[
        "recall",
        "Use reqwest for HTTP",
        "--choice-key",
        "http-client",
        "--json",
    ]);
    assert_eq!(recalled.as_array().unwrap().len(), 1);
    assert_eq!(recalled[0]["memory"]["choice_key"], "http-client");
    for args in [
        ["remember", "Another answer", "--choice-key", "HTTP_Client"],
        ["update", other_id, "--choice-key", "http-client"],
    ] {
        let out = run(&args);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains(id));
    }
    let second = json(&[
        "remember",
        "Use hyper for HTTP",
        "--supersedes",
        id,
        "--json",
    ]);
    let third = json(&[
        "remember",
        "Use ureq for HTTP",
        "--supersedes",
        second["id"].as_str().unwrap(),
        "--json",
    ]);
    let active = json(&["choices", "--json"]);
    assert_eq!(active.as_array().unwrap().len(), 1);
    assert_eq!(active[0]["id"], third["id"]);
    json(&["update", other_id, "--choice-key", "Test Runner", "--json"]);
    assert_eq!(
        json(&["get", other_id, "--json"])["choice_key"],
        "test-runner"
    );
    let history = json(&[
        "choices",
        "--choice-key",
        "http-client",
        "--history",
        "--json",
    ]);
    assert_eq!(history.as_array().unwrap().len(), 3);
    let readable = run(&["choices", "--history", "--choice-key", "HTTP_Client"]);
    let readable = String::from_utf8(readable.stdout).unwrap();
    assert_eq!(readable.matches("[choice: http-client]").count(), 3);
    assert_eq!(readable.matches("[archived]").count(), 2);
    for (note, expected) in history
        .as_array()
        .unwrap()
        .iter()
        .zip([first, second, third])
    {
        assert_eq!(note["id"], expected["id"]);
        assert_eq!(note["choice_key"], "http-client");
    }
    json(&["update", other_id, "--clear-choice-key", "--json"]);
    assert!(json(&["get", other_id, "--json"])
        .get("choice_key")
        .is_none());
    assert!(!run(&["remember", "bad", "--choice-key", &"x".repeat(90)])
        .status
        .success());
}

#[test]
fn choices_crosses_both_the_list_and_frame_limits() {
    use rb_store::Store;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime/rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    {
        let store = rb_store::SqliteStore::open(&db, 512).unwrap();
        for i in 0..1001 {
            let mut note = rb_types::MemoryNote::new(
                rb_types::Namespace::Project("many".into()),
                "x".repeat(1200),
                rb_types::MemoryType::Insight,
                7,
            );
            note.choice_key = Some(format!("key-{i:04}"));
            note.embedding_model = "deterministic".into();
            store.insert_memory(&note, None).unwrap();
        }
    }
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let out = cli(&exe, &socket, &db, dir.path(), "many")
        .args(["choices", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(rows.len(), 1001);
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row["choice_key"], format!("key-{i:04}"));
    }
}

#[test]
fn choices_conflicts_compare_only_this_project_and_global() {
    use rb_store::Store;
    use rb_types::{LinkType, MemoryLink, MemoryNote, MemoryType, Namespace};
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime/rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    // The store permits cross-project edges, even though CLI link creation does not.
    let (project, global, foreign) = {
        let store = rb_store::SqliteStore::open(&db, 512).unwrap();
        let holder = |ns, content: &str| {
            let mut n = MemoryNote::new(ns, content.into(), MemoryType::Insight, 7);
            n.choice_key = Some("id-format".into());
            n.embedding_model = "deterministic".into();
            store.insert_memory(&n, None).unwrap();
            n.id
        };
        let foreign = holder(Namespace::Project("other".into()), "private answer");
        let project = holder(Namespace::Project("app".into()), "Use UUIDv7");
        let global = holder(Namespace::Global, "Use ULID");
        for source in [&project, &global] {
            store
                .add_link(&MemoryLink {
                    source_id: source.clone(),
                    target_id: foreign.clone(),
                    link_type: LinkType::References,
                    strength: 1.0,
                    reason: "private edge reason".into(),
                    created_at: chrono::Utc::now(),
                })
                .unwrap();
        }
        (project, global, foreign)
    };
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let run = |project: &str, args: &[&str]| {
        let mut cmd = cli(&exe, &socket, &db, dir.path(), project);
        if project.is_empty() {
            // A bare override always means Project. Root has no project basename.
            cmd.current_dir("/").env_remove("RUSTY_BRAIN_NAMESPACE");
        }
        let out = cmd.args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    for (project, key, content) in [
        ("global", "id-format", "not global"),
        ("", "agreement", "Use Rust"),
        ("app", "agreement", "Use Rust"),
        ("", "global-only", "global only"),
        ("app", "local-only", "project only"),
    ] {
        run(project, &["remember", content, "--choice-key", key]);
    }
    let raw = run("app", &["choices", "--conflicts", "--json"]);
    assert!(!raw.contains("private answer"));
    assert!(!raw.contains(&foreign.to_string()));
    assert!(!raw.contains("private edge reason"));
    let rows: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["choice_key"], "id-format");
    for (side, id) in [("project", project), ("global", global)] {
        assert_eq!(rows[0][side]["id"], id.to_string());
        assert_eq!(rows[0][side]["choice_key"], "id-format");
        assert!(rows[0][side].get("links").is_none());
    }
    assert_eq!(rows[0]["project"]["namespace"]["Project"], "app");
    assert_eq!(rows[0]["project"]["content"], "Use UUIDv7");
    assert_eq!(rows[0]["global"]["namespace"], "Global");
    assert_eq!(rows[0]["global"]["content"], "Use ULID");
    let text = run("app", &["choices", "--conflicts"]);
    assert!(text.contains("id-format") && text.contains("Use UUIDv7") && text.contains("Use ULID"));
    assert!(!text.contains("private answer"));
}

#[test]
fn choice_key_restore_rejects_collisions_and_continues() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime/rb.sock");
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");
    let _reap = spawn_daemon(&exe, &socket, &db, dir.path());
    assert!(wait_for_socket(&socket, Duration::from_secs(10)));
    let json = |ns: &str, args: &[&str]| -> serde_json::Value {
        let out = cli(&exe, &socket, &db, dir.path(), ns)
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let keyed = ["remember", "Use nextest", "--choice-key", "test-runner"];
    let holder = json("dest", &keyed);
    json("source", &keyed);
    json(
        "source",
        &["remember", "Use sqlite", "--choice-key", "database"],
    );
    let mut export = json("source", &["export", "--format", "json"]);
    let notes = export["memories"].as_array_mut().unwrap();
    notes.sort_by_key(|m| m["choice_key"] != "test-runner");
    assert_eq!(notes[0]["choice_key"], "test-runner");
    let file = dir.path().join("restore.json");
    std::fs::write(&file, export.to_string()).unwrap();
    let report = json("dest", &["restore", file.to_str().unwrap()]);
    assert_eq!(report["failed"], 1);
    assert_eq!(report["new"], 1);
    assert_eq!(report["rejected"][0]["code"], "choice_key_conflict");
    assert_eq!(report["rejected"][0]["key"], "test-runner");
    assert_eq!(report["rejected"][0]["holder"], holder["id"]);
    let restored = json("dest", &["choices", "--choice-key", "database"]);
    assert_eq!(restored[0]["content"], "Use sqlite");
}
