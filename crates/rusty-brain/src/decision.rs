//! Decision commands validate and bind local evidence before starting a daemon.
use crate::{cli::DecisionCommand, output::terminal_text};
use anyhow::{bail, ensure, Context};
use rb_config::anchor_verify::{hash_decision_anchor, project_root};
use rb_proto::{Client, Request, Response};
use rb_types::{Decision, DecisionCurrent, DecisionImpact, DecisionStatus, DecisionWrite};
use std::time::Duration;

pub(crate) async fn prepare(command: DecisionCommand) -> anyhow::Result<Decision> {
    let mut decision = match command {
        DecisionCommand::Write {
            key,
            claim,
            rationale,
            file,
            request_id,
            supersedes,
        } => {
            let cwd = std::env::current_dir().context("resolving current directory")?;
            let mut write = DecisionWrite {
                choice_key: key,
                content: claim,
                rationale,
                file,
                request_id,
                supersedes,
            }
            .parse_file()
            .map_err(safe_error)?;
            write.file = tokio::task::spawn_blocking(move || {
                let root = project_root(&cwd, Duration::from_secs(2));
                ensure!(
                    cwd.starts_with(&root),
                    "project root does not contain the current directory"
                );
                hash_decision_anchor(&root, write.file).map_err(safe_error)
            })
            .await??;
            Decision::Write(write)
        }
        DecisionCommand::Get { key } => Decision::Get { choice_key: key },
        DecisionCommand::Impact {
            source_uuid,
            after,
            limit,
        } => Decision::Impact {
            source_id: source_uuid,
            after,
            limit,
        },
    };
    decision.normalize().map_err(safe_error)?;
    Ok(decision)
}

fn safe_error(error: rb_types::Error) -> anyhow::Error {
    anyhow::anyhow!("{}", terminal_text(&error.to_string()))
}

pub(crate) async fn execute(
    client: &mut Client,
    decision: Decision,
    json: bool,
) -> anyhow::Result<()> {
    let write = matches!(decision, Decision::Write(_));
    let get = matches!(decision, Decision::Get { .. });
    let response = match client.request(Request::Decision(decision)).await {
        Ok(response) => response,
        Err(e @ rb_types::Error::InvalidArgument(_)) => return Err(safe_error(e)),
        Err(e) if write => return Err(safe_error(e)).context("decision write outcome unknown; retry the same request ID with identical arguments and evidence"),
        Err(e) => return Err(safe_error(e)).context("decision transport failed"),
    };
    match response {
        Response::Error { kind, message } => bail!("{}: {}", terminal_text(&kind), terminal_text(&message)),
        Response::Remembered { id, replay } if write => {
            if json {
                println!("{}", serde_json::json!({"id":id,"replay":replay}));
            } else if replay {
                println!("Replayed decision receipt {id}");
            } else {
                println!("Recorded decision {id}");
            }
        }
        Response::DecisionCurrent { current } if get => {
            if json {
                println!("{}", serde_json::to_value(current)?);
            } else {
                show_current(&current)?;
            }
        }
        Response::DecisionImpact { impact } if !get && !write => {
            if json {
                println!("{}", serde_json::to_value(impact)?);
            } else {
                show_impact(&impact);
            }
        }
        _ if write => bail!("unexpected response; decision write outcome unknown; retry the same request ID with identical arguments and evidence"),
        _ => bail!("unexpected decision response"),
    }
    Ok(())
}

fn show_current(current: &DecisionCurrent) -> anyhow::Result<()> {
    let key = terminal_text(&current.choice_key);
    match current.status {
        DecisionStatus::Absent => println!("{key}: absent"),
        DecisionStatus::Restricted => println!(
            "{key}: restricted ({})",
            terminal_text(current.reason.as_deref().unwrap_or("unavailable"))
        ),
        DecisionStatus::Available => {
            let h = current.holder.as_ref().context("missing decision holder")?;
            println!("{key} [{}]: {}", h.id, terminal_text(&h.content));
            println!("Rationale: {}", terminal_text(&h.context));
            if h.contested {
                println!("Warning: contested; inspect rusty-brain history {}", h.id);
            }
            if h.dependency_review {
                println!("Warning: pending dependency review");
            }
            println!(
                "Type: {:?}; confidence: {}; trust: {:?}; curated: {}",
                h.memory_type, h.confidence, h.trust_class, h.human_curated
            );
            for (label, value) in [
                ("User", &h.origin_user),
                ("Host", &h.origin_host),
                ("Agent", &h.origin_agent),
                ("Source", &h.origin_source),
                ("Session", &h.session_id),
            ] {
                if let Some(text) = value {
                    println!("{label}: {}", terminal_text(text));
                }
            }
            if let Some(channel) = &h.origin_channel {
                println!("Channel: {channel:?}");
            }
            let status = match h.source_status {
                rb_types::HistorySourceStatus::Unavailable => "unavailable",
                rb_types::HistorySourceStatus::RecordedUnverified => "recorded, unverified",
            };
            println!("Evidence: {status}");
            for anchor in &h.anchors {
                println!("  {}", terminal_text(&serde_json::to_string(anchor)?));
            }
            for observation in &h.observations {
                println!(
                    "  Recorded observation: {}",
                    terminal_text(&serde_json::to_string(observation)?)
                );
            }
        }
    }
    Ok(())
}

fn show_impact(impact: &DecisionImpact) {
    println!(
        "Pending direct dependents of {}: {} on this page",
        impact.source_id,
        impact.items.len()
    );
    for item in &impact.items {
        let label = if item.snoozed { " [snoozed]" } else { "" };
        println!("{}{label}", item.id);
        for event in &item.events {
            let marker = if event.purged { " [purged]" } else { "" };
            println!(
                "  {:?}{marker} at {} (seq {})",
                event.event, event.at, event.seq
            );
        }
    }
    if let Some(cursor) = &impact.next_after {
        println!("More dependents: --after {cursor}");
    }
}
