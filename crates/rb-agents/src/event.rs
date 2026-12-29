//! Canonical, CLI-agnostic hook event model. Every `AgentCli` parses its own
//! wire JSON into a [`HookContext`] carrying one [`HookEvent`]; the runtime
//! dispatches on the event and produces a [`HookResult`] which the same
//! `AgentCli` renders back to CLI-specific stdout JSON.

use std::path::PathBuf;

use serde_json::Value;

use crate::cli::AgentId;

/// Only a host envelope can bind a session. Alternate spellings are vetoes,
/// not a source of fallback identity (except OpenCode's two wire formats).
pub(crate) fn project_binding(raw: &Value, agent: AgentId) -> Option<(PathBuf, String)> {
    let open = agent == AgentId::OpenCode;
    let cwd = if open {
        raw.get("directory").or_else(|| raw.get("cwd"))
    } else {
        raw.get("cwd")
    }?
    .as_str()?;
    let session = if open {
        raw.get("sessionID").or_else(|| raw.get("session_id"))
    } else {
        raw.get("session_id")
    }?
    .as_str()?;
    let agrees = |part: &Value| part.is_object() && owned_by(part, session, cwd);
    if !std::path::Path::new(cwd).is_absolute()
        || cwd.contains('\0')
        || session.is_empty()
        || session.trim() != session
        || session.chars().any(char::is_control)
        || !agrees(raw)
    {
        return None;
    }
    if open {
        if let Some(properties) = raw.get("properties") {
            if !agrees(properties)
                || properties.get("info").is_some_and(|info| {
                    !agrees(info) || info.get("id").is_some_and(|id| id != session)
                })
            {
                return None;
            }
        }
    }
    Some((cwd.into(), session.to_owned()))
}

fn owned_by(part: &Value, session: &str, cwd: &str) -> bool {
    ["session_id", "sessionId", "sessionID"]
        .iter()
        .all(|key| part.get(key).is_none_or(|v| v == session))
        && ["cwd", "directory"]
            .iter()
            .all(|key| part.get(key).is_none_or(|v| v == cwd))
        && [
            "agent_id",
            "agentId",
            "parentID",
            "parentId",
            "parentSessionId",
            "parent_session_id",
        ]
        .iter()
        .all(|key| part[*key].is_null())
        && ["isSidechain", "is_sidechain", "delegated"]
            .iter()
            .all(|key| part.get(key).is_none_or(|v| v == false))
        && part["forkTrigger"] != "task"
}

pub(crate) fn unbound() -> HookContext {
    HookContext {
        event: HookEvent::Other(String::new()),
        cwd: PathBuf::new(),
        session_id: None,
        transcript_path: None,
        transcript_jsonl: None,
    }
}

pub(crate) fn is_lookup(name: &str) -> bool {
    rusty_brain_operation(&name.to_ascii_lowercase())
        .and_then(memory_read_tool)
        .is_some()
}

/// Validate metadata that would disappear when the tool response is projected.
pub(crate) fn admitted_lookup(raw: &Value, name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some(operation) = rusty_brain_operation(&lower) else {
        return false;
    };
    let (Some(session), Some(cwd)) = (raw["session_id"].as_str(), raw["cwd"].as_str()) else {
        return false;
    };
    fn agrees(part: &Value, session: &str, cwd: &str, operation: &str, depth: usize) -> bool {
        if depth > 6 {
            return false;
        }
        if let Some(blocks) = part.as_array() {
            return blocks
                .iter()
                .all(|block| agrees(block, session, cwd, operation, depth + 1));
        }
        // Only traverse result wrappers. A returned memory's session_id is
        // provenance of the writer, not the session performing this lookup.
        ["mcpToolName", "mcp_tool_name"]
            .iter()
            .all(|key| part.get(key).is_none_or(|v| v == operation))
            && owned_by(part, session, cwd)
            && ["details", "metadata", "meta"].iter().all(|key| {
                part.get(key).is_none_or(|meta| {
                    ["structuredContent", "content", "rawContent", "text"]
                        .iter()
                        .all(|key| meta.get(key).is_none())
                        && agrees(meta, session, cwd, operation, depth + 1)
                })
            })
            && ["content", "structuredContent", "results"]
                .iter()
                .all(|key| {
                    part.get(key)
                        .is_none_or(|view| agrees(view, session, cwd, operation, depth + 1))
                })
            && (part.get("holder").is_some() || valid_lookup_result(part))
    }
    ["structuredContent", "content", "rawContent", "text"]
        .iter()
        .all(|key| raw.get(key).is_none())
        && valid_lookup_result(raw)
        && agrees(raw, session, cwd, operation, 0)
        && agrees(&raw["tool_response"], session, cwd, operation, 0)
}

