//! Exercise the real CLI against disposable paths only. In particular no
//! implicit repair, startup, pin acceptance or unfiltered config diagnostics.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use assert_cmd::cargo::cargo_bin;
use serde_json::{json, Value};
use std::fs::{self, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const PRIVATE: &str = "canary-DO-NOT-PRINT";
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::set_permissions(&root, Permissions::from_mode(0o700)).unwrap();
        Self { _dir: dir, root }
    }
    fn cli(&self) -> Command {
        let mut cmd = Command::new(cargo_bin("rusty-brain"));
        cmd.env_clear()
            .current_dir(&self.root)
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", &self.root)
            .env("XDG_STATE_HOME", &self.root)
            .env("RUSTY_BRAIN_DB", self.root.join("memory.db"))
            .env("RUSTY_BRAIN_SOCKET", self.root.join("sock"))
            .env("RUSTY_BRAIN_NAMESPACE", PRIVATE)
            .env("RUST_LOG", "trace");
        cmd
    }
    fn report(&self, cmd: &mut Command, ok: bool) -> Value {
        let out = cmd
            .args(["doctor", "--project", "--json"])
            .output()
            .unwrap();
        let text = self.safe(out, ok);
        let result: Value = serde_json::from_str(&text).expect("project report");
        assert_eq!(result["totals"]["fail"] == 0, ok, "{text}");
        result
    }
    fn safe(&self, output: Output, ok: bool) -> String {
        for stream in [&output.stdout, &output.stderr] {
            let s = String::from_utf8_lossy(stream);
            assert!(
                !s.contains(PRIVATE)
                    && !s.contains(self.root.to_str().unwrap())
                    && !s.contains('\x1b'),
                "unsafe output"
            );
        }
        assert_eq!(output.status.success(), ok, "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }
    fn db(&self) -> PathBuf {
        let path = self.root.join("memory.db");
        fs::write(&path, b"not a database").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        path
    }
    fn listener(&self) -> UnixListener {
        let path = self.root.join("sock");
        let l = UnixListener::bind(&path).unwrap();
        fs::set_permissions(path, Permissions::from_mode(0o600)).unwrap();
        l
    }
}
fn check<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("missing {name}: {report}"))
}
#[test]
fn no_config_home_uses_defaults_with_explicit_service_paths() {
    let f = Fixture::new();
    let mut cmd = f.cli();
    cmd.env_remove("HOME").env_remove("XDG_CONFIG_HOME");
    let report = f.report(&mut cmd, false);
    assert_eq!(check(&report, "configuration")["status"], "ok");
    assert_eq!(check(&report, "provider")["reason"], "deterministic");
    assert_eq!(check(&report, "socket")["status"], "fail");
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 0);
}

#[test]
fn absent_service_and_invalid_config_have_parity_without_side_effects() {
    let f = Fixture::new();
    let report = f.report(&mut f.cli(), false);
    assert_eq!(check(&report, "socket")["status"], "fail");
    assert_eq!(check(&report, "provider")["reason"], "deterministic");
    assert_eq!(check(&report, "vectors")["status"], "unknown");
    let human = f.safe(
        f.cli().args(["doctor", "--project"]).output().unwrap(),
        false,
    );
    for row in report["checks"].as_array().unwrap() {
        for key in ["scope", "source", "name", "reason", "status", "hint"] {
            assert!(human.contains(row[key].as_str().unwrap()), "{key} in {row}");
        }
    }
    for args in [
        ["--accept-namespace-override", "doctor", "--project"],
        ["doctor", "--project", "--accept-namespace-override"],
    ] {
        let rejected = f.cli().args(args).output().unwrap();
        assert_eq!(rejected.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("namespace override"));
        assert!(f.safe(rejected, false).is_empty());
    }
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 0);
    let dir = f.root.join("rusty-brain");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("config.toml"), format!("{PRIVATE} = [\x1b")).unwrap();
    let report = f.report(&mut f.cli(), false);
    assert_eq!(check(&report, "configuration")["status"], "fail");
    assert_eq!(check(&report, "provider")["status"], "unknown");
    assert_eq!(check(&report, "cli")["status"], "ok");
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    assert_eq!(fs::read_dir(f.root).unwrap().count(), 1);
}

