//! OpenSpec 7.1: follow one hook-captured summary through both evidence reviews.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use assert_cmd::prelude::*;
use rb_types::{content_hash, AnchorStatus, Namespace, ReviewAction, ReviewPlan, ReviewReason};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

struct Reap(Child);

impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// The hook belongs to another package: a focused test run doesn't build it
// or set CARGO_BIN_EXE_rusty-brain-hooks. Ask Cargo for the actual artifact.
fn hooks_bin() -> PathBuf {
    let build = Command::new(env!("CARGO"))
        .args([
            "build",
            "--offline",
            "--locked",
            "-p",
            "rb-hooks",
            "--bin",
            "rusty-brain-hooks",
            "--message-format=json",
        ])
        .assert()
        .success();
    String::from_utf8_lossy(&build.get_output().stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|msg| msg["target"]["name"] == "rusty-brain-hooks" && msg["executable"].is_string())
        .map(|msg| PathBuf::from(msg["executable"].as_str().unwrap()))
        .expect("Cargo did not produce rusty-brain-hooks")
}

#[tokio::test]
async fn session_summary_reaffirms_file_then_flags_superseded_source() -> anyhow::Result<()> {
    let hooks = hooks_bin();
    let exe = Path::new(env!("CARGO_BIN_EXE_rusty-brain"));
    let dir = tempfile::tempdir()?;
    let repo = dir.path().join("ledger");
    std::fs::create_dir(&repo)?;
    let socket = dir.path().join("runtime/rb.sock");
    let command = |bin: &Path| {
        let mut cmd = Command::new(bin);
        cmd.current_dir(&repo)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("XDG_CACHE_HOME", dir.path())
            .env("RUSTY_BRAIN_SOCKET", &socket)
            .env("RUSTY_BRAIN_DB", dir.path().join("rb.db"));
        cmd
    };
    let git = |args: &[&str]| {
        command(Path::new("git"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "commit.gpgsign=false"])
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
            .args(args)
            .assert()
            .success();
    };
    git(&["init", "-q"]);
    let _daemon = Reap(command(exe).arg("serve").spawn()?);
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::os::unix::net::UnixStream::connect(&socket).is_err() {
        assert!(Instant::now() < deadline, "daemon did not bind {socket:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let cli = |args: &[&str]| {
        let out = command(exe).arg("--json").args(args).assert().success();
        serde_json::from_slice::<Value>(&out.get_output().stdout).expect("CLI JSON")
    };
    let hook = |mut event: Value| {
        event["session_id"] = json!("ledger-session");
        event["cwd"] = json!(repo);
        let out = assert_cmd::Command::from_std(command(&hooks))
            .args(["--agent", "claude-code"])
            .write_stdin(event.to_string())
            .assert()
            .success();
        let reply: Value = serde_json::from_slice(&out.get_output().stdout).expect("hook JSON");
        assert_eq!(reply["continue"], true);
    };

    let source = cli(&["remember", "Store invoice totals in integer cents"]);
    let source_id = source["id"].as_str().unwrap();
    let read = cli(&["get", source_id]);
    // Claude Code reports the MCP get result as a string of JSON.
    hook(json!({
        "hook_event_name": "PostToolUse", "tool_name": "mcp__rusty-brain__get",
        "tool_input": {"id": source_id}, "tool_response": json!({"memory": read}).to_string()
    }));
    let file = repo.join("invoice.rs");
    let original = "type Cents = i32;\n";
    std::fs::write(&file, original)?;
    hook(json!({
        "hook_event_name": "PostToolUse", "tool_name": "Write",
        "tool_input": {"file_path": "invoice.rs", "content": original},
        "tool_response": {"type": "create"}
    }));
    // A clean tree at SessionEnd means the anchor must come from the Write hook.
    git(&["add", "invoice.rs"]);
    git(&["commit", "-qm", "Add invoice totals"]);
    hook(json!({"hook_event_name": "SessionEnd", "reason": "other"}));

    let summaries = cli(&["list", "--source", "hook"]);
    assert_eq!(summaries.as_array().unwrap().len(), 1, "{summaries}");
    let summary_id = summaries[0]["id"].as_str().unwrap();
    let summary = cli(&["get", summary_id]);
    assert_eq!(summary["session_id"], "ledger-session");
    assert_eq!(summary["anchors"][0]["value"], "invoice.rs");
    assert_eq!(
        summary["anchors"][0]["file_hash"],
        content_hash(original.as_bytes())
    );
    assert!(
        summary["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|link| { link["link_type"] == "DerivedFrom" && link["target_id"] == source_id }),
        "{summary}"
    );

    let edited = "type Cents = i64;\n";
    std::fs::write(file, edited)?;
    let report = cli(&["anchors", "verify"]);
    assert_eq!(report["changed"], 1, "{report}");
    assert_eq!(report["recorded"], 1);
    let review = || serde_json::from_value::<ReviewPlan>(cli(&["review"])).unwrap();
    let plan = review();
    let item = plan
        .items
        .iter()
        .find(|i| i.reason == ReviewReason::AnchorChanged)
        .expect("summary should have an anchor_changed review");
    assert_eq!(item.members[0].id.to_string(), summary_id);
    assert_eq!(item.drift[0].path, "invoice.rs");
    assert_eq!(item.drift[0].status, AnchorStatus::Changed);

    // Interactive review requires a TTY. Use its real keep path against the daemon.
    let mut client =
        rb_proto::Client::connect(&socket, Namespace::Project("ledger".into())).await?;
    let keep = ReviewAction::Keep {
        bump: false,
        observations: vec![],
        state: None,
    };
    let action = rusty_brain::anchors::reaffirm_action(&mut client, &repo, item, keep).await?;
    let resolved = client.resolve_listed_item(item, action, None).await?;
    assert_eq!(resolved.action, "keep");
    assert_eq!(
        cli(&["get", summary_id])["anchors"][0]["file_hash"],
        content_hash(edited.as_bytes())
    );
    assert!(!review().items.iter().any(|i| matches!(
        i.reason,
        ReviewReason::AnchorChanged | ReviewReason::DependencyChanged
    )));

    cli(&[
        "remember",
        "Store invoice totals as decimal amounts",
        "--supersedes",
        source_id,
    ]);
    let plan = review();
    let flagged = plan
        .items
        .iter()
        .find(|i| i.reason == ReviewReason::DependencyChanged)
        .expect("summary should have a dependency_changed review");
    assert_eq!(flagged.members[0].id.to_string(), summary_id);
    assert_eq!(flagged.dependencies[0].id.to_string(), source_id);
    assert_eq!(
        flagged.dependencies[0].event,
        rb_types::DependencyEventKind::Superseded
    );
    Ok(())
}