pub(crate) fn call_id(raw: &serde_json::Value, key: &str) -> Option<String> {
    raw.get(key)?
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        })
        .map(str::to_owned)
}

/// Split a lowercased host tool name at the server boundary, not at the last
/// underscore: both the server name and the operation can contain underscores.
pub fn rusty_brain_operation(name: &str) -> Option<&str> {
    if let Some(rest) = name.strip_prefix("mcp__") {
        if let Some((server, op)) = rest.split_once("__") {
            let server = server.strip_prefix("plugin_tools_").unwrap_or(server);
            return matches!(server, "rusty-brain" | "rusty_brain" | "rustybrain").then_some(op);
        }
        return rest.strip_prefix("rusty_brain_");
    }
    ["rusty-brain", "rusty_brain", "rustybrain"]
        .into_iter()
        .find_map(|server| name.strip_prefix(server)?.strip_prefix(['.', ':', '_']))
}

/// Lookup operations that can contribute memory IDs to the session read set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryReadTool {
    Recall,
    Get,
    Context,
    DecisionGet,
}

/// Classify the operation returned by [`rusty_brain_operation`].
pub fn memory_read_tool(operation: &str) -> Option<MemoryReadTool> {
    match operation {
        "decision_get" => Some(MemoryReadTool::DecisionGet),
        "recall" => Some(MemoryReadTool::Recall),
        "get" => Some(MemoryReadTool::Get),
        "context" => Some(MemoryReadTool::Context),
        _ => None,
    }
}

/// A failure or clipping signal at any layer vetoes lookup attribution.
pub fn valid_lookup_result(value: &serde_json::Value) -> bool {
    ["is_error", "isError", "truncated", "isTruncated", "is_truncated", "partial"]
        .iter().all(|key| value.get(key).is_none_or(|flag| flag == false))
        && ["success", "complete", "content_complete"]
            .iter().all(|key| value.get(key).is_none_or(|flag| flag == true))
        && ["exitCode", "exit_code"]
            .iter().all(|key| value.get(key).is_none_or(|code| code == 0))
        && ["error", "abstained", "truncation"]
            .iter().all(|key| value.get(key).is_none_or(Value::is_null))
        && ["serverName", "server_name", "server"].iter().all(|key| {
            value.get(key).is_none_or(|v|v.as_str().is_some_and(|s| {
                ["rusty-brain","rusty_brain","rustybrain"].iter().any(|id|s.eq_ignore_ascii_case(id))
            }))
        })
        && ["details", "metadata", "meta"].iter().all(|key| {
            value.get(key).is_none_or(|v|v.is_object() && valid_lookup_result(v))
        })
        // A wrapper cannot also claim to be a current decision projection.
        && ["holder", "choice_key", "reason", "status"].iter().all(|key| value.get(key).is_none())
}