fn receive(stream: &mut UnixStream) -> Value {
    let mut header = [0; 4];
    stream.read_exact(&mut header).unwrap();
    let mut bytes = vec![0; u32::from_be_bytes(header) as usize];
    stream.read_exact(&mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}
fn send(stream: &mut UnixStream, msg: Value) {
    let bytes = serde_json::to_vec(&msg).unwrap();
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(&bytes).unwrap();
}
fn readiness(db: &Path) -> Value {
    let md = db.metadata().unwrap();
    json!({"namespace":format!("project:{PRIVATE}"),"db_path":db,"db_file_identity":[md.dev(),md.ino()],"site_matches":true,
        "writer_alive":true,"enrichment_active":false,"model":rb_embed::DeterministicProvider::MODEL_ID,"dimension":512,
        "input_version":rb_daemon::EMBEDDING_INPUT_VERSION,"db_model":rb_embed::DeterministicProvider::MODEL_ID,"db_dimension":512,
        "coverage":{"live":3,"missing":1,"stale":1,"current":1,"pending":2}})
}
fn respond(f: &Fixture, cmd: &mut Command, reply: Option<Value>, ok: bool) -> Value {
    let listener = f.listener();
    let thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let hello = receive(&mut stream);
        assert!(hello["identity"].is_null());
        assert!(hello["namespace"].to_string().contains(PRIVATE));
        let mut caps = vec!["anchors", "agent_decisions"];
        if reply.is_some() {
            caps.push("project_readiness");
        }
        send(
            &mut stream,
            json!({"ok":true,"contract_version":5,"capabilities":caps}),
        );
        if let Some(r) = reply {
            assert_eq!(receive(&mut stream)["op"], "ProjectReadiness");
            send(
                &mut stream,
                json!({"result":"ProjectReadiness","readiness":r}),
            );
        }
        assert_eq!(stream.read(&mut [0u8]).unwrap(), 0);
    });
    let report = f.report(cmd, ok);
    thread.join().unwrap();
    fs::remove_file(f.root.join("sock")).unwrap();
    report
}

#[test]
fn private_inputs_do_not_reach_either_renderer_and_absent_counts_are_not_zero() {
    let f = Fixture::new();
    let dir = f.root.join(format!("{PRIVATE}\x1b[31m"));
    fs::create_dir_all(dir.join(".claude")).unwrap();
    let private = format!("{PRIVATE}\x1b[33m");
    fs::write(
        dir.join(".claude/settings.json"),
        json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":private}]}]}}).to_string(),
    )
    .unwrap();
    let file = f.root.join("rusty-brain/config.toml");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        format!("{PRIVATE} = true\n[enrich]\nbase_url = 'https://{PRIVATE}.invalid'\n"),
    )
    .unwrap();
    let db = f.db();
    let mut empty = readiness(&db);
    empty["coverage"] = json!({"live":0,"missing":0,"current":0,"stale":0,"pending":0});
    let report = respond(&f, f.cli().current_dir(&dir), Some(empty.clone()), true);
    assert_eq!(check(&report, "vectors")["reason"], "empty");
    assert_eq!(check(&report, "configuration")["status"], "warn");
    assert_eq!(check(&report, "enrichment")["status"], "warn");
    empty["site_matches"] = Value::Null;
    let report = respond(&f, f.cli().current_dir(&dir), Some(empty), true);
    assert_eq!(check(&report, "identity_match")["status"], "unknown");
    assert_eq!(check(&report, "vectors")["status"], "unknown");
    let l = f.listener();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = l.accept().unwrap();
        let _ = receive(&mut stream);
        send(
            &mut stream,
            json!({"ok":false,"contract_version":5,"error":private}),
        );
    });
    let text = f.safe(
        f.cli()
            .current_dir(&dir)
            .args(["doctor", "--project"])
            .output()
            .unwrap(),
        false,
    );
    assert!(text.contains("handshake_rejected"));
    peer.join().unwrap();
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert_eq!(fs::read(&db).unwrap(), b"not a database");
}

