#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Cross-adapter normalization: all five CLI dialects map their
//! post-tool-execution event to the canonical `HookEvent::PostToolUse` with the
//! same `tool_name`.

use rb_agents::{agent_for, AgentId, HookEvent};
use serde_json::json;

#[test]
fn project_admission_requires_unambiguous_host_identity() {
    for agent in [
        AgentId::ClaudeCode,
        AgentId::Omp,
        AgentId::Codex,
        AgentId::OpenCode,
    ] {
        let raw = post_tool_payload(agent);
        let (cwd, sid) = if agent == AgentId::OpenCode {
            ("directory", "sessionID")
        } else {
            ("cwd", "session_id")
        };
        for (field, value) in [
            (cwd, json!(null)),
            (cwd, json!(".")),
            (cwd, json!("")),
            (cwd, json!("/bad\0path")),
            (sid, json!(null)),
            (sid, json!(" ")),
            (sid, json!(false)),
            (sid, json!(" s")),
            ("sessionId", json!("other")),
            ("sessionID", json!(false)),
            ("isSidechain", json!(true)),
            ("isSidechain", json!("false")),
            ("agent_id", json!("delegate")),
            ("parentSessionId", json!("foreign")),
            (
                if agent == AgentId::OpenCode {
                    "cwd"
                } else {
                    "directory"
                },
                json!("/other"),
            ),
        ] {
            let mut invalid = raw.clone();
            invalid[field] = value;
            let ctx = agent_for(agent).parse_input(&invalid);
            assert!(
                matches!(ctx.event, HookEvent::Other(_))
                    && ctx.session_id.is_none()
                    && ctx.transcript_path.is_none(),
                "{agent:?}: {field}"
            );
        }
        let mut tool = raw;
        tool[if agent == AgentId::OpenCode {
            "args"
        } else {
            "tool_input"
        }]["cwd"] = json!("/other");
        let ctx = agent_for(agent).parse_input(&tool);
        assert!(matches!(ctx.event, HookEvent::PostToolUse { .. }));
        assert_eq!(ctx.cwd.to_str(), Some("/proj"));
    }
}

#[test]
fn decision_lookup_unverified_producers_never_forward_read_results() {
    let result = include_str!("../../rb-hooks/tests/fixtures/decision-get-v1.json");
    for agent in [AgentId::Codex, AgentId::OpenCode, AgentId::Gemini] {
        let mut raw = post_tool_payload(agent);
        let (name, response) = if agent == AgentId::OpenCode {
            ("tool", "output")
        } else {
            ("tool_name", "tool_response")
        };
        for operation in ["get", "decision_get", "recall", "context"] {
            raw[name] = json!(format!("mcp__rusty-brain__{operation}"));
            raw[response] = json!(result);
            let event = agent_for(agent).parse_input(&raw).event;
            assert!(
                matches!(
                    event,
                    HookEvent::PostToolUse {
                        tool_response: serde_json::Value::Null,
                        ..
                    } | HookEvent::Other(_)
                ),
                "{agent:?} {operation}"
            );
        }
    }
}

#[test]
fn codex_stop_hints_do_not_classify_a_terminus_or_authorize_a_transcript() {
    let cli = agent_for(AgentId::Codex);
    let mut raw = json!({"hook_event_name":"Stop", "cwd":"/p", "session_id":"s", "transcript_path":"/unverified", "stop_hook_active":true, "reason":"session_end", "last_assistant_message":"finished"});
    let ctx = cli.parse_input(&raw);
    assert!(matches!(ctx.event, HookEvent::Stop { .. }));
    assert!(ctx.transcript_path.is_none());
    raw["hook_event_name"] = json!("PreCompact");
    let ctx = cli.parse_input(&raw);
    assert!(matches!(ctx.event, HookEvent::PreCompact { .. }));
    assert!(ctx.transcript_path.is_none());
}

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
fn decision_lookup_rejects_foreign_response_wrappers_before_projection() {
    let current = include_str!("../../rb-hooks/tests/fixtures/decision-get-v1.json");
    for id in [AgentId::ClaudeCode, AgentId::Omp] {
        let mut raw = post_tool_payload(id);
        raw["tool_name"] = json!("mcp__rusty_brain__decision_get");
        raw["tool_input"] = json!({});
        let block = json!({"type":"text","text":current});
        let wrapper = json!({"sessionID":"s","cwd":"/proj","mcpToolName":"decision_get","is_error":false,"content":[block]});
        raw["tool_response"] = wrapper.clone();
        assert!(
            matches!(agent_for(id).parse_input(&raw).event,HookEvent::PostToolUse{tool_response,..} if tool_response == wrapper)
        );
        for pointer in [
            "/sessionID",
            "/cwd",
            "/mcpToolName",
            "/content/0/details/metadata/sessionId",
            "/content/0/meta/directory",
            "/metadata/details/mcpToolName",
            "/content/0/serverName",
        ] {
            let mut response = wrapper.clone();
            let mut part = &mut response;
            for field in pointer[1..].split('/') {
                part = if field == "0" {
                    &mut part[0]
                } else {
                    &mut part[field]
                };
            }
            *part = json!("foreign");
            raw["tool_response"] = response;
            assert!(
                matches!(agent_for(id).parse_input(&raw).event,HookEvent::PostToolUse{tool_response,..} if tool_response.is_null()),
                "{id:?}: {pointer}"
            );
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
            ("serverName", json!("wrong")),
            ("details", json!({"serverName":"other"})),
            ("details", json!({"mcpToolName":"history"})),
            ("details", json!({"isError":true})),
            ("details", json!({"sessionID":"other"})),
            ("metadata", json!({"cwd":"/other"})),
            ("details", json!(false)),
            ("meta", json!("malformed")),
            ("complete", json!("true")),
            ("structuredContent", json!({"choice_key":"different"})),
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
