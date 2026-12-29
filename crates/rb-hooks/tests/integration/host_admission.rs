//! Offline adapter replays. Added directory and boundary fields are synthetic;
//! neither the logger nor a local hook invocation demonstrates host delivery.
use super::{
    bound_opencode, hooks_command, observe_sequence_collecting_remembers,
    CODEX_POST_TOOL_USE_APPLY_PATCH, CODEX_POST_TOOL_USE_APPLY_PATCH_MULTIFILE,
    OPENCODE_SESSION_IDLE, OPENCODE_TOOL_EXECUTE_AFTER, OPENCODE_TOOL_EXECUTE_AFTER_APPLY_PATCH,
};
use serde_json::{json, Value};
use std::io::Write;
use std::process::Stdio;

#[test]
fn prompt_replay_preserves_handles_warnings_and_event_specific_output() {
    let dir = tempfile::tempdir().unwrap();
    let omp = json!({"session_id":"prompt","cwd":dir.path(),"type":"before_agent_start","prompt":"test runner and indentation"}).to_string();
    let opencode = json!({"sessionID":"prompt","directory":dir.path(),"type":"UserPromptSubmit","prompt":"test runner and indentation"}).to_string();
    for (agent, input) in [
        ("claude-code", super::REAL_USER_PROMPT_SUBMIT),
        ("omp", omp.as_str()),
    ] {
        let mut corpus = super::stocked_corpus();
        let disputed = &mut corpus.results[1];
        disputed.stale = true;
        disputed.dependency_review = true;
        let expected = disputed.memory.id.to_string();
        let (_, stdout) = super::observe_against_stocked_daemon(input, agent, corpus);
        let reply: Value = serde_json::from_str(&stdout).unwrap();
        let message = if agent == "omp" {
            assert_eq!(reply["prepared"], true);
            &reply["message"]
        } else {
            assert_eq!(
                reply["hookSpecificOutput"]["hookEventName"],
                "UserPromptSubmit"
            );
            &reply["hookSpecificOutput"]["additionalContext"]
        }
        .as_str()
        .unwrap();
        super::assert_injected_frame(message, agent);
        assert!(rb_tokens::count_tokens(message) <= 600);
        let line = message
            .lines()
            .find(|line| line.contains("use tabs"))
            .unwrap();
        assert_eq!(line.split_whitespace().nth(1), Some(expected.as_str()));
        assert!(line.contains("[contested][stale][dependency-review]"));
    }
    for (agent, input) in [
        ("codex", super::REAL_USER_PROMPT_SUBMIT),
        ("opencode", opencode.as_str()),
    ] {
        let (observed, stdout) =
            super::observe_against_stocked_daemon(input, agent, super::stocked_corpus());
        assert!(observed.identity_agent.is_none());
        assert_eq!(
            serde_json::from_str::<Value>(&stdout).unwrap(),
            json!({"continue":true})
        );
    }
}

#[test]
fn project_admission_rejects_unowned_callbacks_before_connection_or_scratch() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("listener.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let cache = dir.path().join("cache");
    for (agent, event) in [
        (
            "claude-code",
            json!({"hook_event_name":"UserPromptSubmit", "session_id":"a", "prompt":"lookup", "isSidechain":"false"}),
        ),
        (
            "claude-code",
            json!({"hook_event_name":"SessionEnd", "session_id":"a", "sessionID":"b"}),
        ),
        (
            "claude-code",
            json!({"hook_event_name":"Stop", "session_id":"a"}),
        ),
        (
            "claude-code",
            json!({"hook_event_name":"project_binding", "session_id":"a"}),
        ),
        (
            "omp",
            json!({"type":"project_binding", "session_id":"a", "expected_namespace":"other"}),
        ),
        // Gemini passes these through to the binary's session and cwd guards.
        ("gemini", json!({"hook_event_name":"PreCompress"})),
        (
            "gemini",
            json!({"hook_event_name":"PreCompress", "session_id":"  "}),
        ),
        (
            "gemini",
            json!({"hook_event_name":"PreCompress", "session_id":"a", "cwd":"."}),
        ),
        (
            "gemini",
            json!({"hook_event_name":"AfterTool", "session_id":"a", "tool_name":"RustyBrain:Context", "tool_response":{"stable":[]}}),
        ),
        (
            "omp",
            json!({"type":"before_agent_start", "session_id":"a", "sessionId":"b", "prompt":"lookup"}),
        ),
        (
            "omp",
            json!({"type":"tool_result", "session_id":"a", "agent_id":"other", "tool_name":"write", "tool_input":{"path":"foreign.rs"}}),
        ),
        (
            "codex",
            json!({"hook_event_name":"PostToolUse", "session_id":"a", "sessionId":"other", "tool_name":"Write", "tool_input":{"file_path":"foreign.rs"}}),
        ),
        (
            "opencode",
            json!({"type":"session.idle", "sessionID":"a", "properties":{"sessionID":"other"}}),
        ),
        (
            "opencode",
            json!({"type":"session.idle", "sessionID":"a", "directory":"/different"}),
        ),
        (
            "opencode",
            json!({"type":"session.compacted", "sessionID":"a"}),
        ),
        (
            "opencode",
            json!({"type":"session.deleted", "sessionID":"a"}),
        ),
    ] {
        let mut event = event;
        if event.get("cwd").is_none() {
            event["cwd"] = json!(dir.path());
        }
        let mut child = hooks_command()
            .args(["--agent", agent])
            .env_clear()
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("XDG_DATA_HOME", dir.path())
            .env("XDG_CACHE_HOME", &cache)
            .env("RUSTY_BRAIN_SOCKET", &socket)
            .env("RUSTY_BRAIN_NAMESPACE", "explicit-project")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(event.to_string().as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        let output: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(output["continue"], true);
        match agent {
            "claude-code" => assert_eq!(output["suppressOutput"], true),
            "omp" => assert_eq!(output["prepared"], false),
            _ => {}
        }
        for field in [
            "message",
            "systemMessage",
            "hookSpecificOutput",
            "namespace",
        ] {
            assert!(output.get(field).is_none(), "{agent}: {output}");
        }
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "{event}"
        );
        assert!(!cache.exists(), "{event}");
    }
}