#[test]
fn project_scope_and_verified_counts_only_on_consistent_observations() {
    let f = Fixture::new();
    let db = f.db();
    let normal = readiness(&db);
    let report = respond(&f, &mut f.cli(), Some(normal.clone()), true);
    assert_eq!(check(&report, "vectors")["facts"], normal["coverage"]);
    assert_eq!(check(&report, "provider")["status"], "warn");
    let legacy = respond(&f, &mut f.cli(), None, true);
    assert_eq!(check(&legacy, "protocol")["status"], "warn");
    assert_eq!(check(&legacy, "protocol")["facts"]["agent_decisions"], true);
    assert_eq!(check(&legacy, "vectors")["status"], "unknown");
    for (field, bad) in [
        ("namespace", json!("global")),
        ("db_path", json!("/foreign")),
        ("site_matches", json!(false)),
        ("db_file_identity", json!([0, 1])),
    ] {
        let mut input = normal.clone();
        input[field] = bad;
        let report = respond(&f, &mut f.cli(), Some(input), false);
        assert_eq!(check(&report, "vectors")["status"], "unknown");
        assert_eq!(check(&report, "serving")["status"], "unknown");
    }
    let mut inconsistent = normal.clone();
    inconsistent["coverage"]["pending"] = json!(3);
    let invalid = respond(&f, &mut f.cli(), Some(inconsistent), false);
    assert_eq!(check(&invalid, "vectors")["status"], "unknown");
    let mut dead = normal.clone();
    dead["writer_alive"] = json!(false);
    let report = respond(&f, &mut f.cli(), Some(dead), false);
    assert_eq!(check(&report, "writer")["status"], "fail");
    let mut drift = normal.clone();
    drift["input_version"] = json!(PRIVATE);
    drift["enrichment_active"] = json!(true);
    let report = respond(&f, &mut f.cli(), Some(drift), true);
    assert_eq!(check(&report, "input_version")["status"], "warn");
    assert_eq!(check(&report, "serving_enrichment")["status"], "warn");
    let mut swapped = normal.clone();
    swapped["model"] = json!(PRIVATE);
    swapped["db_model"] = json!(PRIVATE);
    let report = respond(&f, &mut f.cli(), Some(swapped), false);
    assert_eq!(check(&report, "serving")["status"], "fail");
    let alias = f.root.join("alias");
    std::os::unix::fs::symlink(&db, &alias).unwrap();
    let report = respond(
        &f,
        f.cli().env("RUSTY_BRAIN_DB", alias),
        Some(normal.clone()),
        true,
    );
    assert_eq!(check(&report, "vectors")["facts"]["missing"], 1);
    fs::rename(&db, f.root.join("old")).unwrap();
    f.db();
    let replaced = respond(&f, &mut f.cli(), Some(normal), false);
    assert_eq!(check(&replaced, "vectors")["status"], "unknown");
    assert_eq!(fs::read(&db).unwrap(), b"not a database");
    assert!(!f.root.join("memory.db-wal").exists());
}

