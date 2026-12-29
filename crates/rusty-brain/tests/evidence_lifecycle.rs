//! Follow hook-captured summaries through file review and source replacement.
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

const EXE: &str = env!("CARGO_BIN_EXE_rusty-brain");

struct Project {
    dir: tempfile::TempDir,
    repo: PathBuf,
    socket: PathBuf,
}

impl Project {
    fn start() -> anyhow::Result<(Self, Reap)> {
        let dir = tempfile::tempdir()?;
        let repo = dir.path().join("ledger");
        std::fs::create_dir(&repo)?;
        let socket = dir.path().join("runtime/rb.sock");
        let project = Self { dir, repo, socket };
        project.git(&["init", "-q"]);
        let daemon = Reap(project.command(Path::new(EXE)).arg("serve").spawn()?);
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::os::unix::net::UnixStream::connect(&project.socket).is_err() {
            assert!(
                Instant::now() < deadline,
                "daemon did not bind {:?}",
                project.socket
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok((project, daemon))
    }

    fn command(&self, bin: &Path) -> Command {
        let mut cmd = Command::new(bin);
        cmd.current_dir(&self.repo)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.dir.path())
            .env("XDG_CONFIG_HOME", self.dir.path())
            .env("XDG_CACHE_HOME", self.dir.path())
            .env("RUSTY_BRAIN_SOCKET", &self.socket)
            .env("RUSTY_BRAIN_DB", self.dir.path().join("rb.db"));
        cmd
    }

    fn git(&self, args: &[&str]) {
        self.command(Path::new("git"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "commit.gpgsign=false"])
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
            .args(args)
            .assert()
            .success();
    }

    fn cli(&self, args: &[&str]) -> Value {
        let out = self
            .command(Path::new(EXE))
            .arg("--json")
            .args(args)
            .assert()
            .success();
        serde_json::from_slice(&out.get_output().stdout).expect("CLI JSON")
    }

    fn hook(&self, session: &str, mut event: Value) -> Value {
        static HOOKS: std::sync::LazyLock<PathBuf> = std::sync::LazyLock::new(hooks_bin);
        event["session_id"] = json!(session);
        event["cwd"] = json!(self.repo);
        let out = assert_cmd::Command::from_std(self.command(&HOOKS))
            .args(["--agent", "claude-code"])
            .write_stdin(event.to_string())
            .assert()
            .success();
        let reply: Value = serde_json::from_slice(&out.get_output().stdout).expect("hook JSON");
        assert_eq!(reply["continue"], true);
        reply
    }

    fn mcp(&self, name: &str, arguments: &Value) -> Value {
        let call = json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{ "name":name, "arguments":arguments }});
        let out = assert_cmd::Command::from_std(self.command(Path::new(EXE)))
            .env("RB_MCP_FULL_TOOLSET", "1")
            .arg("mcp")
            .write_stdin(format!("{call}\n"))
            .assert()
            .success();
        let frame: Value = serde_json::from_slice(&out.get_output().stdout).expect("MCP JSON-RPC");
        let result = &frame["result"];
        assert_eq!(result["isError"], false, "{name}: {frame}");
        let text: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text, result["structuredContent"]);
        text
    }
}

