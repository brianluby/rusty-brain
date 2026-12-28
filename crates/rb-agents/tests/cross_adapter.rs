#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Cross-adapter normalization: all five CLI dialects map their
//! post-tool-execution event to the canonical `HookEvent::PostToolUse` with the
//! same `tool_name`.

use rb_agents::{agent_for, AgentId, HookEvent};

/// The representative post-tool payload for one CLI, keyed by `AgentId`.
fn post_tool_payload(id: AgentId) -> serde_json::Value {
    match id {
        AgentId::ClaudeCode => serde_json::json!({
            "session_id": "s",
            "transcript_path": "/t.jsonl",
            "cwd": "/proj",
            "permission_mode": "default",
            "hook_event_name": "PostToolUse",
            "tool_name": "Write",
            "tool_input": {"file_path": "/x"},
            "tool_response": {"ok": true}
        }),
        // OpenCode reports lowercase tool names verbatim; the adapter preserves
        // the CLI-native casing (capture-time normalization handles the mapping).
        AgentId::OpenCode => serde_json::json!({
            "type": "tool.execute.after",
            "directory": "/proj",
            "sessionID": "s",
            "tool": "write",
            "args": {"file_path": "/x"},
            "output": {"ok": true}
        }),
        AgentId::Gemini => serde_json::json!({
            "hook_event_name": "AfterTool",
            "cwd": "/proj",
            "session_id": "s",
            "tool_name": "Write",
            "tool_input": {"file_path": "/x"},
            "tool_response": {"ok": true}
        }),
        // Codex's file-edit tool is `apply_patch`, carrying the raw V4A patch
        // under `tool_input.command` (NO `file_path`). This mirrors the REAL
        // payload live-captured from codex-cli 0.144.1 (see
        // rb-hooks/tests/fixtures/codex/post_tool_use_apply_patch.json) —
        // Codex fires PostToolUse for apply_patch since 0.123.0
        // (openai/codex#16732).
        AgentId::Codex => serde_json::json!({
            "hook_event_name": "PostToolUse",
            "cwd": "/proj",
            "session_id": "s",
            "tool_name": "apply_patch",
            "tool_input": {"command": "*** Begin Patch\n*** Add File: notes.txt\n+recorded.\n*** End Patch\n"},
            "tool_response": "Exit code: 0\nOutput:\nSuccess. Updated the following files:\nA notes.txt\n"
        }),
        AgentId::Omp => serde_json::json!({
            "type": "tool_result",
            "cwd": "/proj",
            "session_id": "s",
            "tool_name": "write",
            "tool_input": {"file_path": "/x"},
            "tool_response": {"ok": true}
        }),
    }
}

#[test]
fn all_five_adapters_normalize_post_tool_use_event_with_cli_native_tool_name() {
    // Every dialect maps its post-tool event to canonical `PostToolUse`. The
    // adapter preserves the CLI's *native* tool-name spelling verbatim
    // (Claude/Gemini capitalize `Write`; OpenCode/OMP report lowercase `write`;
    // Codex reports `apply_patch` for file edits); normalizing to a single
    // canonical name is the capture layer's job.
    let cases = [
        (AgentId::ClaudeCode, "Write"),
        (AgentId::OpenCode, "write"),
        (AgentId::Gemini, "Write"),
        (AgentId::Codex, "apply_patch"),
        (AgentId::Omp, "write"),
    ];
    for (id, expected) in cases {
        let cli = agent_for(id);
        let raw = post_tool_payload(id);
        let ctx = cli.parse_input(&raw);
        match ctx.event {
            HookEvent::PostToolUse {
                tool_name,
                tool_call_id,
                ..
            } => {
                assert_eq!(tool_call_id, None, "no fabricated call for {id:?}");
                assert_eq!(tool_name, expected, "tool_name mismatch for {id:?}");
            }
            other => panic!("expected PostToolUse for {id:?}, got {other:?}"),
        }
    }
}

#[test]
fn claude_vetoes_failed_lookups_without_erasing_other_tool_errors() {
    let agent = agent_for(AgentId::ClaudeCode);
    let mut raw = post_tool_payload(AgentId::ClaudeCode);
    raw["isError"] = serde_json::json!(true);
    raw["tool_response"] = serde_json::json!({"error":"failed"});
    for (name, lookup) in [
        ("mcp__plugin_tools_rusty-brain__get", true),
        ("mcp__rusty_brain_recall", true),
        ("RustyBrain:Context", true),
        ("rusty_brain_decision_get", true),
        ("mcp__other_rusty_brain__get", false),
        ("Write", false),
    ] {
        raw["tool_name"] = serde_json::json!(name);
        let HookEvent::PostToolUse { tool_response, .. } = agent.parse_input(&raw).event else {
            panic!("lost {name} event");
        };
        if lookup {
            assert!(tool_response.is_null(), "{name}");
        } else {
            assert_eq!(tool_response, raw["tool_response"], "{name}");
        }
    }
}

