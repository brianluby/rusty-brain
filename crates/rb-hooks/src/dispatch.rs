//! Route a `HookContext` event to the matching capture flow. `Other` events are
//! a no-op (continue). Every flow returns `continue_execution: true`.

use rb_agents::DaemonClient;
use rb_agents::{HookContext, HookEvent, HookResult};

use crate::capture;
use crate::scratch::{self, Scratch};
use crate::transcript;

/// Dispatch one parsed hook context to its capture flow. `client` is the
/// (best-effort) daemon connection — `None` means degraded — and `scratch` is
/// the per-session capture buffer, `None` when the event carries no session id.
/// Every flow returns `continue_execution: true`.
pub async fn dispatch(
    agent: rb_agents::AgentId,
    mut client: Option<&mut DaemonClient>,
    scratch: Option<&Scratch>,
    ctx: &HookContext,
) -> HookResult {
    let digest = if matches!(
        &ctx.event,
        HookEvent::PreCompact { .. }
            | HookEvent::SessionEnd { .. }
            | HookEvent::SessionCheckpoint { .. }
    ) {
        let inline = ctx.transcript_jsonl.clone();
        let path = ctx.transcript_path.clone();
        let session = ctx.session_id.clone();
        tokio::task::spawn_blocking(move || {
            let session = session.as_deref().filter(|id| !id.trim().is_empty())?;
            inline
                .as_deref()
                .map(|jsonl| transcript::inline_digest(jsonl, agent, session))
                .or_else(|| {
                    path.as_deref()
                        .map(|path| transcript::file_digest(path, agent, session))
                })
        })
        .await
        .unwrap_or_else(|_| Some(transcript::unavailable(agent)))
    } else {
        None
    };
    match &ctx.event {
        HookEvent::SessionStart { source } => {
            // Opportunistic hygiene: reclaim scratch files from abandoned /
            // crashed sessions whose SessionEnd never fired (cheap; once per
            // session, off the daemon path).
            let _ = tokio::task::spawn_blocking(scratch::prune_stale).await;
            // W3.3: the injection is source-aware (startup vs resume vs compact).
            capture::session_start_in(client.take(), scratch, source.as_deref(), Some(&ctx.cwd))
                .await
        }
        HookEvent::BeforeAgentStart { prompt, startup } => {
            if *startup {
                let _ = tokio::task::spawn_blocking(scratch::prune_stale).await;
            }
            capture::before_agent_start_in(
                client.take(),
                scratch,
                prompt.as_deref(),
                *startup,
                Some(&ctx.cwd),
            )
            .await
        }
        HookEvent::PostToolUse {
            tool_call_id,
            tool_name,
            tool_input,
            tool_response,
        } => {
            capture::post_tool_use(
                scratch,
                tool_call_id.as_deref(),
                tool_name,
                tool_input,
                tool_response,
            )
            .await
        }
        // W3.1: a per-turn Stop stores nothing; the session fold is at SessionEnd.
        HookEvent::Stop {
            stop_hook_active, ..
        } => capture::stop(*stop_hook_active),
        HookEvent::SessionCheckpoint { .. } => {
            capture::session_checkpoint(client.take(), scratch, &ctx.cwd, digest).await
        }
        HookEvent::SessionEnd { .. } => {
            capture::session_end(client.take(), scratch, &ctx.cwd, digest).await
        }
        HookEvent::PreCompact {
            custom_instructions,
        } => {
            capture::pre_compact(
                client.take(),
                scratch,
                &ctx.cwd,
                digest,
                custom_instructions.as_deref(),
            )
            .await
        }
        // W3.2(a): recall memories relevant to the user's prompt and inject them
        // as additionalContext (read-only; deterministic — no model election).
        HookEvent::UserPromptSubmit { prompt } => {
            capture::user_prompt_submit_in(
                client.take(),
                scratch,
                prompt.as_deref(),
                Some(&ctx.cwd),
            )
            .await
        }
        HookEvent::Other(_) => HookResult::default(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use rb_agents::{HookContext, HookEvent};
    use std::path::PathBuf;

    fn ctx(event: HookEvent) -> HookContext {
        HookContext {
            event,
            cwd: PathBuf::from("/tmp"),
            session_id: Some("s1".to_string()),
            transcript_path: None,
            transcript_jsonl: None,
        }
    }

    #[tokio::test]
    async fn other_event_is_noop_continue() {
        let result = dispatch(
            rb_agents::AgentId::ClaudeCode,
            None,
            None,
            &ctx(HookEvent::Other("Notification".into())),
        )
        .await;
        assert!(result.continue_execution);
        assert!(result.system_message.is_none());
    }

    #[tokio::test]
    async fn post_tool_use_event_appends_to_scratch_and_writes_no_memory() {
        let tmp = tempfile::tempdir().unwrap();
        let scratch = Scratch::at(tmp.path().join("scratch.json"));
        let event = HookEvent::PostToolUse {
            tool_call_id: Some("call-1".into()),
            tool_name: "Edit".to_string(),
            tool_input: serde_json::json!({"file_path": "/src/main.rs"}),
            tool_response: serde_json::json!("ok"),
        };
        // No client passed: PostToolUse never needs the daemon (zero memories).
        let result = dispatch(
            rb_agents::AgentId::ClaudeCode,
            None,
            Some(&scratch),
            &ctx(event),
        )
        .await;
        assert!(result.continue_execution);
        // Routed to post_tool_use: the file landed in the scratch (not a memory).
        assert_eq!(scratch.read().files, vec!["/src/main.rs"]);
        assert!(scratch.read().outcomes[0].contains("[call=call-1]"));
    }

    #[tokio::test]
    async fn stop_event_continues_and_stores_nothing() {
        let event = HookEvent::Stop {
            last_assistant_message: Some("done".to_string()),
            stop_hook_active: false,
        };
        let result = dispatch(rb_agents::AgentId::ClaudeCode, None, None, &ctx(event)).await;
        assert!(result.continue_execution);
    }

    #[tokio::test]
    async fn session_end_event_routes_and_preserves_scratch_when_degraded() {
        let tmp = tempfile::tempdir().unwrap();
        let scratch = Scratch::at(tmp.path().join("scratch.json"));
        scratch.append(scratch::Kind::File, "src/lib.rs");
        // No client (degraded): session_end folds but cannot store, so it
        // PRESERVES the buffer for a retry/resume rather than losing the turn.
        let result = dispatch(
            rb_agents::AgentId::ClaudeCode,
            None,
            Some(&scratch),
            &ctx(HookEvent::SessionEnd { reason: None }),
        )
        .await;
        assert!(result.continue_execution);
        assert_eq!(
            scratch.read().files,
            vec!["src/lib.rs"],
            "a degraded SessionEnd preserves the scratch"
        );
    }

    #[tokio::test]
    async fn session_checkpoint_event_routes_and_preserves_scratch_when_degraded() {
        let tmp = tempfile::tempdir().unwrap();
        let scratch = Scratch::at(tmp.path().join("scratch.json"));
        scratch.append(scratch::Kind::File, "src/lib.rs");
        let result = dispatch(
            rb_agents::AgentId::ClaudeCode,
            None,
            Some(&scratch),
            &ctx(HookEvent::SessionCheckpoint {
                reason: Some("Stop".to_string()),
            }),
        )
        .await;
        assert!(result.continue_execution);
        assert_eq!(
            scratch.read().files,
            vec!["src/lib.rs"],
            "a degraded checkpoint preserves the scratch"
        );
    }
}