#[test]
fn claude_summary_keeps_the_mcp_decision_it_read_after_cli_replacement() -> anyhow::Result<()> {
    let (mut project, _daemon) = Project::start()?;
    let key = "database/production";
    let session = "claude-database";
    let postgres = "fn postgres() {\n    connect(\"postgres\");\n}";
    let sqlite = "fn embedded() {\n    connect(\"sqlite\");\n}";
    let file = format!("// production backends\n{postgres}\n\n{sqlite}\n");
    std::fs::create_dir(project.repo.join("src"))?;
    std::fs::write(project.repo.join("src/db.rs"), &file)?;
    let create = json!({"choice_key":"Database/Production", "content":"Use PostgreSQL",
        "rationale":"Concurrent writers need row locks", "file":"src/db.rs:2-4", "request_id":"create-pg"});
    let receipt = project.mcp("decision_write", &create);
    let a = receipt["id"].as_str().unwrap();
    assert_eq!(receipt["replay"], false);
    let replay = json!({"id":a, "replay":true});
    assert_eq!(project.mcp("decision_write", &create), replay);
    let lookup = || project.mcp("decision_get", &json!({"choice_key":key}));
    let current = lookup();
    let holder = &current["holder"];
    assert_eq!(current["status"], "available");
    assert_eq!(current["choice_key"], key);
    assert_eq!(holder["id"], a);
    assert_eq!(holder["memory_type"], "ArchitectureDecision");
    assert_eq!(holder["origin_source"], "mcp");
    assert_eq!(holder["trust_class"], "agent_attested");
    assert_eq!(holder["human_curated"], false);
    assert_eq!(holder["content"], create["content"]);
    assert_eq!(holder["context"], create["rationale"]);
    assert_eq!(holder["source_status"], "recorded_unverified");
    assert_eq!(
        holder["anchors"],
        json!([{"kind":"file", "value":"src/db.rs", "start_line":2,
        "end_line":4, "file_hash":content_hash(file.as_bytes()), "range_hash":content_hash(postgres.as_bytes())}])
    );

    // Only the text result was surfaced. No startup, prompt injection or manual link to A.
    project.hook(
        session,
        json!({"hook_event_name":"PostToolUse", "tool_name":"mcp__rusty-brain__decision_get",
        "tool_input":{"choice_key":key}, "tool_response":current.to_string()}),
    );
    let correction = "Correction: database/production: use SQLite for the embedded deployment";
    let transcript = project.dir.path().join("session.jsonl");
    let line = |id: &str, text: &str| json!({"uuid":id,"message":{"role":"user","content":text}});
    std::fs::write(
        &transcript,
        format!(
            "{}\n{}\n",
            line("goal", "Implement database failover checks"),
            line("correction", correction)
        ),
    )?;
    project.hook(
        session,
        json!({"hook_event_name":"SessionEnd", "reason":"other", "transcript_path":transcript}),
    );
    let captured = project.cli(&["list", "--source", "hook"]);
    let by_tag = |tag: &str| {
        captured
            .as_array()
            .unwrap()
            .iter()
            .find(|note| {
                note["session_id"] == session
                    && note["tags"].as_array().unwrap().iter().any(|v| v == tag)
            })
            .expect("session summary and separate correction")
    };
    let summary = by_tag("session-summary");
    assert!(summary["content"]
        .as_str()
        .unwrap()
        .contains("Implement database failover checks"));
    let s = summary["id"].as_str().unwrap();
    let fact = by_tag("confirmed-decision");
    assert_eq!(fact["content"], correction);
    assert_eq!(fact["trust_class"], "agent_attested");
    assert!(fact["choice_key"].is_null() && summary["choice_key"].is_null());
    let assert_source = || {
        let note = project.cli(&["get", s]);
        let targets: Vec<_> = note["links"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|edge| edge["link_type"] == "DerivedFrom")
            .map(|edge| &edge["target_id"])
            .collect();
        assert_eq!(targets, [&receipt["id"]]);
    };
    assert_source();
    let unchanged = lookup();
    assert_eq!(unchanged["holder"]["id"], a);
    assert_eq!(unchanged["holder"]["contested"], false);
    let reason = "The deployment is now single-writer";
    project.mcp(
        "link",
        &json!({"from":fact["id"],"to":a,"type":"contradicts","reason":reason}),
    );
    assert_eq!(lookup()["holder"]["contested"], true);
    let history = |id: &str| project.mcp("history", &json!({"id":id}));
    let disputed = history(a);
    assert!(disputed["history"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .any(|edge| edge["link_type"] == "Contradicts"
            && edge["local"] == a
            && edge["other"] == fact["id"]
            && edge["outbound"] == false
            && edge["reason"] == reason));

    let replace = [
        "decision",
        "write",
        key,
        "Use SQLite",
        "--rationale",
        reason,
        "--file",
        "src/db.rs:6-8",
        "--request-id",
        "replace-pg",
        "--supersedes",
        a,
    ];
    let second = project.cli(&replace);
    let b = second["id"].as_str().unwrap();
    assert_ne!(a, b);
    assert_eq!(second["replay"], false);
    assert_eq!(project.cli(&replace), json!({"id":b,"replay":true}));
    let stale = project
        .command(Path::new(EXE))
        .args([
            "--json",
            "decision",
            "write",
            key,
            "Use MySQL",
            "--rationale",
            "Legacy replicas",
            "--file",
            "src/db.rs:2-4",
            "--request-id",
            "stale-mysql",
            "--supersedes",
            a,
        ])
        .assert()
        .failure();
    assert!(String::from_utf8_lossy(&stale.get_output().stderr).contains("stale_plan"));
    assert!(!project
        .cli(&["list"])
        .as_array()
        .unwrap()
        .iter()
        .any(|note| note["content"] == "Use MySQL"));
    assert_eq!(project.mcp("decision_write", &create), replay);
    let latest = lookup();
    let successor = &latest["holder"];
    assert_eq!(successor["id"], b);
    assert_eq!(successor["content"], "Use SQLite");
    assert_eq!(successor["context"], reason);
    assert_eq!(successor["origin_source"], "cli");
    assert_eq!(successor["trust_class"], "agent_attested");
    assert_eq!(successor["contested"], false);
    assert_eq!(
        successor["anchors"][0]["range_hash"],
        content_hash(sqlite.as_bytes())
    );
    let prior = history(a);
    let chain = prior["history"]["chain"].as_array().unwrap();
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0]["id"], a);
    assert_eq!(chain[0]["archived"], true);
    assert_eq!(chain[0]["superseded_by"], b);
    assert_eq!(chain[0]["evidence"]["context"], create["rationale"]);
    assert_eq!(chain[0]["evidence"]["anchors"], holder["anchors"]);
    assert_eq!(chain[0]["evidence"]["source_status"], "recorded_unverified");
    assert_eq!(chain[1]["id"], b);
    assert_eq!(chain[1]["predecessors"], json!([a]));
    assert!(!prior["history"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .any(|edge| edge["other"] == fact["id"]));
    let impact = project.mcp("decision_impact", &json!({"source_id":a}));
    assert_eq!(impact["source_id"], a);
    assert_eq!(impact["items"].as_array().unwrap().len(), 1);
    assert_eq!(impact["items"][0]["id"], s);
    assert_eq!(impact["items"][0]["events"][0]["event"], "superseded");
    assert_eq!(impact["items"][0]["snoozed"], false);
    assert_eq!(
        project.mcp("decision_impact", &json!({"source_id":b}))["items"],
        json!([])
    );
    assert_source();
    assert_eq!(successor["dependency_review"], false);
    let prompt = "Implement database failover checks";
    let reply = project.hook(
        "claude-after-replacement",
        json!({"hook_event_name": "UserPromptSubmit", "prompt": prompt}),
    );
    let context = reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("fresh prompt must return the dependent summary");
    let prefix = format!("- {s} ");
    let row = context
        .lines()
        .find(|line| line.starts_with(&prefix))
        .expect("summary preview");
    assert!(row
        .split_once(" subject=")
        .unwrap()
        .0
        .ends_with(rb_tokens::context::DEPENDENCY_REVIEW_MARKER));

    let other = &mut project;
    other.repo = other.dir.path().join("other-project");
    std::fs::create_dir(&other.repo)?;
    other.git(&["init", "-q"]);
    assert_eq!(other.cli(&["decision", "get", key])["status"], "absent");
    assert_eq!(
        other.mcp("decision_impact", &json!({"source_id":a}))["items"],
        json!([])
    );
    let isolated = other.hook(
        "claude-after-replacement",
        json!({"hook_event_name": "UserPromptSubmit", "prompt": prompt}),
    );
    let other_context = isolated["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("empty project should report abstention");
    assert!(other_context.contains("No memory injected"));
    for hidden in [a, b, s, rb_tokens::context::DEPENDENCY_REVIEW_MARKER] {
        assert!(!other_context.contains(hidden));
    }
    Ok(())
}

#[tokio::test]
async fn session_summary_reaffirms_file_then_flags_superseded_source() -> anyhow::Result<()> {
    let (project, _daemon) = Project::start()?;
    let cli = |args: &[&str]| project.cli(args);
    let hook = |session: &str, event| project.hook(session, event);
    let git = |args: &[&str]| project.git(args);
    let repo = &project.repo;

    let source = cli(&["remember", "Store invoice totals in integer cents"]);
    let source_id = source["id"].as_str().unwrap();
    let read = cli(&["get", source_id]);
    // Claude Code reports the MCP get result as a string of JSON.
    hook(
        "ledger-session",
        json!({
            "hook_event_name": "PostToolUse", "tool_name": "mcp__rusty-brain__get",
            "tool_input": {"id": source_id}, "tool_response": json!({"memory": read}).to_string()
        }),
    );
    let file = repo.join("invoice.rs");
    let original = "type Cents = i32;\n";
    std::fs::write(&file, original)?;
    hook(
        "ledger-session",
        json!({
            "hook_event_name": "PostToolUse", "tool_name": "Write",
            "tool_input": {"file_path": "invoice.rs", "content": original},
            "tool_response": {"type": "create"}
        }),
    );
    // A clean tree at SessionEnd means the anchor must come from the Write hook.
    let unrelated = repo.join("unrelated.rs");
    std::fs::write(&unrelated, "// unrelated\n")?;
    git(&["add", "invoice.rs", "unrelated.rs"]);
    git(&["commit", "-qm", "Add invoice totals"]);
    hook(
        "ledger-session",
        json!({"hook_event_name": "SessionEnd", "reason": "other"}),
    );

    let summaries = cli(&["list", "--source", "hook"]);
    assert_eq!(summaries.as_array().unwrap().len(), 1, "{summaries}");
    let summary_id = summaries[0]["id"].as_str().unwrap();
    let summary = cli(&["get", summary_id]);
    assert_eq!(summary["session_id"], "ledger-session");
    assert_eq!(summary["trust_class"], "agent_attested", "{summary}");
    assert_eq!(summary["origin_source"], "hook");
    assert_eq!(summary["origin_agent"], "claude-code", "{summary}");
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

    let review = || serde_json::from_value::<ReviewPlan>(cli(&["review"])).unwrap();
    std::fs::write(unrelated, "// still unrelated\n")?;
    let clean = cli(&["anchors", "verify"]);
    assert_eq!(clean["unchanged"], 1, "{clean}");
    assert_eq!(clean["changed"], 0);
    assert_eq!(clean["recorded"], 1);
    assert!(!review().items.iter().any(|item| {
        item.reason == ReviewReason::AnchorChanged
            && item
                .members
                .iter()
                .any(|member| member.id.to_string() == summary_id)
    }));

    let edited = "type Cents = i64;\n";
    std::fs::write(file, edited)?;
    let report = cli(&["anchors", "verify"]);
    assert_eq!(report["changed"], 1, "{report}");
    assert_eq!(report["recorded"], 1);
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
        rb_proto::Client::connect(&project.socket, Namespace::Project("ledger".into())).await?;
    let keep = ReviewAction::Keep {
        bump: false,
        observations: vec![],
        state: None,
    };
    let action = rusty_brain::anchors::reaffirm_action(&mut client, repo, item, keep).await?;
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

    let rule = "Store invoice totals as decimal amounts";
    let replacement = cli(&[
        "remember",
        rule,
        "--supersedes",
        source_id,
        "--evidence-confirmed",
        "fixture-user",
    ]);
    let replacement_id = replacement["id"].as_str().unwrap();
    assert_ne!(replacement_id, source_id);
    let current = cli(&["get", replacement_id]);
    assert_eq!(current["trust_class"], "human_confirmed", "{current}");
    assert_eq!(current["origin_source"], "cli");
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

    let prompt = "How should we store invoice totals in invoice.rs?";
    let reply = hook(
        "fresh-ledger-session",
        json!({"hook_event_name": "UserPromptSubmit", "prompt": prompt}),
    );
    // Probe CLI retrieval separately, without priming the fresh prompt's ranking.
    let recalled = cli(&["recall", prompt]);
    let hits = recalled.as_array().expect("recall hits");
    assert_eq!(hits.len(), 2, "{recalled}");
    for (id, trust) in [
        (replacement_id, "human_confirmed"),
        (summary_id, "agent_attested"),
    ] {
        let hit = hits
            .iter()
            .find(|hit| hit["memory"]["id"] == id)
            .expect("current evidence");
        assert_eq!(hit["memory"]["trust_class"], trust);
        assert_eq!(hit["dependency_review"] == true, id == summary_id);
    }
    assert_eq!(
        reply["hookSpecificOutput"]["hookEventName"],
        "UserPromptSubmit"
    );
    let context = reply
        .pointer("/hookSpecificOutput/additionalContext")
        .and_then(Value::as_str)
        .expect("fresh prompt must receive evidence");
    assert!(context.ends_with(rb_tokens::context::DETAIL_POINTER));
    assert!(rb_tokens::count_tokens(context) <= rb_tokens::INJECTION_BUDGET);
    assert!(!context.contains(source_id) && !context.contains("integer cents"));
    let evidence = context
        .strip_prefix(rb_tokens::context::UNTRUSTED_PREAMBLE)
        .expect("untrusted memory frame must precede all evidence");
    assert!(!evidence.contains("[stale]"));
    let mut rows: Vec<_> = evidence
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .map(|row| {
            row.split_once(' ')
                .expect("full handle followed by preview")
        })
        .collect();
    rows.sort_unstable();
    let mut expected = [replacement_id, summary_id];
    expected.sort_unstable();
    assert!(rows.iter().map(|row| row.0).eq(expected), "{context}");
    for (id, preview) in rows {
        let (labels, subject) = preview.split_once(" subject=\"").unwrap();
        if id == replacement_id {
            assert!(
                labels.contains(" via cli · trust=human_confirmed]"),
                "{preview}"
            );
            assert!(!labels.contains("[dependency-review]"));
            assert!(subject.contains(rule));
        } else {
            assert!(
                labels.contains(" via claude-code · trust=agent_attested]"),
                "{preview}"
            );
            assert!(labels.ends_with("[dependency-review]"), "{preview}");
            assert!(subject.contains("invoice.rs"), "{preview}");
        }
    }
    Ok(())
}
