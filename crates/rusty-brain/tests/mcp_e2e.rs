//! End-to-end: drive the real `rusty-brain mcp` adapter over its stdin/stdout
//! against a real auto-started daemon (tempdir socket+DB, offline
//! DeterministicProvider). Asserts a remembered memory is recalled through MCP.
//! VOYAGE_API_KEY is cleared so CI never contacts a live embedding API.
//!
//! Stop the adapter before its detached daemon so the subscriber cannot restart
//! it during teardown. The idle timeout only closes individual connections.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use assert_cmd::cargo::cargo_bin;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

#[path = "support/daemon_cleanup.rs"]
mod daemon_cleanup;
use daemon_cleanup::DaemonCleanup;

/// Hard upper bound on waiting for any single response. Daemon auto-start +
/// offline embedding is sub-second locally; this just prevents a wedged adapter
/// from hanging CI forever (precedent: `end_to_end.rs` `wait_for_socket` uses
/// a ~10s cap).
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);

/// Owns the spawned `mcp` child and reaps it on drop, even if an assertion
/// panics and unwinds the test.
struct Reap(Child);
impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Write one JSON-RPC frame as a single `\n`-terminated line to the child stdin.
fn send(stdin: &mut std::process::ChildStdin, frame: &Value) {
    let line = format!("{}\n", serde_json::to_string(frame).unwrap());
    stdin.write_all(line.as_bytes()).expect("write frame");
    stdin.flush().expect("flush frame");
}

/// Spawn a thread draining the child's stdout into a channel of parsed JSON
/// lines, so the test side can wait with a deadline instead of blocking forever
/// on a wedged adapter. Returns the receiver; the thread ends at EOF.
fn spawn_line_reader(stdout: std::process::ChildStdout) -> Receiver<Value> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break, // EOF or read error: stop draining.
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
                        if tx.send(value).is_err() {
                            break; // Receiver dropped (test finished).
                        }
                    }
                    // Non-JSON lines are ignored (no log noise expected on stdout).
                }
            }
        }
    });
    rx
}

/// Receive response frames until one with the given `id` is found, bounded by
/// `timeout` so a deadlock cannot hang CI. Panics on timeout or stream end
/// before the match. One-shot call sites pass `RESPONSE_TIMEOUT`; loops with
/// their own deadline pass the remaining budget instead.
fn read_until_id(rx: &Receiver<Value>, id: i64, timeout: Duration) -> Value {
    loop {
        match rx.recv_timeout(timeout) {
            Ok(value) => {
                if value.get("id").and_then(Value::as_i64) == Some(id) {
                    return value;
                }
                // Otherwise a notification/frame we don't expect; ignore.
            }
            Err(RecvTimeoutError::Timeout) => {
                panic!("timed out after {timeout:?} waiting for response id {id}")
            }
            Err(RecvTimeoutError::Disconnected) => {
                panic!("stream ended before response id {id} arrived")
            }
        }
    }
}

/// Issue one `poll_changes` and return the parsed payload JSON, waiting up to
/// `timeout` for the response.
fn poll_changes(stdin: &mut ChildStdin, rx: &Receiver<Value>, id: i64, timeout: Duration) -> Value {
    send(
        stdin,
        &json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
            "name":"poll_changes","arguments":{}
        }}),
    );
    let resp = read_until_id(rx, id, timeout);
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .expect("poll_changes tool text");
    serde_json::from_str(text).expect("poll_changes payload is JSON")
}