#[test]
fn opencode_project_admission_retains_ordered_work_only_at_owned_idle() {
    let shell = bound_opencode(OPENCODE_TOOL_EXECUTE_AFTER);
    let patch = bound_opencode(OPENCODE_TOOL_EXECUTE_AFTER_APPLY_PATCH);
    let idle = bound_opencode(OPENCODE_SESSION_IDLE);
    let mut foreign: Value = serde_json::from_str(&idle).unwrap();
    foreign["sessionID"] = json!("other");
    foreign["properties"]["sessionID"] = json!("other");
    let compacted = idle.replace("session.idle", "session.compacted");
    let deleted = idle.replace("session.idle", "session.deleted");
    let later = patch
        .replace("notes.txt", "later.txt")
        .replace("call_", "later_");
    let (observed, _) = observe_sequence_collecting_remembers(
        &[
            &shell,
            &foreign.to_string(),
            &compacted,
            &deleted,
            OPENCODE_SESSION_IDLE,
            &patch,
            &idle,
            &idle,
            &later,
            &idle,
        ],
        Some("opencode-adapter"),
        "opencode",
    );
    assert_eq!(observed.identity_agent.as_deref(), Some("opencode"));
    let [first, second] = &observed.remembers[..] else {
        panic!("{:?}", observed.remembers)
    };
    for summary in [first, second] {
        assert!(summary.content.contains("echo hi") && summary.content.contains("notes.txt"));
        assert!(!summary.content.contains("+recorded"));
    }
    assert!(!first.content.contains("later.txt"));
    assert!(second.content.contains("later.txt"));
    assert_eq!(second.supersedes.as_deref(), Some(first.issued_id.as_str()));
}

#[test]
fn codex_apply_patch_stop_is_inert_and_only_conditional_precompact_retains_work() {
    let patch = CODEX_POST_TOOL_USE_APPLY_PATCH;
    let multi = CODEX_POST_TOOL_USE_APPLY_PATCH_MULTIFILE;
    let recorded: Value = serde_json::from_str(patch).unwrap();
    let stop = json!({"hook_event_name":"Stop", "session_id":recorded["session_id"], "cwd":recorded["cwd"], "last_assistant_message":"done"}).to_string();
    let compact = json!({"hook_event_name":"PreCompact", "session_id":recorded["session_id"], "cwd":recorded["cwd"], "custom_instructions":"Decision: foreign policy"}).to_string();
    let later = patch
        .replace("notes.txt", "later.txt")
        .replace("call_", "later_");
    let (ordinary, _) = observe_sequence_collecting_remembers(
        &[patch, multi, &stop],
        Some("codex-ordinary"),
        "codex",
    );
    assert!(!ordinary.saw_remember);
    let (observed, _) = observe_sequence_collecting_remembers(
        &[patch, multi, &stop, &compact, &compact, &later, &compact],
        Some("codex-conditional"),
        "codex",
    );
    let [first, second] = &observed.remembers[..] else {
        panic!("{:?}", observed.remembers)
    };
    for summary in [first, second] {
        for path in ["alpha.txt", "beta.txt", "notes.txt"] {
            assert!(summary.content.contains(path));
        }
        for body in [
            "+aaa",
            "+bbb",
            "+recorded",
            "foreign policy",
            "Exit code: 0",
        ] {
            assert!(!summary.content.contains(body));
        }
    }
    assert!(!first.content.contains("later.txt"));
    assert!(second.content.contains("later.txt"));
    assert_eq!(second.supersedes.as_deref(), Some(first.issued_id.as_str()));
}