/// A captured hook event, normalized across every supported CLI. Unknown or
/// unparseable events MUST map to [`HookEvent::Other`] (never an error/panic).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookEvent {
    /// A new agent session began. `source` is the CLI's trigger label, if any
    /// (e.g. Claude Code `"startup"`).
    SessionStart { source: Option<String> },
    /// A tool finished running. Carries the tool name and the raw input/response
    /// JSON so the runtime can decide whether to capture an observation.
    PostToolUse {
        /// The host's call handle, never a message or returned memory ID.
        tool_call_id: Option<String>,
        tool_name: String,
        tool_input: serde_json::Value,
        tool_response: serde_json::Value,
    },
    /// The assistant turn is stopping. Carries the last assistant message, if
    /// any, and whether this Stop was itself caused by a Stop hook forcing
    /// continuation (Claude Code `stop_hook_active` — real payloads carry it;
    /// W3.1's retained Stop logic must check it to avoid re-capture loops).
    /// CLIs without an equivalent field parse it as `false`.
    Stop {
        last_assistant_message: Option<String>,
        stop_hook_active: bool,
    },
    /// A best-available adapter-specific boundary for CLIs that do not expose a
    /// verified session terminus. The runtime folds scratch into a live summary
    /// here without clearing scratch, so later checkpoints supersede the prior
    /// summary while preserving early observations. This is deliberately
    /// distinct from [`SessionEnd`].
    ///
    /// Supersede only chains across checkpoints that STORE successfully: a
    /// degraded checkpoint (no daemon, or a store error) leaves both the scratch
    /// and the prior-summary id untouched, so the next successful checkpoint
    /// stores fresh. Repeated degraded checkpoints therefore never accumulate
    /// un-superseded live memories — they store nothing at all.
    SessionCheckpoint { reason: Option<String> },
    /// The agent SESSION is ending (distinct from a per-turn [`Stop`]). This is
    /// A shared fold stores an activity summary plus confirmed transcript facts.
    /// `reason` is the CLI's
    /// termination label when reported (Claude Code: `clear` | `logout` |
    /// `prompt_input_exit` | `other`). CLIs without a session-end event never
    /// produce this variant.
    SessionEnd { reason: Option<String> },
    /// The context is about to be compacted. Carries any custom instructions.
    PreCompact { custom_instructions: Option<String> },
    /// The user submitted a prompt. W3.2(a)'s deterministic-recall point: the
    /// runtime recalls memories relevant to `prompt` and injects them via
    /// `additionalContext` so recall no longer depends on the model electing to
    /// call a tool. `prompt` is the raw user text (Claude Code `prompt` field);
    /// CLIs without an equivalent event never produce this variant.
    UserPromptSubmit { prompt: Option<String> },
    /// OMP's supported preparation combines optional startup and prompt recall.
    BeforeAgentStart {
        prompt: Option<String>,
        startup: bool,
    },
    /// An event we do not model (or could not parse). Carries the raw event name.
    Other(String),
}

/// Which Claude Code hook event an injected [`HookResult::system_message`]
/// belongs to. Only `SessionStart` and `UserPromptSubmit` feed
/// `additionalContext` back to the model, and Claude Code requires
/// `hookSpecificOutput.hookEventName` to name the firing event — so the capture
/// flow that produced the injection declares which one here, and the Claude Code
/// adapter stamps it. The other adapters ignore it (they render `system_message`
/// their own way). Defaults to `SessionStart` (the original injection point).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InjectionEvent {
    /// Injected at session start (the W1.3/W2.5 digest).
    #[default]
    SessionStart,
    /// Injected on a user prompt (the W3.2(a) deterministic recall).
    UserPromptSubmit,
    /// A completed OMP preparation, including a successful empty context.
    BeforeAgentStart,
}

impl InjectionEvent {
    /// The Claude Code `hookSpecificOutput.hookEventName` value for this channel.
    #[must_use]
    pub fn hook_event_name(self) -> &'static str {
        match self {
            InjectionEvent::SessionStart => "SessionStart",
            InjectionEvent::UserPromptSubmit => "UserPromptSubmit",
            InjectionEvent::BeforeAgentStart => "before_agent_start",
        }
    }
}

/// The result of handling a hook event. In P4 `continue_execution` is ALWAYS
/// `true`: handled capture failures never veto continuation (not a latency bound).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookResult {
    /// Text to surface to the agent (e.g. injected context). `None` = nothing.
    pub system_message: Option<String>,
    /// Always `true` in P4. Kept explicit so renderers emit it verbatim.
    pub continue_execution: bool,
    /// When `system_message` is injected back to the model, which hook event it
    /// belongs to — drives `hookSpecificOutput.hookEventName` in the Claude Code
    /// adapter. Irrelevant when `system_message` is `None`; defaults to
    /// `SessionStart`. Ignored by the non-Claude adapters.
    pub injection_event: InjectionEvent,
}