/// Poll until the subscriber status equals `want`, returning the matching
/// payload. Panics (with the last payload) if `deadline` passes first.
fn wait_for_subscriber_status(
    stdin: &mut ChildStdin,
    rx: &Receiver<Value>,
    next_id: &mut i64,
    want: &str,
    deadline: Duration,
) -> Value {
    let end = Instant::now() + deadline;
    let mut last = Value::Null;
    while Instant::now() < end {
        let id = *next_id;
        *next_id += 1;
        // Cap each poll's read at the caller's REMAINING budget so the whole
        // wait honors `deadline` instead of stretching to a fresh
        // RESPONSE_TIMEOUT on the final iteration.
        let remaining = end.saturating_duration_since(Instant::now());
        last = poll_changes(stdin, rx, id, remaining.min(RESPONSE_TIMEOUT));
        if last["subscriber"]["status"] == want {
            return last;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("subscriber never reached status {want:?}; last payload: {last}");
}

#[test]
fn mcp_remember_then_recall_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    // Use a subdirectory for the socket so the daemon's `prepare_socket_dir`
    // can create it with 0700; `tempfile::tempdir()` creates dirs with 0755,
    // which the daemon rejects for security (same pattern as end_to_end.rs).
    let socket = dir.path().join("runtime").join("rb.sock");
    let daemon = DaemonCleanup(socket.clone());
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");

    // Launch the MCP adapter; it auto-starts the daemon on the temp socket+DB.
    let child = Command::new(&exe)
        .arg("mcp")
        .env("XDG_CACHE_HOME", dir.path())
        .env("RUSTY_BRAIN_SOCKET", &socket)
        .env("RUSTY_BRAIN_DB", &db)
        // Isolate from any real user config file (C1): empty tempdir => defaults.
        .env("XDG_CONFIG_HOME", dir.path())
        .env_remove("VOYAGE_API_KEY") // force offline DeterministicProvider
        .env("RUST_LOG", "warn")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mcp adapter");

    let mut adapter = Reap(child);
    let mut stdin = adapter.0.stdin.take().expect("child stdin");
    let stdout = adapter.0.stdout.take().expect("child stdout");
    let rx = spawn_line_reader(stdout);

    // 1) initialize
    send(
        &mut stdin,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":"2024-11-05"}}),
    );
    let init = read_until_id(&rx, 1, RESPONSE_TIMEOUT);
    assert_eq!(init["result"]["serverInfo"]["name"], "rusty-brain");
    assert_eq!(
        init["result"]["serverInfo"]["contractVersion"],
        rb_proto::CONTRACT_VERSION
    );

    // 2) initialized notification (no response expected)
    send(
        &mut stdin,
        &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );

    // 3) tools/call remember
    send(
        &mut stdin,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"remember",
            "arguments":{
                "content":"always use one database and one transaction",
                "type":"architecture_decision",
                "importance":9
            }
        }}),
    );
    let remembered = read_until_id(&rx, 2, RESPONSE_TIMEOUT);
    assert_ne!(
        remembered["result"]["isError"],
        json!(true),
        "remember failed: {remembered}"
    );
    let remember_text = remembered["result"]["content"][0]["text"]
        .as_str()
        .expect("remember tool text");
    // The result text is JSON: {"id":"<uuid>"}.
    let remember_payload: Value = serde_json::from_str(remember_text).unwrap();
    assert!(
        remember_payload["id"].is_string(),
        "remember returned an id: {remember_text}"
    );

    // 4) tools/call recall — the stored content must come back.
    send(
        &mut stdin,
        &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"recall",
            "arguments":{ "query":"one database transaction", "limit":10 }
        }}),
    );
    let recalled = read_until_id(&rx, 3, RESPONSE_TIMEOUT);
    assert_ne!(
        recalled["result"]["isError"],
        json!(true),
        "recall errored: {recalled}"
    );
    let recall_text = recalled["result"]["content"][0]["text"]
        .as_str()
        .expect("recall tool text");
    assert!(
        recall_text.contains("one database and one transaction"),
        "recalled content missing from MCP result; got: {recall_text}"
    );

    drop(stdin);
    drop(adapter);
    drop(daemon);
    assert!(!socket.exists());
    assert!(!socket.with_extension("pid").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_identity_is_fixed_at_mcp_start_and_matches_fresh_project_audit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let project = root.join("checkout");
    let src = project.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let socket = root.join("run/sock");
    let db = root.join("memory.db");
    let daemon = rb_daemon::Daemon::bind(
        rb_daemon::DaemonConfig {
            socket_path: socket.clone(),
            db_path: db.clone(),
            read_pool_size: 2,
            jobs_config: Default::default(),
            retention_policy: None,
            request_idle_timeout: None,
            enrich: None,
            fusion_mode: rb_daemon::FusionMode::Linear,
            abstain_threshold: None,
            write_gate: Default::default(),
            http: None,
        },
        rb_daemon::SharedEmbedder::new(rb_embed::DeterministicProvider::new(512)),
    )
    .await
    .unwrap();
    let (shutdown, stop) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(daemon.run(async {
        let _ = stop.await;
    }));
    let git = |args: &[&str]| {
        assert!(Command::new("git")
            .env_clear()
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&project)
            .args(["-c", "user.name=A", "-c", "user.email=a@example.invalid"])
            .args(args)
            .status()
            .unwrap()
            .success());
    };
    git(&["init", "-q"]);
    git(&["commit", "--allow-empty", "-qm", "empty"]);
    std::fs::write(
        project.join(".rusty-brain.toml"),
        "namespace = \"shared\"\n",
    )
    .unwrap();
    git(&["add", ".rusty-brain.toml"]);
    let cli = |scope: Option<&str>| {
        let mut cmd = Command::new(cargo_bin("rusty-brain"));
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &root)
            .env("XDG_CONFIG_HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("RUSTY_BRAIN_SOCKET", &socket)
            .env("RUSTY_BRAIN_DB", &db)
            .current_dir(&src);
        if let Some(scope) = scope {
            cmd.env("RUSTY_BRAIN_NAMESPACE", scope);
        }
        cmd
    };
    let inspect = |scope: Option<&str>, name: &str, live: Option<u64>| {
        let run = |mode| {
            let out = cli(scope)
                .args([mode, "--project", "--json"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            serde_json::from_slice::<Value>(&out.stdout).unwrap()
        };
        let preview = run("init");
        let audit = run("doctor");
        let facts = |name: &str| {
            &audit["checks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["name"] == name)
                .unwrap()["facts"]
        };
        assert_eq!(preview["effective"]["scope"], format!("project:{name}"));
        assert_eq!(
            facts("identity")["effective_source"],
            preview["effective"]["source"]
        );
        for key in [
            "head",
            "index",
            "disk",
            "masked",
            "env_override",
            "flag_override",
            "claim",
            "pin",
        ] {
            assert_eq!(facts("identity")[key], preview[key], "{key}");
        }
        assert_eq!(facts("vectors")["live"].as_u64(), live, "{audit}");
    };
    let start = |scope: Option<&str>| {
        let mut mcp = Reap(
            cli(scope)
                .arg("mcp")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut stdin = mcp.0.stdin.take().unwrap();
        let rx = spawn_line_reader(mcp.0.stdout.take().unwrap());
        send(
            &mut stdin,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        );
        assert!(read_until_id(&rx, 1, RESPONSE_TIMEOUT)["result"].is_object());
        send(
            &mut stdin,
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        );
        (mcp, stdin, rx)
    };
    inspect(None, "checkout", None);
    let staged = start(None);
    git(&["commit", "-qm", "identity"]);
    inspect(None, "shared", Some(0));
    for ((guard, mut stdin, rx), name) in [
        (staged, "checkout"),
        (start(None), "shared"),
        (start(Some("override")), "override"),
    ] {
        send(
            &mut stdin,
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"remember","arguments":{"content":format!("Scoped integration check for {name}")}}}),
        );
        let reply = read_until_id(&rx, 2, RESPONSE_TIMEOUT);
        let id =
            serde_json::from_value(reply["result"]["structuredContent"]["id"].clone()).unwrap();
        let mut client =
            rb_proto::Client::connect(&socket, rb_types::Namespace::Project(name.into()))
                .await
                .unwrap();
        assert!(client.get(id).await.unwrap().is_some());
        drop(guard);
    }
    inspect(None, "shared", Some(1));
    inspect(Some("override"), "override", Some(1));
    shutdown.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[path = "../../rb-daemon/tests/support/recall.rs"]
pub mod recall_fixture;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_decisions_require_opt_in_and_return_exact_receipts_and_refusals() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, daemon) = recall_fixture::bind(&dir).await;
    let (shutdown, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(daemon.run(async {
        let _ = stopped.await;
    }));
    let repo = dir.path().join("project");
    let src = repo.join("src");
    std::fs::create_dir_all(&src).unwrap();
    assert!(Command::new("git")
        .env_clear()
        .env("HOME", dir.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(&repo)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let file = src.join("db.rs");
    let write = json!({"choice_key":"Database/Production", "content":"Use PostgreSQL",
                       "rationale":"Atomic writes", "file":"src/db.rs:2", "request_id":"db.1"});
    let get = json!({"choice_key":"database/production"});
    for (setting, full) in [
        (None, false),
        (Some("0"), false),
        (Some("false"), false),
        (Some(""), false),
        (Some("yes"), false),
        (Some("TrUe"), true),
        (Some("1"), true),
    ] {
        let mut cmd = Command::new(cargo_bin("rusty-brain"));
        cmd.env_clear()
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("RUSTY_BRAIN_NAMESPACE", "decisions")
            .env("RUSTY_BRAIN_SOCKET", &socket)
            .env("RUSTY_BRAIN_DB", dir.path().join("memory.db"))
            .current_dir(&src);
        if let Some(value) = setting {
            cmd.env("RB_MCP_FULL_TOOLSET", value);
        }
        let mut mcp = Reap(
            cmd.arg("mcp")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut stdin = mcp.0.stdin.take().unwrap();
        let rx = spawn_line_reader(mcp.0.stdout.take().unwrap());
        send(
            &mut stdin,
            &json!({"jsonrpc":"2.0","method":"initialize","id":1,"params":{}}),
        );
        assert!(read_until_id(&rx, 1, RESPONSE_TIMEOUT)["result"].is_object());
        send(
            &mut stdin,
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        );
        send(
            &mut stdin,
            &json!({"jsonrpc":"2.0","method":"tools/list","id":2}),
        );
        let list = read_until_id(&rx, 2, RESPONSE_TIMEOUT);
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(
            tools.len(),
            if full { 15 } else { 6 },
            "setting {setting:?}"
        );
        let mut id = 2;
        let mut call = |name: &str, arguments: &Value| {
            id += 1;
            send(
                &mut stdin,
                &json!({"jsonrpc":"2.0","method":"tools/call","id":id,"params":{ "name":name, "arguments":arguments }}),
            );
            read_until_id(&rx, id, RESPONSE_TIMEOUT)
        };
        let impact = json!({"source_id":rb_types::MemoryId::new()});
        for (name, args) in [
            ("decision_write", &write),
            ("decision_get", &get),
            ("decision_impact", &impact),
        ] {
            assert_eq!(tools.iter().any(|tool| tool["name"] == name), full);
            if !full {
                assert_eq!(call(name, args)["error"]["code"], -32601);
            }
        }
        if !full {
            let note = call("remember", &json!({"content":"ordinary note"}));
            let receipt = &note["result"]["structuredContent"];
            assert!(receipt["id"].is_string() && receipt.get("replay").is_none());
            let history = call("history", receipt);
            assert_eq!(history["result"]["isError"], false, "{history}");
            continue;
        }
        if setting == Some("TrUe") {
            let lookup = call("decision_get", &get);
            assert_eq!(lookup["result"]["structuredContent"]["status"], "absent");
            continue;
        }
        let missing = call("decision_write", &write);
        assert_eq!(missing["error"]["code"], -32602, "{missing}");
        assert!(!missing.to_string().contains("Use PostgreSQL"));
        std::fs::write(&file, "private evidence\nabc").unwrap();
        let mut oversized = write.clone();
        oversized["content"] = json!("x".repeat(rb_proto::MAX_FRAME_BYTES));
        let rejection = call("decision_write", &oversized);
        assert_eq!(rejection["error"]["code"], -32602);
        assert!(rejection["error"]["message"]
            .as_str()
            .unwrap()
            .contains("frame"));
        let mut result = |name: &str, args: &Value, error: bool| {
            let frame = call(name, args);
            assert_eq!(frame["result"]["isError"], error, "{frame}");
            let body: Value =
                serde_json::from_str(frame["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            assert_eq!(body, frame["result"]["structuredContent"]);
            assert!(!body.to_string().contains("private evidence"));
            body
        };
        assert_eq!(result("decision_get", &get, false)["status"], "absent");
        let first = result("decision_write", &write, false);
        let a = &first["id"];
        assert!(a.is_string());
        assert_eq!(first, json!({"id":a,"replay":false}));
        // A new directory under the old project path must not redirect a retry.
        let moved = dir.path().join("moved");
        std::fs::rename(&repo, &moved).unwrap();
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(&file, "other project\nother evidence").unwrap();
        assert_eq!(
            result("decision_write", &write, false),
            json!({"id":a,"replay":true})
        );
        let current = result("decision_get", &get, false);
        assert_eq!(current["status"], "available");
        let holder = &current["holder"];
        assert_eq!(holder["id"], *a);
        assert_eq!(holder["choice_key"], "database/production");
        assert_eq!(holder["context"], "Atomic writes");
        assert_eq!(holder["content"], "Use PostgreSQL");
        assert_eq!(holder["origin_channel"], "Mcp");
        assert_eq!(holder["memory_type"], "ArchitectureDecision");
        assert_eq!(
            holder["anchors"][0]["range_hash"],
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            result("decision_impact", &json!({"source_id":a}), false),
            json!({"source_id":a,"items":[],"truncated":false,"next_after":null})
        );
        std::fs::write(moved.join("src/db.rs"), "changed\nabc").unwrap();
        assert_eq!(
            result("decision_write", &write, true)["error"]["kind"],
            "request_id_reused"
        );
        let mut replacement = write.clone();
        replacement["request_id"] = json!("db.2");
        let conflict = result("decision_write", &replacement, true);
        assert_eq!(conflict["error"]["kind"], "choice_key_conflict");
        assert!(conflict["error"]["message"]
            .as_str()
            .unwrap()
            .contains(a.as_str().unwrap()));
        replacement["supersedes"] = a.clone();
        replacement["content"] = json!("Use SQLite");
        let b = result("decision_write", &replacement, false);
        assert_ne!(b["id"], *a);
        replacement["request_id"] = json!("db.3");
        assert_eq!(
            result("decision_write", &replacement, true)["error"]["kind"],
            "stale_plan"
        );
        assert_eq!(result("decision_get", &get, false)["holder"]["id"], b["id"]);
        result("update", &json!({"id":b["id"],"confidence":0}), false);
        let restricted = result("decision_get", &get, false);
        assert_eq!(restricted["status"], "restricted");
        assert!(restricted["holder"].is_null() && restricted["reason"].is_string());
        assert!(!restricted.to_string().contains("SQLite"));
        assert!(!restricted.to_string().contains("Atomic writes"));
        let mut occupied = write.clone();
        occupied["request_id"] = json!("db.4");
        assert_eq!(
            result("decision_write", &occupied, true)["error"]["kind"],
            "choice_key_conflict"
        );
    }
    shutdown.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recall_delivery_agrees_across_cli_and_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let (socket, daemon) = recall_fixture::bind(&dir).await;
    let (shutdown, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(daemon.run(async {
        let _ = stopped.await;
    }));
    let mut client =
        rb_proto::Client::connect(&socket, rb_types::Namespace::Project("delivery".into()))
            .await
            .unwrap();
    let dispute = recall_fixture::seed_dispute(&mut client).await;
    drop(client);
    let command = || {
        let mut cmd = Command::new(cargo_bin("rusty-brain"));
        cmd.env_clear()
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("RUSTY_BRAIN_NAMESPACE", "delivery")
            .env("RUSTY_BRAIN_SOCKET", &socket)
            .env("RUSTY_BRAIN_DB", dir.path().join("memory.db"));
        cmd
    };
    let mut mcp = Reap(
        command()
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stdin = mcp.0.stdin.take().unwrap();
    let rx = spawn_line_reader(mcp.0.stdout.take().unwrap());
    send(
        &mut stdin,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"protocolVersion":"2024-11-05"}}),
    );
    assert!(read_until_id(&rx, 1, RESPONSE_TIMEOUT)["result"].is_object());
    send(
        &mut stdin,
        &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    );
    for (i, (query, reason, degraded)) in recall_fixture::CASES.into_iter().enumerate() {
        let id = i as i64 + 2;
        send(
            &mut stdin,
            &json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"recall","arguments":{"query":query}}}),
        );
        let frame = read_until_id(&rx, id, RESPONSE_TIMEOUT);
        let result = &frame["result"];
        assert_eq!(result["isError"], false, "{frame}");
        let text = result["content"][0]["text"].as_str().unwrap();
        dispute.assert_text(text, reason, "dependency retired or disputed");
        let data = &result["structuredContent"];
        assert_eq!(data.get("warning").is_some(), degraded, "{frame}");
        assert!(data["snapshot"]["generation"].is_u64(), "{frame}");
        assert_eq!(data["abstained"], json!(reason));

        let human = command().args(["recall", query]).output().unwrap();
        assert!(human.status.success(), "{human:?}");
        dispute.assert_text(
            &String::from_utf8_lossy(&human.stdout),
            reason,
            "[dependency-review]",
        );
        let cli = command()
            .args(["--json", "recall", query])
            .output()
            .unwrap();
        assert!(cli.status.success(), "{cli:?}");
        for output in [&human, &cli] {
            assert_eq!(
                String::from_utf8_lossy(&output.stderr).contains("vector search unavailable"),
                degraded && reason.is_none(),
                "{output:?}"
            );
        }
        if let Some(reason) = reason {
            let body: Value = serde_json::from_slice(&cli.stdout).unwrap();
            assert_eq!(body, json!({"abstained":reason,"results":[]}));
            assert_eq!(data["results"], json!([]));
        } else {
            assert_eq!(text.contains("vector search unavailable"), degraded);
            let cli_hits: Vec<rb_types::SearchResult> =
                serde_json::from_slice(&cli.stdout).unwrap();
            let mcp_hits: Vec<rb_types::SearchResult> =
                serde::Deserialize::deserialize(&data["results"]).unwrap();
            dispute.assert_hits(&cli_hits, degraded);
            dispute.assert_hits(&mcp_hits, degraded);
        }
    }
    drop(stdin);
    drop(mcp);
    shutdown.send(()).unwrap();
    task.await.unwrap().unwrap();
    dispute.assert_credits(&dir, 6).await;
}

// W0.1 (F01/F11/F48): the daemon closes idle connections; with the timeout
// injected down to 1s, a call after a 2s gap proves the proxy reconnects
// instead of failing every subsequent tool call.
#[test]
fn mcp_call_succeeds_after_daemon_idle_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let daemon = DaemonCleanup(socket.clone());
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");

    // RUSTY_BRAIN_IDLE_TIMEOUT_SECS is on the frozen LEGACY_KNOB_ENV compat
    // list (C1), so the auto-started daemon still inherits the 1s idle timeout
    // when set as env. The config-file path for the same knob is proven in
    // config_e2e.rs.
    let child = Command::new(&exe)
        .arg("mcp")
        .env("XDG_CACHE_HOME", dir.path())
        .env("RUSTY_BRAIN_SOCKET", &socket)
        .env("RUSTY_BRAIN_DB", &db)
        // Isolate from any real user config file (C1): empty tempdir => defaults.
        .env("XDG_CONFIG_HOME", dir.path())
        .env("RUSTY_BRAIN_IDLE_TIMEOUT_SECS", "1")
        .env_remove("VOYAGE_API_KEY") // force offline DeterministicProvider
        .env("RUST_LOG", "warn")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mcp adapter");

    let mut adapter = Reap(child);
    let mut stdin = adapter.0.stdin.take().expect("child stdin");
    let stdout = adapter.0.stdout.take().expect("child stdout");
    let rx = spawn_line_reader(stdout);

    send(
        &mut stdin,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":"2024-11-05"}}),
    );
    read_until_id(&rx, 1, RESPONSE_TIMEOUT);

    send(
        &mut stdin,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"remember",
            "arguments":{ "content":"idle survivors reconnect", "importance":7 }
        }}),
    );
    let remembered = read_until_id(&rx, 2, RESPONSE_TIMEOUT);
    assert_ne!(
        remembered["result"]["isError"],
        json!(true),
        "remember failed: {remembered}"
    );

    // Exceed the injected idle timeout so the daemon closes the proxy's
    // connection between request frames.
    std::thread::sleep(Duration::from_secs(2));

    send(
        &mut stdin,
        &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"recall",
            "arguments":{ "query":"idle survivors", "limit":10 }
        }}),
    );
    let recalled = read_until_id(&rx, 3, RESPONSE_TIMEOUT);
    assert_ne!(
        recalled["result"]["isError"],
        json!(true),
        "recall after idle must succeed via reconnect: {recalled}"
    );
    let recall_text = recalled["result"]["content"][0]["text"]
        .as_str()
        .expect("recall tool text");
    assert!(
        recall_text.contains("idle survivors reconnect"),
        "recalled content missing after reconnect; got: {recall_text}"
    );

    drop(stdin);
    drop(adapter);
    drop(daemon);
    assert!(!socket.exists());
}

