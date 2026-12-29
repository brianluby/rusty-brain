//! Exercise project mode as a separate process: no inherited overrides or real state.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use rb_config::namespace::{NamespacePins, REPO_CONFIG_FILE};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Fixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    root: PathBuf,
    pins: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let root = home.join("checkout");
        let pins = home.join("state/rusty-brain/namespace-pins.toml");
        let fixture = Self {
            _temp: temp,
            home,
            root,
            pins,
        };
        fixture.repository(&fixture.root);
        fixture
    }

    fn command(&self, program: &str, dir: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(dir)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join("config"))
            .env("XDG_DATA_HOME", self.home.join("data"))
            .env("XDG_STATE_HOME", self.home.join("state"))
            .env("XDG_CACHE_HOME", self.home.join("cache"))
            .env("XDG_RUNTIME_DIR", self.home.join("runtime"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env(rb_config::SOCKET_ENV, self.home.join("offline.sock"))
            .env(rb_config::DB_ENV, self.home.join("offline.db"));
        cmd
    }

    fn repository(&self, dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        self.git(dir, &["init", "-q", "-b", "main"]);
        fs::write(dir.join("README.md"), "PRIVATE SEED MATERIAL\n").unwrap();
        self.git(dir, &["add", "README.md"]);
        self.git(dir, &["commit", "-qm", "base"]);
    }

    fn git(&self, dir: &Path, args: &[&str]) {
        let output = self
            .command("git", dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    fn cli(&self) -> Command {
        self.command(env!("CARGO_BIN_EXE_rusty-brain"), &self.root)
    }

    fn execute(&self, cmd: &mut Command, success: bool) -> Output {
        let snapshot = || {
            ["index", "HEAD", "refs/heads/main", "config"]
                .map(|file| fs::read(self.root.join(".git").join(file)).unwrap())
        };
        let before = snapshot();
        let pins = fs::read(&self.pins).ok();
        let output = cmd.output().unwrap();
        assert_eq!(output.status.success(), success, "{cmd:?}: {output:?}");
        assert_eq!(snapshot(), before);
        assert_eq!(fs::read(&self.pins).ok(), pins);
        for path in [
            "offline.sock",
            "offline.db",
            "data",
            "runtime",
            "cache",
            "config",
        ] {
            assert!(!self.home.join(path).exists(), "unexpected {path}");
        }
        for bytes in [&output.stdout, &output.stderr] {
            let msg = String::from_utf8_lossy(bytes);
            for secret in [
                self.home.to_str().unwrap(),
                "PRIVATE SEED",
                "unrelated-pin",
                "AKIA1234567890ABCDEF",
                "\x1b",
                "hidden-file-value",
            ] {
                assert!(!msg.contains(secret), "leak in {msg:?}");
            }
        }
        output
    }

    fn json(&self, cmd: &mut Command, success: bool) -> Value {
        let output = self.execute(cmd.arg("--json"), success);
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn project(&self, args: &[&str], success: bool) -> Value {
        self.json(self.cli().args(["init", "--project"]).args(args), success)
    }

    fn pin(&self, name: &str) {
        let mut pins = NamespacePins::default();
        pins.insert(&self.root, name);
        pins.insert(&self.home, "unrelated-pin");
        pins.save_to(&self.pins).unwrap();
    }
}

#[test]
fn preview_ignores_rejected_claim_and_never_imports_or_pins() {
    let f = Fixture::new();
    fs::write(
        f.root.join("CLAUDE.md"),
        "---\nproject: rejected\n---\nhidden-file-value",
    )
    .unwrap();
    let report = f.project(&["--name", "team-api"], true);
    assert_eq!(report["effective"]["scope"], "project:checkout");
    assert_eq!(report["effective"]["source"], "git_root");
    assert_eq!(report["claim"], "rejected");
    assert_eq!(report["pin"], "missing");
    assert_eq!(report["post_commit"]["scope"], "project:team-api");
    assert_eq!(report["target"], REPO_CONFIG_FILE);
    assert_eq!(report["decision"], "would_create");
    assert_eq!(report["blockers"], serde_json::json!([]));
    assert!(report["next_action"].as_str().unwrap().contains("--apply"));
    assert!(report["coverage"].as_str().unwrap().contains("limited"));
    assert!(!f.root.join(REPO_CONFIG_FILE).exists());
    assert!(!f.home.join("state").exists());
    let mut pins = NamespacePins::default();
    pins.insert(&f.home, "unrelated-pin");
    pins.save_to(&f.pins).unwrap();
    let text = f.execute(
        f.cli().args(["init", "--project", "--name", "team-api"]),
        true,
    );
    let text = String::from_utf8(text.stdout).unwrap();
    for field in [
        "project:checkout",
        "git_root",
        "rejected",
        "project:team-api",
        REPO_CONFIG_FILE,
        "would_create",
        "--apply",
        "commit",
    ] {
        assert!(text.contains(field), "{field} missing in {text}");
    }
    fs::write(&f.pins, "").unwrap();
    assert_eq!(f.project(&[], true)["effective"], report["effective"]);
}

#[test]
fn project_parse_errors_redact_arguments_but_help_still_works() {
    let f = Fixture::new();
    for mode in ["init", "doctor"] {
        let error = f.execute(
            f.cli()
                .args([mode, "--project", "hidden-file-value\x1b[31m"]),
            false,
        );
        assert_eq!(error.status.code(), Some(2));
        assert!(error.stdout.is_empty());
        assert!(String::from_utf8_lossy(&error.stderr).contains(&format!("{mode} --help")));

        let help = f.execute(f.cli().args([mode, "--project", "--help"]), true);
        assert!(String::from_utf8_lossy(&help.stdout).contains("--project"));
        assert!(help.stderr.is_empty());
    }
}

#[test]
fn invalid_combinations_are_rejected_before_resolution_or_startup() {
    let f = Fixture::new();
    fs::write(f.root.join("CLAUDE.md"), "---\nproject: rejected\n---\n").unwrap();
    for args in [
        &["--accept-namespace-override", "init", "--project"][..],
        &["init", "--project", "--accept-namespace-override"],
        &["init", "--project", "--apply"],
        &["init", "--name", "name"],
        &["init", "--apply", "--name", "name"],
        &["init", "--compare", "."],
        &["init", "--previous-name", "name"],
    ] {
        f.execute(f.cli().args(args), false);
    }
    assert!(!f.pins.exists());
    f.pin("preserved");
    for flag in [
        "--yes",
        "-y",
        "--dry-run",
        "--max-files=50",
        "--max-bytes=65536",
        "--importance=6",
        "--list-batches",
        "--undo=batch",
        "--accept-namespace-override",
    ] {
        f.execute(f.cli().args(["init", "--project", flag]), false);
    }
    for flag in ["--compare=.", "--previous-name=old"] {
        f.execute(
            f.cli()
                .args(["init", "--project", "--apply", "--name=name", flag]),
            false,
        );
    }
    assert!(!f.root.join(REPO_CONFIG_FILE).exists());
}

#[test]
fn hidden_committed_name_and_override_order_are_visible_even_when_blocked() {
    let f = Fixture::new();
    let file = f.root.join(REPO_CONFIG_FILE);
    fs::write(&file, "namespace = 'shared'\nextra = 'hidden-file-value'\n").unwrap();
    f.git(&f.root, &["add", REPO_CONFIG_FILE]);
    f.git(&f.root, &["commit", "-qm", "name"]);
    let args = [
        "init",
        "--project",
        "--namespace",
        "chosen",
        "--name",
        "shared",
    ];
    let report = f.json(
        f.cli().args(args).env(rb_config::NAMESPACE_ENV, "env"),
        true,
    );
    assert_eq!(report["effective"]["scope"], "project:chosen");
    assert_eq!(report["effective"]["source"], "flag");
    assert_eq!(report["detected"]["scope"], "project:shared");
    assert_eq!(report["detected"]["source"], "committed");
    assert_eq!(report["flag_override"], true);
    assert_eq!(report["env_override"], true);
    assert_eq!(report["post_commit"]["scope"], "project:shared");
    assert_eq!(report["masked"], true);
    assert_eq!(report["decision"], "blocked");
    let text = f.execute(
        f.cli().args(args).env(rb_config::NAMESPACE_ENV, "env"),
        true,
    );
    let text = String::from_utf8(text.stdout).unwrap();
    for field in [
        "project:chosen",
        "project:shared",
        "committed",
        "blocked",
        "--namespace",
        "RUSTY_BRAIN_NAMESPACE",
    ] {
        assert!(text.contains(field), "{field} missing in {text}");
    }
    let report = f.project(&["--namespace", "  "], true);
    assert_eq!(report["effective"], report["detected"]);
    let report = f.project(&["--namespace", "global"], true);
    assert_eq!(report["effective"]["scope"], "project:global");
    let report = f.json(
        f.cli()
            .args(["init", "--project", "--name", "shared", "--apply"])
            .env(rb_config::NAMESPACE_ENV, "shared"),
        false,
    );
    assert_eq!(report["decision"], "blocked");
    assert!(report["next_action"]
        .as_str()
        .unwrap()
        .contains("RUSTY_BRAIN_NAMESPACE"));
    assert_eq!(
        f.project(&["--name", "shared", "--apply"], true)["decision"],
        "active"
    );
}

#[test]
fn untrusted_values_and_unknown_inputs_never_become_safe_defaults() {
    let f = Fixture::new();
    let file = f.root.join(REPO_CONFIG_FILE);
    fs::write(&file, "namespace = 'AKIA1234567890ABCDEF'\n").unwrap();
    f.git(&f.root, &["add", REPO_CONFIG_FILE]);
    f.git(&f.root, &["commit", "-qm", "name"]);
    for arg in [
        "\x1b[1mcontrol",
        f.home.to_str().unwrap(),
        "$(echo hidden-file-value)",
        "password=hidden-file-value",
    ] {
        for json in [false, true] {
            let mut cmd = f.cli();
            cmd.args(["init", "--project", "--namespace", arg]);
            if json {
                cmd.arg("--json");
            }
            f.execute(&mut cmd, true);
        }
    }
    fs::write(&file, vec![b'a'; 1024 * 1024 + 1]).unwrap();
    let report = f.project(&["--name", "new"], true);
    assert_eq!(report["disk"], "unknown");
    assert_eq!(report["decision"], "blocked");
    f.project(&["--name", "new", "--apply"], false);
    assert_eq!(fs::metadata(&file).unwrap().len(), 1024 * 1024 + 1);
    let outside = f.home.join("outside");
    fs::create_dir(&outside).unwrap();
    let report = f.json(
        f.cli()
            .current_dir(&outside)
            .args(["init", "--project", "--name", "new"]),
        true,
    );
    assert_eq!(report["checkout"], "outside");
    assert_eq!(report["effective"]["source"], "cwd");
    assert_eq!(report["decision"], "blocked");
    f.execute(
        f.cli()
            .current_dir(&outside)
            .args(["init", "--project", "--name", "new", "--apply"]),
        false,
    );
    assert!(!outside.join(REPO_CONFIG_FILE).exists());
}

#[test]
fn bounded_comparisons_distinguish_aliases_and_risks_without_using_overrides() {
    let f = Fixture::new();
    let same = f.home.join("other/checkout");
    f.repository(&same);
    fs::create_dir(same.join("src")).unwrap();
    f.repository(&f.home.join("sibling"));
    f.git(&f.root, &["worktree", "add", "--detach", "../linked"]);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&same, f.home.join("alias")).unwrap();
    let mut cmd = f.cli();
    cmd.args([
        "init",
        "--project",
        "--namespace",
        "forced",
        "--name",
        "sibling",
        "--compare",
        "../other/checkout",
        "--compare",
        "../other/checkout/src",
        "--compare",
        ".",
        "--compare",
        "../sibling",
        "--compare",
        "../linked",
        "--compare",
        "../missing",
        "--previous-name",
        "checkout",
        "--previous-name",
        "sibling",
        "--previous-name",
        "old",
        "--previous-name",
        "global",
    ]);
    #[cfg(unix)]
    cmd.args(["--compare", "../alias"]);
    let report = f.json(&mut cmd, true);
    let rows = report["comparisons"].as_array().unwrap();
    assert_eq!(rows.len(), 8);
    assert_eq!(rows[0]["current"], "possible_sharing");
    assert_eq!(rows[0]["proposed"], "possible_split");
    assert_eq!(rows[1]["input"], "compare 4");
    assert_eq!(rows[1]["current"], "possible_split");
    assert_eq!(rows[1]["proposed"], "possible_sharing");
    assert_eq!(rows[2]["scope"], "project:linked");
    assert_eq!(rows[3]["current"], "unknown");
    assert_eq!(rows[3]["proposed"], "unknown");
    assert_eq!(rows[4]["current"], "same_project");
    assert_eq!(rows[4]["proposed"], "possibly_stranded");
    assert_eq!(rows[5]["proposed"], "same_project");
    assert_eq!(rows[6]["current"], "possibly_stranded");
    assert_eq!(rows[7]["scope"], "project:global");
    assert_eq!(report["possibly_stranded"], true);
    assert!(report["coverage"].as_str().unwrap().contains("unknown"));
    for flag in ["--compare=../missing", "--previous-name=old"] {
        let mut cmd = f.cli();
        cmd.args(["init", "--project"]).args([flag; 16]);
        f.execute(&mut cmd, true);
        f.execute(cmd.arg(flag), false);
    }
    f.execute(
        f.cli()
            .args(["init", "--project", "--previous-name=project:old"]),
        false,
    );
}

#[test]
fn apply_refuses_invalid_names_conflicting_claims_and_bad_pins() {
    let f = Fixture::new();
    let target = f.root.join(REPO_CONFIG_FILE);
    for name in [
        "",
        " ",
        "global",
        ".",
        "..",
        "project:p",
        "x/y",
        "x\\y",
        "first\nsecond",
        " leading",
        "trailing ",
        &"é".repeat(65),
        "AKIA1234567890ABCDEF",
    ] {
        f.execute(
            f.cli()
                .args(["init", "--project", "--name", name, "--apply"]),
            false,
        );
        assert!(!target.exists());
    }
    let apply = ["--name", "team", "--apply"];
    f.project(&["--namespace", "team", "--apply", "--name", "team"], false);
    fs::write(f.root.join("CLAUDE.md"), "---\nproject: old\n---\n").unwrap();
    for pin in ["old", "team"] {
        f.pin(pin);
        let report = f.project(&apply, false);
        assert_eq!(report["decision"], "blocked");
        assert!(!report["blockers"].as_array().unwrap().is_empty());
    }
    fs::write(&f.pins, "[bad pin").unwrap();
    let report = f.project(&apply, false);
    assert_eq!(report["pin"], "invalid");
    assert!(!target.exists());
    fs::remove_file(&f.pins).unwrap();
    let quoted = "api \"blue\"";
    assert_eq!(
        f.project(&["--name", quoted, "--apply"], true)["decision"],
        "created_pending"
    );
    f.git(&f.root, &["add", REPO_CONFIG_FILE]);
    f.git(&f.root, &["commit", "-qm", "quoted"]);
    assert_eq!(
        f.project(&["--name", quoted, "--apply"], true)["decision"],
        "active"
    );
}

#[test]
fn divergent_or_staged_only_identity_is_never_repaired() {
    let f = Fixture::new();
    let path = f.root.join(REPO_CONFIG_FILE);
    let apply = ["--apply", "--name", "team"];
    let local = "namespace = 'team'\n# custom\n";
    fs::write(&path, local).unwrap();
    f.project(&apply, false);
    assert_eq!(fs::read_to_string(&path).unwrap(), local);
    f.git(&f.root, &["add", REPO_CONFIG_FILE]);
    fs::remove_file(&path).unwrap();
    f.project(&apply, false);
    assert!(!path.exists());
    f.git(&f.root, &["commit", "-qm", "staged"]);
    f.project(&apply, false);
    assert!(!path.exists());
    fs::write(&path, "namespace = 'other'\n").unwrap();
    f.project(&apply, false);
    f.git(&f.root, &["add", REPO_CONFIG_FILE]);
    f.project(&apply, false);
    assert_eq!(fs::read_to_string(&path).unwrap(), "namespace = 'other'\n");
    f.git(&f.root, &["commit", "-qm", "other"]);
    f.project(&apply, false);
    assert_eq!(fs::read_to_string(&path).unwrap(), "namespace = 'other'\n");
}

#[test]
fn nested_apply_is_create_only_activation_and_rollback_are_manual() {
    let f = Fixture::new();
    let path = f.root.join(REPO_CONFIG_FILE);
    let src = f.root.join("src");
    fs::create_dir(&src).unwrap();
    fs::write(f.root.join("README.md"), "dirty").unwrap();
    let mut pins = NamespacePins::default();
    pins.insert(&f.home, "unrelated-pin");
    pins.save_to(&f.pins).unwrap();
    let apply = || {
        f.json(
            f.cli()
                .current_dir(&src)
                .args(["init", "--project", "--apply", "--name", "team-api"]),
            true,
        )
    };
    let created = apply();
    assert_eq!(created["decision"], "created_pending");
    assert_eq!(created["effective"]["scope"], "project:checkout");
    assert_eq!(created["post_commit"]["scope"], "project:team-api");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "namespace = \"team-api\"\n"
    );
    assert!(!src.join(REPO_CONFIG_FILE).exists());
    fs::remove_file(&path).unwrap();
    assert_eq!(apply()["decision"], "created_pending");
    let initial = path.metadata().unwrap();
    assert_eq!(apply()["decision"], "pending");
    f.git(&f.root, &["add", REPO_CONFIG_FILE]);
    let staged = apply();
    assert_eq!(staged["decision"], "pending");
    assert_eq!(staged["effective"]["scope"], "project:checkout");
    f.git(&f.root, &["commit", "-qm", "activate"]);
    let active = apply();
    assert_eq!(active["decision"], "active");
    assert_eq!(active["effective"]["scope"], "project:team-api");
    assert_eq!(
        path.metadata().unwrap().modified().unwrap(),
        initial.modified().unwrap()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(path.metadata().unwrap().ino(), initial.ino());
        assert_eq!(initial.mode() & 0o077, 0);
    }
    f.git(&f.root, &["revert", "--no-edit", "HEAD"]);
    assert_eq!(
        f.project(&[], true)["effective"]["scope"],
        "project:checkout"
    );
    assert!(!path.exists());
    assert_eq!(
        fs::read_to_string(f.root.join("README.md")).unwrap(),
        "dirty"
    );
}