#[test]
fn masked_frontmatter_differs_from_environment_even_without_a_flag() {
    let f = Fixture::new();
    let repo = f.root.join("repo");
    fs::create_dir(&repo).unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .env_clear()
        .env("HOME", &f.root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    fs::write(repo.join("CLAUDE.md"), "---\nproject: repo\n---\n").unwrap();
    let report = f.report(f.cli().current_dir(&repo), false);
    let identity = &check(&report, "identity")["facts"];
    assert_eq!(identity["detected_source"], "frontmatter");
    assert_eq!(identity["detected_scope"], "project");
    assert_eq!(identity["effective_differs_from_detection"], true);
    assert_eq!(
        check(&report, "launch_projection")["facts"]["without_flag_differs"],
        false
    );
}

#[test]
fn no_guessed_scope_or_unsafe_connection() {
    let f = Fixture::new();
    let db = f.db();
    let l = f.listener();
    l.set_nonblocking(true).unwrap();
    let report = f.report(f.cli().env_remove("RUSTY_BRAIN_NAMESPACE"), true);
    assert_eq!(check(&report, "protocol")["status"], "unknown");
    assert_eq!(
        l.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    for (path, mode) in [
        (db, 0o600),
        (f.root.join("sock"), 0o600),
        (f.root.clone(), 0o700),
    ] {
        fs::set_permissions(&path, Permissions::from_mode(mode | 0o010)).unwrap();
        f.report(&mut f.cli(), false);
        assert_eq!(
            l.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
    }
    drop(l);
    let report = f.report(&mut f.cli(), false);
    assert_eq!(check(&report, "protocol")["reason"], "unreachable");
}

#[test]
fn stalled_handshake_is_bounded() {
    let f = Fixture::new();
    f.db();
    let listener = f.listener();
    let start = std::time::Instant::now();
    let report = f.report(&mut f.cli(), false);
    assert_eq!(check(&report, "protocol")["reason"], "timeout");
    assert!(start.elapsed() < Duration::from_secs(10));
    drop(listener);
}

#[cfg(feature = "local")]
#[test]
fn passive_cache_inspection_prefers_hf_home_then_fastembed_cache() {
    let f = Fixture::new();
    let pin = &rb_embed::ALL_MINILM_L6_V2;
    let cache = f.root.join("cache");
    let repo = cache.join(format!("models--{}", pin.repo.replace('/', "--")));
    let snapshot = repo.join("snapshots").join(pin.revision);
    fs::create_dir_all(&snapshot).unwrap();
    fs::create_dir(repo.join("refs")).unwrap();
    fs::write(repo.join("refs").join(pin.revision), pin.revision).unwrap();
    let config = snapshot.join(pin.config.name);
    fs::write(&config, PRIVATE).unwrap();

    let missing = f.root.join("missing");
    for (hf_home, fastembed, expected) in [
        (Some(&cache), &missing, "corrupt"),
        (Some(&missing), &cache, "missing"),
        (None, &cache, "corrupt"),
    ] {
        let mut cmd = f.cli();
        cmd.env("RB_EMBED_BACKEND", "local")
            .env("FASTEMBED_CACHE_DIR", fastembed);
        if let Some(root) = hf_home {
            cmd.env("HF_HOME", root);
        }
        let report = f.report(&mut cmd, false);
        assert_eq!(check(&report, "cache")["reason"], expected);
    }
    assert!(!missing.exists());
    assert_eq!(fs::read_to_string(config).unwrap(), PRIVATE);
    assert_eq!(fs::read_dir(snapshot).unwrap().count(), 1);
}

#[test]
fn exposure_and_migration_consent_are_independent_of_local_precedence() {
    let f = Fixture::new();
    let report = f.report(
        f.cli()
            .env("VOYAGE_API_KEY", PRIVATE)
            .env("RB_ENRICH_BASE_URL", PRIVATE)
            .env("RB_ACCEPT_MODEL_CHANGE", "true"),
        false,
    );
    assert_eq!(check(&report, "provider")["reason"], "voyage");
    for name in ["enrichment", "model_change"] {
        assert_eq!(check(&report, name)["status"], "warn");
    }
    let report = f.report(f.cli().env("VOYAGE_API_KEY", "  "), false);
    assert_eq!(check(&report, "provider")["reason"], "deterministic");
    let report = f.report(
        f.cli()
            .env("VOYAGE_API_KEY", PRIVATE)
            .env("RB_LOCAL_MODEL", PRIVATE),
        false,
    );
    assert_eq!(check(&report, "provider")["status"], "fail");
    let report = f.report(
        f.cli()
            .env("RB_EMBED_BACKEND", "local")
            .env("HF_HOME", f.root.join("not-created")),
        false,
    );
    if cfg!(feature = "local") {
        assert_eq!(check(&report, "cache")["reason"], "missing");
    } else {
        assert_eq!(check(&report, "provider")["reason"], "local_not_compiled");
    }
    assert!(!f.root.join("not-created").exists());
}