// W0.1 (F57): kill the daemon under a live adapter. The change subscriber must
// report `disconnected` while down, reconnect with backoff (auto-starting a
// fresh daemon), report `connected` again, and then deliver change events for
// new writes — proving poll_changes distinguishes "quiet" from "deaf" and
// recovers without an adapter restart.
#[test]
fn subscriber_recovers_after_daemon_restart_and_reports_status() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("runtime").join("rb.sock");
    let daemon = DaemonCleanup(socket.clone());
    let db = dir.path().join("rb.db");
    let exe = cargo_bin("rusty-brain");

    let child = Command::new(&exe)
        .arg("mcp")
        .env("XDG_CACHE_HOME", dir.path())
        .env("RUSTY_BRAIN_SOCKET", &socket)
        .env("RUSTY_BRAIN_DB", &db)
        // Isolate from any real user config file (C1): empty tempdir => defaults.
        .env("XDG_CONFIG_HOME", dir.path())
        .env_remove("VOYAGE_API_KEY") // force offline DeterministicProvider
        .env("RUST_LOG", "warn")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mcp adapter");

    let mut adapter = Reap(child);
    let mut stdin = adapter.0.stdin.take().expect("child stdin");
    let stdout = adapter.0.stdout.take().expect("child stdout");
    let rx = spawn_line_reader(stdout);
    let mut next_id = 100i64;

    send(
        &mut stdin,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":"2024-11-05"}}),
    );
    read_until_id(&rx, 1, RESPONSE_TIMEOUT);

    // The subscriber connects in the background; wait until it reports in
    // BEFORE writing, so the change event below cannot race the subscription.
    wait_for_subscriber_status(
        &mut stdin,
        &rx,
        &mut next_id,
        "connected",
        Duration::from_secs(10),
    );

    // SIGKILL the auto-started daemon via its pidfile (written next to the
    // socket by the daemon's BindGuard).
    let pidfile = socket.with_extension("pid");
    let pid = std::fs::read_to_string(&pidfile)
        .expect("daemon pidfile")
        .trim()
        .to_string();
    let killed = Command::new("kill")
        .args(["-9", &pid])
        .status()
        .expect("run kill");
    assert!(killed.success(), "kill -9 {pid} failed");

    // The subscriber notices the dead stream and sits in its >=500ms backoff
    // window with the buffer marked disconnected (50ms polls cannot miss it).
    let down = wait_for_subscriber_status(
        &mut stdin,
        &rx,
        &mut next_id,
        "disconnected",
        Duration::from_secs(5),
    );
    assert!(
        down["subscriber"]["for_secs"].is_u64(),
        "disconnected status must carry an outage duration: {down}"
    );

    // The reconnect loop auto-starts a fresh daemon and resubscribes.
    wait_for_subscriber_status(
        &mut stdin,
        &rx,
        &mut next_id,
        "connected",
        Duration::from_secs(10),
    );

    // A write through the proxy (whose own connection also died with the old
    // daemon) must succeed and produce a change event in the recovered stream.
    send(
        &mut stdin,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"remember",
            "arguments":{ "content":"post-restart write", "importance":6 }
        }}),
    );
    let remembered = read_until_id(&rx, 2, RESPONSE_TIMEOUT);
    assert_ne!(
        remembered["result"]["isError"],
        json!(true),
        "remember after daemon restart failed: {remembered}"
    );
    let remembered_id = {
        let text = remembered["result"]["content"][0]["text"]
            .as_str()
            .expect("remember tool text");
        let payload: Value = serde_json::from_str(text).unwrap();
        payload["id"].as_str().expect("remember id").to_string()
    };

    // The event for the post-restart write must arrive through poll_changes.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let id = next_id;
        next_id += 1;
        let payload = poll_changes(&mut stdin, &rx, id, RESPONSE_TIMEOUT);
        let found = payload["events"]
            .as_array()
            .expect("events array")
            .iter()
            .any(|e| e["id"] == json!(remembered_id.as_str()) && e["kind"] == json!("Created"));
        if found {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "change event for {remembered_id} never arrived; last payload: {payload}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    drop(stdin);
    drop(adapter);
    drop(daemon);
    assert!(!socket.exists(), "replacement daemon survived teardown");
    assert!(!socket.with_extension("pid").exists());
}