#[test]
fn decision_lookup_cannot_discard_outer_failures_or_truncation() {
    use serde_json::json;
    let current = include_str!("../../rb-hooks/tests/fixtures/decision-get-v1.json");
    for agent in [AgentId::ClaudeCode, AgentId::Omp] {
        let mut event = post_tool_payload(agent);
        event["tool_name"] = json!("mcp__rusty_brain__decision_get");
        event["tool_input"] = json!({});
        event["tool_response"] = if agent == AgentId::Omp {
            json!({"is_error":false,"content":[{"type":"text","text":current}]})
        } else {
            json!(current)
        };
        assert!(matches!(agent_for(agent).parse_input(&event).event,
            HookEvent::PostToolUse {tool_response, ..} if tool_response == event["tool_response"]));
        for (key, flag) in [
            ("isError", json!(true)),
            ("partial", json!(true)),
            ("success", json!(false)),
            ("exit_code", json!(1)),
            ("meta", json!({"truncation":{"artifactId":"partial"}})),
            ("holder", json!({"id":"conflicting-holder"})),
            ("status", json!("restricted")),
        ] {
            event[key] = flag;
            assert!(
                matches!(agent_for(agent).parse_input(&event).event,
                HookEvent::PostToolUse {tool_response, ..} if tool_response.is_null()),
                "{agent:?}: {key}"
            );
            event.as_object_mut().unwrap().remove(key);
        }
    }
}

#[test]
fn render_output_continue_is_true_for_all_five() {
    use rb_agents::HookResult;
    for id in [
        AgentId::ClaudeCode,
        AgentId::OpenCode,
        AgentId::Gemini,
        AgentId::Codex,
        AgentId::Omp,
    ] {
        let cli = agent_for(id);
        let out = cli.render_output(&HookResult {
            system_message: None,
            continue_execution: true,
            ..HookResult::default()
        });
        assert_eq!(
            out["continue"],
            serde_json::json!(true),
            "continue flag missing/false for {id:?}"
        );
    }
}

#[test]
fn fixture_gated_boundary_events_stay_stop_until_verified() {
    // Codex (`Stop`) and Gemini (`SessionEnd`) have no recorded lifecycle fixture
    // proving their terminus cadence yet, so their boundary stays canonical Stop
    // (stores nothing) rather than guessing a checkpoint/terminus mapping.
    // OpenCode is NO LONGER here: its `session.idle` FOLD is fixture-backed by a
    // green lifecycle test (see `opencode_session_idle_maps_to_checkpoint_not_stop`).
    let cases = [
        (
            AgentId::Gemini,
            serde_json::json!({
                "hook_event_name": "SessionEnd",
                "cwd": "/proj",
                "session_id": "s"
            }),
            "SessionEnd",
        ),
        (
            AgentId::Codex,
            serde_json::json!({
                "hook_event_name": "Stop",
                "cwd": "/proj",
                "session_id": "s"
            }),
            "Stop",
        ),
    ];
    for (id, raw, reason) in cases {
        let cli = agent_for(id);
        let ctx = cli.parse_input(&raw);
        assert_eq!(
            ctx.event,
            HookEvent::Stop {
                last_assistant_message: None,
                stop_hook_active: false,
            },
            "{id:?} boundary {reason:?} must not checkpoint until a real fixture verifies it"
        );
    }
}

#[test]
fn opencode_session_idle_maps_to_checkpoint_not_stop() {
    // Gap A: OpenCode's `session.idle` is the fold event. Its FOLD behavior is
    // fixture-backed (a green lifecycle test); its firing cadence is ambiguous
    // (one-run terminus.json: fired=2, verdict `ambiguous`), and SessionCheckpoint
    // is multi-fire-safe for ANY count >= 1 — so it maps to canonical
    // SessionCheckpoint, NOT Stop, restoring capture that Stop dropped. This is the
    // worked example the Codex / Gemini terminus decisions follow once their
    // fixtures land.
    let cli = agent_for(AgentId::OpenCode);
    let ctx = cli.parse_input(&serde_json::json!({
        "type": "session.idle",
        "directory": "/proj",
        "sessionID": "s"
    }));
    assert_eq!(ctx.event, HookEvent::SessionCheckpoint { reason: None });
}
