//! Synthetic controls for the offline fixture recorder, not host evidence.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/record-agent-fixtures.sh")
}

#[test]
fn self_test_passes() {
    let out = Command::new("bash")
        .arg(script())
        .arg("--self-test")
        .output()
        .expect("run self-test");
    assert!(
        out.status.success(),
        "self-test failed:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn dry_run_all_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("dry-run");
    let out = Command::new("bash")
        .arg(script())
        .args(["--dry-run", "--agent", "all", "--out-dir"])
        .arg(&base)
        .output()
        .expect("run dry-run");
    assert!(
        out.status.success(),
        "dry-run failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Each agent must land in its OWN subfolder (no clobbering) with a valid
    // hooks.json/plugin, a parseable terminus.json, and a README.
    for agent in ["codex", "opencode"] {
        let dir = base.join(agent);
        let readme = dir.join("README.md");
        assert!(readme.is_file(), "missing {agent} README.md");
        let readme_txt = std::fs::read_to_string(&readme).expect("read README");
        assert!(
            readme_txt.contains(&format!("# {agent} Fixture Status")),
            "{agent} README was clobbered or mis-titled:\n{readme_txt}"
        );
        assert!(
            readme_txt.contains("## Provenance") && readme_txt.contains("## Files"),
            "{agent} README missing required sections"
        );

        let terminus = dir.join("terminus.json");
        assert!(terminus.is_file(), "missing {agent} terminus.json");
        let terminus_txt = std::fs::read_to_string(&terminus).expect("read terminus.json");
        let parsed: serde_json::Value =
            serde_json::from_str(&terminus_txt).expect("terminus.json is valid JSON");
        assert_eq!(
            parsed,
            json!({"verdict":"ambiguous","fired":null,"turns":null})
        );
    }

    // codex hooks.json must be valid JSON registering the four lifecycle events.
    let hooks_txt =
        std::fs::read_to_string(base.join("codex/.codex/hooks.json")).expect("read hooks.json");
    let hooks: serde_json::Value =
        serde_json::from_str(&hooks_txt).expect("codex hooks.json is valid JSON");
    for ev in ["SessionStart", "PostToolUse", "Stop", "PreCompact"] {
        assert!(
            hooks["hooks"].get(ev).is_some(),
            "codex hooks.json missing event {ev}"
        );
    }

    let plugin = base.join("opencode/.opencode/plugin/fixture-logger.mjs");
    let output = Command::new("node")
        .current_dir(dir.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .args(["--input-type=module", "-e", r#"
            const {default: logger} = await import('./dry-run/opencode/.opencode/plugin/fixture-logger.mjs');
            const hooks = await logger({emit: row => console.log(JSON.stringify(row))});
            const idle = {event:{type:'session.idle', properties:{sessionID:'s'}}};
            await hooks.event(idle);
            await hooks['tool.execute.after']({sessionID:'s',tool:'bash',args:{}}, {output:'<redacted>'});
            await hooks.event(idle);
        "#])
        .output().unwrap();
    assert!(
        plugin.is_file() && output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let callbacks = lines(&output.stdout);
    assert_eq!(
        callbacks[0],
        json!({"callback":"event","args":[{"event":{"type":"session.idle","properties":{"sessionID":"s"}}}]})
    );
    assert_eq!(
        callbacks[1],
        json!({"callback":"tool.execute.after","args":[{"sessionID":"s","tool":"bash","args":{}},{"output":"<redacted>"}]})
    );
    assert_eq!(callbacks[2], callbacks[0]);
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        1,
        "unexpected log beside dry-run"
    );
}

fn lines(bytes: &[u8]) -> Vec<Value> {
    std::str::from_utf8(bytes)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

fn export(agent: &str, records: Value) -> Value {
    json!({"fixture_version":1, "agent":agent, "host_version":"1.2.3", "mode":"headless",
           "date":"2026-12-01", "platform":"Darwin-25.5.0", "configuration":"fixture-config-1",
           "source":"synthetic", "authorized":true, "isolated":true, "sanitized":true, "reviewed":true, "producer_exit":0,
           "consumer":"unobserved", "missing":["prompt"], "reproduction":"fixture-case-1", "records":records})
}

fn recorder<'a>(root: &Path, args: impl IntoIterator<Item = &'a str>) -> Output {
    for host in ["codex", "opencode"] {
        let trap = root.join(host);
        fs::write(&trap, "#!/bin/sh\ntouch \"$HOME/executed\"\nexit 1\n").unwrap();
        fs::set_permissions(trap, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let output = Command::new("/bin/bash")
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .arg(script())
        .args(args)
        .output()
        .unwrap();
    assert!(!root.join("executed").exists());
    for bytes in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("CANARY"));
    }
    output
}

fn stage(root: &Path, input: &Value) -> Output {
    fs::write(root.join("export.json"), input.to_string()).unwrap();
    recorder(
        root,
        [
            "--stage",
            "export.json",
            "--agent",
            input["agent"].as_str().unwrap(),
            "--out-dir",
            "v1",
        ],
    )
}

#[test]
fn help_and_implicit_dry_run_leave_no_fixture_tree() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for flag in ["-h", "--help"] {
        let help = recorder(root, [flag]);
        assert!(help.status.success(), "{help:?}");
        let usage = String::from_utf8_lossy(&help.stdout);
        assert!(usage.contains("--dry-run") && usage.contains("--stage"));
    }
    let dry = recorder(root, ["--dry-run", "--agent", "opencode"]);
    assert!(dry.status.success(), "{dry:?}");
    assert!(String::from_utf8_lossy(&dry.stdout).contains("no recording"));
    // Only the two host traps may remain in the isolated HOME, cwd and TMPDIR.
    assert_eq!(fs::read_dir(root).unwrap().count(), 2);
}

#[test]
fn recorder_rejects_live_trust_and_ambiguous_modes_before_writing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let input = export(
        "codex",
        json!([{"callback":"stdin","args":[{"hook_event_name":"Stop","session_id":"s"}]}]),
    );
    fs::write(root.join("export.json"), input.to_string()).unwrap();
    for args in [
        "--setup-trust codex",
        "--agent codex --out-dir v1",
        "--dry-run --agent codex --out-dir",
        "--dry-run --agent codex --agent opencode --out-dir v1",
        "--dry-run --agent unknown --out-dir v1",
        "--dry-run --agent codex --stage export.json --out-dir v1",
        "--stage export.json --agent all --out-dir v1",
    ] {
        let out = recorder(root, args.split_whitespace());
        assert!(!out.status.success(), "accepted {args}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("--dry-run"),
            "{args}: {out:?}"
        );
        assert!(!root.join("v1").exists());
    }
}

#[test]
fn dry_run_all_refuses_existing_agent_before_creating_other_layouts() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let single = ["--dry-run", "--agent", "opencode", "--out-dir", "out"];
    let dry = recorder(root, single);
    assert!(dry.status.success(), "{dry:?}");
    let prior = root.join("out/opencode/terminus.json");
    fs::write(&prior, "prior evidence").unwrap();
    let all = recorder(root, ["--dry-run", "--agent", "all", "--out-dir", "out"]);
    assert!(!all.status.success());
    assert!(!root.join("out/codex").exists());
    assert_eq!(fs::read_to_string(prior).unwrap(), "prior evidence");
}

#[test]
fn stage_distinguishes_unobserved_terminus_from_one_callback() {
    for (agent, tool, end) in [
        (
            "codex",
            json!({"callback":"stdin","args":[{"hook_event_name":"PostToolUse","session_id":"s",
                "tool_name":"shell","tool_input":{},"tool_response":{}}]}),
            json!({"callback":"stdin","args":[{"hook_event_name":"Stop","session_id":"s"}]}),
        ),
        (
            "opencode",
            json!({"callback":"tool.execute.after","args":[{"sessionID":"s","tool":"bash","args":{}},{"output":""}]}),
            json!({"callback":"event","args":[{"event":{"type":"session.idle","properties":{"sessionID":"s"}}}]}),
        ),
    ] {
        for (records, fired) in [(json!([tool]), Value::Null), (json!([tool, end]), json!(1))] {
            let temp = tempfile::tempdir().unwrap();
            let output = stage(temp.path(), &export(agent, records));
            assert!(output.status.success(), "{agent}: {output:?}");
            let bytes = fs::read(temp.path().join("v1/terminus.json")).unwrap();
            assert_eq!(
                lines(&bytes),
                [json!({"verdict":"ambiguous","fired":fired,"turns":null})]
            );
        }
    }
}

#[test]
fn stage_preserves_order_and_distinguishes_callback_arguments_from_projections() {
    let temp = tempfile::tempdir().unwrap();
    let idle = json!({"callback":"event","args":[{"event":{"type":"session.idle","properties":{"sessionID":"s"}}}]});
    let input = export(
        "opencode",
        json!([
            {"marker":"user_turn", "session":"s", "turn":"t1"},
            {"callback":"tool.execute.after","args":[{"sessionID":"s","tool":"bash","args":{"command":"API_KEY=CANARY","workdir":"/Users/CANARY/proj"}},
             {"output":"body-CANARY", "metadata":{"token":"CANARY","exit":0,"path":"Users/CANARY/file"}}]},
            idle, {"result":{"type":"step_start"}}, {"result":{"type":"text","text":"Bearer CANARY-sample"}},
            {"result":{"type":"step_finish"}}, idle, {"marker":"exit","session":"s"}
        ]),
    );
    let output = stage(temp.path(), &input);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let staged = temp.path().join("v1");
    for entry in fs::read_dir(&staged).unwrap() {
        assert!(!fs::read_to_string(entry.unwrap().path())
            .unwrap()
            .contains("CANARY"));
    }
    let timeline = lines(&fs::read(staged.join("timeline.jsonl")).unwrap());
    assert_eq!(timeline.len(), 8);
    assert_eq!(timeline[1]["args"][1]["metadata"]["exit"], 0);
    assert_eq!(timeline[1]["args"][1]["output"], "<redacted>");
    assert_eq!(timeline[2], idle);
    assert_eq!(timeline[4]["result"]["type"], "text");
    assert_eq!(timeline[6], idle);
    let replay = lines(&fs::read(staged.join("projections.jsonl")).unwrap());
    assert_eq!(replay.len(), 3);
    assert_eq!(replay[0]["type"], "tool.execute.after");
    assert_eq!(replay[1]["type"], "session.idle");
    assert_eq!(replay[1], replay[2]);
    assert!(replay[1].get("directory").is_none());
    assert_eq!(
        lines(&fs::read(staged.join("terminus.json")).unwrap())[0],
        json!({"fired":2,"turns":1,"verdict":"ambiguous"})
    );
    assert_eq!(
        lines(&fs::read(staged.join("manifest.json")).unwrap())[0]["source"],
        "synthetic"
    );
}

#[test]
fn codex_preserves_repeats_without_inventing_turns_or_replacing_prior_versions() {
    let temp = tempfile::tempdir().unwrap();
    let stop = json!({"callback":"stdin","args":[{"hook_event_name":"Stop","session_id":"s","cwd":"/fixture/project"}]});
    let input = export(
        "codex",
        json!([stop,{"result":{"type":"item.completed"}},stop]),
    );
    let output = stage(temp.path(), &input);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let staged = temp.path().join("v1");
    let timeline = staged.join("timeline.jsonl");
    assert_eq!(
        lines(&fs::read(&timeline).unwrap()),
        input["records"].as_array().unwrap().as_slice()
    );
    assert_eq!(
        lines(&fs::read(staged.join("terminus.json")).unwrap())[0],
        json!({"fired":2,"turns":null,"verdict":"ambiguous"})
    );
    let extra = export(
        "codex",
        json!([{"callback":"stdin","args":[{"hook_event_name":"Stop","session_id":"s","other":"CANARY", "metadata":{"values":["CANARY"]}}]}]),
    );
    let more = temp.path().join("more");
    fs::create_dir(&more).unwrap();
    assert!(stage(&more, &extra).status.success());
    assert!(!fs::read_to_string(more.join("v1/timeline.jsonl"))
        .unwrap()
        .contains("CANARY"));
    fs::write(&timeline, "old version").unwrap();
    assert!(!stage(temp.path(), &input).status.success());
    assert_eq!(fs::read_to_string(&timeline).unwrap(), "old version");
    let other = temp.path().join("other");
    fs::create_dir(&other).unwrap();
    symlink(staged, other.join("v1")).unwrap();
    assert!(!stage(&other, &input).status.success());
    assert_eq!(fs::read_to_string(timeline).unwrap(), "old version");
}

#[test]
fn completed_results_require_every_reported_exit_to_be_integer_zero() {
    let stop = json!({"callback":"stdin","args":[{"hook_event_name":"Stop","session_id":"s"}]});
    let idle = json!({"callback":"event","args":[{"event":{"type":"session.idle","properties":{"sessionID":"s"}}}]});
    for (agent, callback, kind, mut success, failures) in [
        (
            "codex",
            stop,
            "item.completed",
            json!({"item":{"type":"command_execution","status":"completed","exit_code":0}}),
            [
                json!({"item":{"type":"command_execution","status":"completed","exit_code":1}}),
                json!({"item":{"exit_code":0,"exitCode":-1}}),
                json!({"item":{"exit_code":false}}),
                json!({"item":{"exitCode":"0"}}),
                json!({"item":{"exit_code":0,"isError":false,"is_error":true}}),
            ],
        ),
        (
            "opencode",
            idle,
            "tool_use",
            json!({"part":{"state":{"status":"completed","metadata":{"exit":0}}}}),
            [
                json!({"part":{"state":{"status":"completed","metadata":{"exit":2}}}}),
                json!({"success":true,"exitCode":0,"details":[{"metadata":{"exit":1}}]}),
                json!({"part":{"state":{"metadata":{"exit":0.0}}}}),
                json!({"part":{"state":{"metadata":{"exit":null}}}}),
                json!({"part":{"state":{"metadata":{"exit":0,"isError":true}}}}),
            ],
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        for mut result in failures {
            result["type"] = json!(kind);
            result["output"] = json!("CANARY");
            let input = export(agent, json!([callback, {"result":result}]));
            assert!(!stage(temp.path(), &input).status.success(), "{result}");
            assert!(!temp.path().join("v1").exists());
        }
        success["type"] = json!(kind);
        let input = export(
            agent,
            json!([callback, {"result":success}, {"result":{"type":kind,"exitCode":0}}, {"result":{"type":kind}}]),
        );
        let output = stage(temp.path(), &input);
        assert!(output.status.success(), "{agent}: {output:?}");
        let timeline = lines(&fs::read(temp.path().join("v1/timeline.jsonl")).unwrap());
        assert_eq!(timeline[1]["result"], success);
        assert_eq!(timeline[2]["result"]["exitCode"], 0);
        assert_eq!(timeline[3]["result"], json!({"type":kind}));
    }
}

#[test]
fn staged_session_aliases_correlate_results_without_exposing_private_fields() {
    let temp = tempfile::tempdir().unwrap();
    let stop = json!({"callback":"stdin","args":[{"hook_event_name":"Stop","session_id":"s"}]});
    let aliases = json!({"thread_id":"s", "threadId":"s", "threadID":"s", "sessionId":"s"});
    let input = export(
        "codex",
        json!([stop, {"result":{"type":"thread.started", "thread_id":"s"}},
               {"result":{"type":"item.completed", "item":aliases, "content":aliases}}]),
    );
    assert!(stage(temp.path(), &input).status.success());
    let timeline = lines(&fs::read(temp.path().join("v1/timeline.jsonl")).unwrap());
    assert_eq!(timeline[1]["result"]["thread_id"], "s");
    assert_eq!(timeline[2]["result"]["item"], aliases);
    for name in aliases.as_object().unwrap().keys() {
        assert_eq!(timeline[2]["result"]["content"][name], "<redacted>");
    }
}

#[test]
fn recorder_refuses_mixed_session_results_before_staging() {
    let temp = tempfile::tempdir().unwrap();
    let idle = json!({"callback":"event","args":[{"event":{"type":"session.idle","properties":{"sessionID":"s"}}}]});
    let stop = json!({"callback":"stdin","args":[{"hook_event_name":"Stop","session_id":"s"}]});
    for (agent, callback, result) in [
        (
            "opencode",
            &idle,
            json!({"type":"step_start", "sessionID":"other"}),
        ),
        (
            "opencode",
            &idle,
            json!({"type":"step_start", "sessionID":"s", "part":{"sessionID":"other"}}),
        ),
        (
            "codex",
            &stop,
            json!({"type":"thread.started", "thread_id":"other"}),
        ),
        (
            "codex",
            &stop,
            json!({"type":"item.completed", "item":{"session_id":"other"}}),
        ),
    ] {
        let input = export(agent, json!([callback, {"result":result}]));
        assert!(!stage(temp.path(), &input).status.success());
        assert!(!temp.path().join("v1").exists());
    }
    let matching = export(
        "opencode",
        json!([idle,{"result":{"type":"step_start","sessionID":"s","part":{"sessionID":"s"}}}]),
    );
    assert!(stage(temp.path(), &matching).status.success());
}

#[test]
fn incomplete_failed_or_unreviewed_exports_never_create_evidence() {
    let temp = tempfile::tempdir().unwrap();
    let valid = export(
        "codex",
        json!([{"callback":"stdin","args":[{"hook_event_name":"Stop","session_id":"s"}]}]),
    );
    for (key, bad) in [
        ("records", json!([])),
        ("records", json!([{"result":{"type":"text"}}])),
        (
            "records",
            json!([valid["records"][0],{"result":{"type":"error","message":"CANARY"}}]),
        ),
        (
            "records",
            json!([valid["records"][0],{"result":{"type":"item.completed","item":{"status":"failed"}}}]),
        ),
        (
            "records",
            json!([valid["records"][0],{"result":{"type":"tool_use","part":{"state":{"status":"error"}}}}]),
        ),
        (
            "records",
            json!([valid["records"][0],{"marker":"user_turn","session":"other","turn":"t1"}]),
        ),
        (
            "records",
            json!([valid["records"][0],{"marker":"user_turn","session":"s","turn":"t1"},{"marker":"user_turn","session":"s","turn":"t1"}]),
        ),
        (
            "records",
            json!([valid["records"][0],{"callback":"stdin","args":[{"hook_event_name":"Stop","session_id":"s","cwd":"/fixture/../CANARY"}]}]),
        ),
        ("records", json!([{"type":"session.idle","sessionID":"s"}])),
        ("producer_exit", json!(1)),
        ("reviewed", json!(false)),
        ("isolated", json!(false)),
        ("host_version", json!("")),
        ("source", json!("CANARY")),
        ("authorized", json!(false)),
        ("sanitized", json!(false)),
        ("date", json!("2026-02-30")),
        ("producer_exit", json!(false)),
        ("mode", json!("/home/CANARY")),
    ] {
        let mut input = valid.clone();
        input[key] = bad;
        assert!(
            !stage(temp.path(), &input).status.success(),
            "accepted invalid {key}"
        );
        assert!(!temp.path().join("v1").exists());
    }
}