#[tokio::test]
async fn mcp_decisions_require_opt_in_and_both_daemon_capabilities_with_restart_guidance() {
    use rb_proto::{bounded_framed, read_frame, write_frame, Handshake, HandshakeAck};

    for (missing, capabilities) in [
        (
            None,
            vec![rb_proto::CAP_ANCHORS, rb_proto::CAP_AGENT_DECISIONS],
        ),
        (Some("agent_decisions"), vec![rb_proto::CAP_ANCHORS]),
        (Some("anchors"), vec![rb_proto::CAP_AGENT_DECISIONS]),
        (Some("anchors"), vec![]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("old.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let mut cmd = Command::new(cargo_bin("rusty-brain"));
        cmd.env_clear()
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("RUSTY_BRAIN_DB", dir.path().join("unused.db"))
            .env("RUSTY_BRAIN_SOCKET", &socket)
            .env("RUSTY_BRAIN_NAMESPACE", "preflight");
        if missing.is_some() {
            cmd.env("RB_MCP_FULL_TOOLSET", "1");
        }
        let mut adapter = Reap(
            cmd.arg("mcp")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        // The first connection serves tools; leave the independent change subscriber queued.
        let mut peer = tokio::time::timeout(RESPONSE_TIMEOUT, async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut peer = bounded_framed(stream);
            let hello: Handshake = read_frame(&mut peer).await.unwrap();
            assert_eq!(hello.contract_version, 5);
            write_frame(
                &mut peer,
                &HandshakeAck {
                    contract_version: 5,
                    ok: true,
                    message: None,
                    capabilities: capabilities.into_iter().map(String::from).collect(),
                },
            )
            .await
            .unwrap();
            peer
        })
        .await
        .unwrap();
        let mut stdin = adapter.0.stdin.take().unwrap();
        let rx = spawn_line_reader(adapter.0.stdout.take().unwrap());
        send(
            &mut stdin,
            &json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{
                "name":"decision_get", "arguments":{"choice_key":"database/production"}
            }}),
        );
        let reply = read_until_id(&rx, 1, RESPONSE_TIMEOUT);
        let error = &reply["error"];
        let message = error["message"].as_str().unwrap();
        if let Some(capability) = missing {
            assert_eq!(error["code"], -32602);
            for hint in [capability, "upgrade", "restart"] {
                assert!(message.contains(hint), "{message}");
            }
        } else {
            assert_eq!(error["code"], -32601);
            assert!(message.contains("restart") && message.contains("RB_MCP_FULL_TOOLSET=1"));
        }
        drop(adapter);
        assert!(
            read_frame::<_, rb_proto::Request>(&mut peer).await.is_err(),
            "no decision or ranked fallback should reach the daemon"
        );
    }
}