/// Fail-open default: a defaulted `HookResult` must not veto continuation, so
/// `continue_execution` defaults to `true` (the derived `Default` would have made
/// it `false`, contradicting the P4 fail-open contract). `injection_event` is
/// irrelevant while `system_message` is `None`.
impl Default for HookResult {
    fn default() -> Self {
        Self {
            system_message: None,
            continue_execution: true,
            injection_event: InjectionEvent::SessionStart,
        }
    }
}

/// A normalized hook invocation: the event plus the resolved cwd and session id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookContext {
    pub event: HookEvent,
    pub cwd: PathBuf,
    pub session_id: Option<String>,
    /// Path to the CLI's session transcript, when the CLI reports one. Claude
    /// Code sends `transcript_path` on EVERY hook event (verified against the
    /// recorded fixtures in `rb-hooks/tests/fixtures/claude_code/`); W3.1's
    /// PreCompact redesign reads decisions out of it. CLIs without an
    /// equivalent parse it as `None`.
    pub transcript_path: Option<PathBuf>,
    /// Bounded in-memory JSONL supplied by adapters without a transcript file.
    /// OMP supplies only user/assistant text at capture boundaries; never persist
    /// this raw text. The pipeline digests and redacts it before storing a summary.
    pub transcript_jsonl: Option<String>,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn hook_result_default_is_fail_open() {
        let r = HookResult::default();
        // Fail-open contract: a defaulted result must continue (never block).
        assert!(r.continue_execution);
        assert_eq!(r.system_message, None);
    }

    #[test]
    fn hook_context_carries_event_cwd_and_session() {
        let ctx = HookContext {
            event: HookEvent::SessionStart {
                source: Some("startup".to_string()),
            },
            cwd: PathBuf::from("/work/project"),
            session_id: Some("sess-1".to_string()),
            transcript_path: Some(PathBuf::from("/work/transcript.jsonl")),
            transcript_jsonl: None,
        };
        assert_eq!(
            ctx.event,
            HookEvent::SessionStart {
                source: Some("startup".to_string())
            }
        );
        assert_eq!(ctx.cwd, PathBuf::from("/work/project"));
        assert_eq!(ctx.session_id.as_deref(), Some("sess-1"));
        assert_eq!(
            ctx.transcript_path,
            Some(PathBuf::from("/work/transcript.jsonl"))
        );
    }

    #[test]
    fn post_tool_use_carries_tool_name_and_payloads() {
        let ev = HookEvent::PostToolUse {
            tool_call_id: None,
            tool_name: "Write".to_string(),
            tool_input: serde_json::json!({"file_path": "/tmp/x"}),
            tool_response: serde_json::json!({"success": true}),
        };
        match ev {
            HookEvent::PostToolUse {
                tool_call_id: None,
                tool_name,
                tool_input,
                tool_response,
            } => {
                assert_eq!(tool_name, "Write");
                assert_eq!(tool_input["file_path"], "/tmp/x");
                assert_eq!(tool_response["success"], true);
            }
            other => panic!("expected PostToolUse, got {other:?}"),
        }
    }

    #[test]
    fn other_event_preserves_raw_name() {
        let ev = HookEvent::Other("UserPromptSubmit".to_string());
        assert_eq!(ev, HookEvent::Other("UserPromptSubmit".to_string()));
    }

    #[test]
    fn session_checkpoint_is_distinct_from_session_end_and_stop() {
        // The three boundary variants serve different lifecycle roles (a
        // non-terminal checkpoint, a true terminus, a per-turn stop) and must
        // never compare equal — capture routes on exactly this distinction.
        let checkpoint = HookEvent::SessionCheckpoint {
            reason: Some("Stop".to_string()),
        };
        let session_end = HookEvent::SessionEnd {
            reason: Some("Stop".to_string()),
        };
        let stop = HookEvent::Stop {
            last_assistant_message: None,
            stop_hook_active: false,
        };
        assert_ne!(
            checkpoint, session_end,
            "SessionCheckpoint must be distinct from SessionEnd"
        );
        assert_ne!(
            checkpoint, stop,
            "SessionCheckpoint must be distinct from Stop"
        );
    }
}
