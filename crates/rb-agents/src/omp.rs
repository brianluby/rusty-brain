//! Oh My Pi extension adapter.
//!
//! The installed native OMP extension serializes its lifecycle events into a
//! small JSON envelope and invokes `rusty-brain-hooks --agent omp`. This adapter
//! maps that envelope to the canonical hook model and returns the recall text in
//! an extension-consumable shape. It is deliberately not coupled to OMP's
//! internal TypeScript types, which keeps the Rust hook process portable and
//! fail-open.

use serde_json::{json, Value};

use crate::cli::{AgentCli, AgentId};
use crate::event::{HookContext, HookEvent, HookResult};

/// OMP extension JSON adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct OmpCli;

/// Maximum inline shutdown transcript size, measured in UTF-8 bytes.
const MAX_TRANSCRIPT_BYTES: usize = 256 * 1024;

fn opt_str(raw: &Value, key: &str) -> Option<String> {
    raw.get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn value_or_null(raw: &Value, key: &str) -> Value {
    raw.get(key).cloned().unwrap_or(Value::Null)
}

impl AgentCli for OmpCli {
    fn id(&self) -> AgentId {
        AgentId::Omp
    }

    fn binary_name(&self) -> &'static str {
        "omp"
    }

    fn parse_input(&self, raw: &Value) -> HookContext {
        let Some((cwd, session_id)) = crate::event::project_binding(raw, self.id()) else {
            return crate::event::unbound();
        };
        let event = match raw.get("type").and_then(Value::as_str) {
            Some("session_start") => HookEvent::SessionStart {
                source: opt_str(raw, "source"),
            },
            Some("before_agent_start") => HookEvent::BeforeAgentStart {
                prompt: opt_str(raw, "prompt"),
                startup: raw.get("startup").and_then(Value::as_bool).unwrap_or(false),
            },
            Some("tool_result") => HookEvent::PostToolUse {
                tool_call_id: crate::event::call_id(raw, "tool_call_id"),
                tool_name: opt_str(raw, "tool_name").unwrap_or_default(),
                tool_input: value_or_null(raw, "tool_input"),
                // Only explicit native success can supply a complete lookup.
                // Other observations retain bounded status/error fields only.
                tool_response: match raw.get("tool_response") {
                    Some(v)
                        if v["content"]
                            .as_array()
                            .is_some_and(|blocks| !blocks.is_empty())
                            && v["is_error"] == false
                            && raw["tool_name"]
                                .as_str()
                                .is_some_and(|name| crate::event::admitted_lookup(raw, name))
                            && crate::event::valid_lookup_result(v)
                            && raw["tool_input"].as_object().is_some_and(|o| o.is_empty()) =>
                    {
                        v.clone()
                    }
                    Some(v)
                        if v.is_object()
                            && !v["content"].is_array()
                            && [
                                "results",
                                "memory",
                                "holder",
                                "stable",
                                "structuredContent",
                                "important",
                                "recent",
                                "text",
                            ]
                            .iter()
                            .all(|key| v.get(key).is_none()) =>
                    {
                        v.clone()
                    }
                    _ => Value::Null,
                },
            },
            Some("session_shutdown") => HookEvent::SessionEnd {
                reason: opt_str(raw, "reason"),
            },
            Some("session_checkpoint") => HookEvent::SessionCheckpoint {
                reason: opt_str(raw, "reason"),
            },
            Some("pre_compact") => HookEvent::PreCompact {
                custom_instructions: opt_str(raw, "custom_instructions"),
            },
            Some(other) => HookEvent::Other(other.to_string()),
            None => HookEvent::Other(String::new()),
        };
        // Reject oversized payloads before cloning; only capture boundaries may
        // carry inline prose. The runtime applies the same byte cap.
        let transcript_jsonl = if matches!(
            &event,
            HookEvent::SessionEnd { .. }
                | HookEvent::SessionCheckpoint { .. }
                | HookEvent::PreCompact { .. }
        ) {
            raw.get("transcript_jsonl")
                .and_then(Value::as_str)
                .map(|text| {
                    if text.len() <= MAX_TRANSCRIPT_BYTES { text.to_string() }
                    else { json!({"capture_window": {
                        "incomplete": true, "adapter": "omp", "byte_cap": MAX_TRANSCRIPT_BYTES,
                        "rejected_bytes": text.len(), "window": "oversized inline transcript rejected"
                    }}).to_string() }
                })
        } else {
            None
        };

        HookContext {
            event,
            cwd,
            session_id: Some(session_id),
            transcript_path: None,
            transcript_jsonl,
        }
    }

    fn render_output(&self, result: &HookResult) -> Value {
        let mut out = json!({ "continue": result.continue_execution });
        out["prepared"] = json!(result.injection_event == crate::InjectionEvent::BeforeAgentStart);
        if let Some(message) = &result.system_message {
            out["message"] = Value::String(message.clone());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use std::path::PathBuf;

    #[test]
    fn identity_and_binary_name() {
        let cli = OmpCli;
        assert_eq!(cli.id(), AgentId::Omp);
        assert_eq!(cli.binary_name(), "omp");
    }

    #[test]
    fn parses_extension_lifecycle_envelope() {
        let cli = OmpCli;
        let session = cli.parse_input(&serde_json::json!({
            "type": "session_start",
            "cwd": "/work/project",
            "session_id": "omp-session",
            "source": "startup"
        }));
        assert_eq!(session.cwd, PathBuf::from("/work/project"));
        assert_eq!(session.session_id.as_deref(), Some("omp-session"));
        assert_eq!(
            session.event,
            HookEvent::SessionStart {
                source: Some("startup".to_string())
            }
        );

        let prompt = cli.parse_input(&serde_json::json!({
            "type": "before_agent_start", "session_id":"s", "cwd":"/p",
            "prompt": "Use the project convention"
        }));
        assert_eq!(
            prompt.event,
            HookEvent::BeforeAgentStart {
                prompt: Some("Use the project convention".to_string()),
                startup: false,
            }
        );

        let tool = cli.parse_input(&serde_json::json!({
            "type": "tool_result",
            "session_id":"s", "cwd":"/p",
            "tool_name": "write",
            "tool_input": {"file_path": "src/lib.rs"},
            "tool_response": {"ok": true}
        }));
        assert_eq!(
            tool.event,
            HookEvent::PostToolUse {
                tool_call_id: None,
                tool_name: "write".to_string(),
                tool_input: serde_json::json!({"file_path": "src/lib.rs"}),
                tool_response: serde_json::json!({"ok": true}),
            }
        );
    }

    #[test]
    fn omp_unknown_success_and_non_block_results_cannot_be_read() {
        let block = json!({"type":"text","text":"{\"memory\":null}"});
        for response in [
            json!({"content":[block]}),
            block.clone(),
            json!({"memory":null}),
            json!({"is_error":false,"content":[block]}),
        ] {
            let tool = OmpCli.parse_input(&json!({"type":"tool_result","session_id":"s","cwd":"/p","tool_name":"rusty_brain.get","tool_call_id":"call.1","tool_input":{},"tool_response":response}));
            if let HookEvent::PostToolUse {
                tool_response,
                tool_call_id,
                ..
            } = tool.event
            {
                assert_eq!(tool_call_id.as_deref(), Some("call.1"));
                if response["is_error"] == false {
                    assert_eq!(tool_response, response);
                } else {
                    assert!(tool_response.is_null());
                }
            } else {
                panic!("missing callback");
            }
        }
    }

    #[test]
    fn decision_lookup_requires_explicit_native_success_and_empty_arguments() {
        let current: Value = serde_json::from_str(include_str!(
            "../../rb-hooks/tests/fixtures/decision-get-v1.json"
        ))
        .unwrap();
        let response = json!({"is_error":false,"content":[{"type":"text","text":current.to_string()}],"structuredContent":current});
        for (input, result) in [
            (json!({}), current.clone()),
            (
                json!({"choice_key":"database/production"}),
                response.clone(),
            ),
            (json!({}), json!({"content":response["content"]})),
            (
                json!({}),
                json!({"is_error":false,"content":[],"structuredContent":current}),
            ),
        ] {
            let event = OmpCli.parse_input(&json!({"type":"tool_result","session_id":"s","cwd":"/p","tool_name":"mcp__rusty_brain_decision_get","tool_input":input,"tool_response":result})).event;
            assert!(matches!(
                event,
                HookEvent::PostToolUse {
                    tool_response: Value::Null,
                    ..
                }
            ));
        }
    }

    #[test]
    fn inline_transcript_is_capture_only_and_bounded_in_bytes() {
        let line = r#"{"message":{"role":"user","content":"Remember the café goal"}}"#;
        let at_limit = format!("{}{line}", " ".repeat(MAX_TRANSCRIPT_BYTES - line.len()));
        let shutdown = OmpCli.parse_input(&json!({
            "type": "session_shutdown", "session_id":"s", "cwd":"/p",
            "transcript_jsonl": at_limit,
        }));
        assert!(matches!(shutdown.event, HookEvent::SessionEnd { .. }));
        assert_eq!(
            shutdown.transcript_jsonl.as_deref(),
            Some(at_limit.as_str())
        );
        let checkpoint = OmpCli.parse_input(&json!({
            "type": "session_checkpoint",
            "session_id":"s", "cwd":"/p",
            "transcript_jsonl": line,
        }));
        assert!(matches!(
            checkpoint.event,
            HookEvent::SessionCheckpoint { .. }
        ));
        assert_eq!(checkpoint.transcript_jsonl.as_deref(), Some(line));

        // One more byte exceeds the cap even though its character count fits.
        let oversized = OmpCli.parse_input(&json!({
            "type": "session_shutdown", "session_id":"s", "cwd":"/p",
            "transcript_jsonl": format!("{at_limit}\n"),
        }));
        assert!(oversized
            .transcript_jsonl
            .as_deref()
            .unwrap()
            .contains("oversized inline transcript rejected"));
        assert!(matches!(oversized.event, HookEvent::SessionEnd { .. }));

        let prompt = OmpCli.parse_input(&json!({
            "type": "before_agent_start", "session_id":"s", "cwd":"/p",
            "transcript_jsonl": line,
        }));
        assert!(prompt.transcript_jsonl.is_none());
    }

    #[test]
    fn renders_recall_as_extension_message() {
        let output = OmpCli.render_output(&HookResult {
            system_message: Some("recalled memory".to_string()),
            continue_execution: true,
            ..HookResult::default()
        });
        assert_eq!(output["continue"], serde_json::json!(true));
        assert_eq!(output["message"], serde_json::json!("recalled memory"));
    }

    #[test]
    fn supported_preparation_preserves_startup_and_successful_empty_status() {
        let context = OmpCli.parse_input(&json!({
            "type": "before_agent_start", "session_id":"s", "cwd":"/p", "startup": true, "prompt": "matching evidence",
        }));
        assert_eq!(
            context.event,
            HookEvent::BeforeAgentStart {
                startup: true,
                prompt: Some("matching evidence".into()),
            }
        );
        assert_eq!(
            OmpCli.render_output(&HookResult::default())["prepared"],
            false
        );
        let empty = OmpCli.render_output(&HookResult {
            injection_event: crate::InjectionEvent::BeforeAgentStart,
            ..HookResult::default()
        });
        assert_eq!(empty["prepared"], true);
        assert!(empty.get("message").is_none());
    }

    #[test]
    fn malformed_envelope_fails_open_to_other() {
        let cli = OmpCli;
        let context =
            cli.parse_input(&serde_json::json!({"type": "unknown", "session_id":"s", "cwd":"/p"}));
        assert_eq!(context.cwd, PathBuf::from("/p"));
        assert_eq!(context.event, HookEvent::Other("unknown".to_string()));
    }
}
