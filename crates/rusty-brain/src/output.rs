//! Pure rendering of results to human text or JSON (stdout).

use crate::import::{BatchInfo, ImportCounts, ImportItem, UndoCounts};
use rb_redact::redact;
use rb_types::{MemoryNote, SearchResult};

/// Human-readable, reason-specific phrasing for an abstention (Vikunja #62,
/// PR #89 review): the message must MATCH its code — `DegradedBackend` is a
/// retrieval outage (says nothing about stored memories), never a blanket
/// "trust gate" claim; only `BelowThreshold` is the calibrated gate refusing
/// to serve a weak match.
fn abstain_explanation(reason: &rb_types::AbstainReason) -> &'static str {
    match reason {
        rb_types::AbstainReason::NoCandidates => "the corpus has no candidate for this query",
        rb_types::AbstainReason::BelowThreshold => {
            "no memory clears the calibrated abstention bar for this query"
        }
        rb_types::AbstainReason::FilterExcluded => {
            "every candidate was excluded by the active filters; the query may be answerable unfiltered"
        }
        rb_types::AbstainReason::DegradedBackend => {
            "retrieval was degraded (a channel failed or timed out); this says nothing about stored memories — retry before concluding"
        }
    }
}

/// Render a recall that ABSTAINED (Vikunja #62): no results were served and
/// `reason` says why. JSON: `{"abstained":"<code>","results":[]}` —
/// machine-distinguishable from an honestly-empty result set. Human: the
/// refusal with reason-specific wording, never filler content.
pub fn render_recall_abstained(reason: &rb_types::AbstainReason, json: bool) -> String {
    if json {
        return serde_json::json!({
            "abstained": reason.as_str(),
            "results": [],
        })
        .to_string();
    }
    format!(
        "Recall abstained ({}) — {}.",
        reason.as_str(),
        abstain_explanation(reason)
    )
}

/// Render recall hits. JSON: the raw `Vec<SearchResult>`. Human: one line per hit.
pub fn render_recall(results: &[SearchResult], json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(results).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render recall JSON");
            "[]".to_string()
        });
    }
    if results.is_empty() {
        // W1.3 empty state: recall may legitimately return nothing (score
        // floor / empty corpus); mirror the rb-mcp hint wording.
        return "No stored memories match.".to_string();
    }
    let mut out = String::new();
    for r in results {
        let summary = if r.memory.summary.is_empty() {
            r.memory.content.as_str()
        } else {
            r.memory.summary.as_str()
        };
        // Surface the contested flag (Feature C) inline for the human reader.
        let contested = if r.memory.contested {
            " [contested]"
        } else {
            ""
        };
        // State-bound staleness (Vikunja #63, PR #89 review): a commit-
        // anchored memory whose repo moved past its anchor is visibly STALE,
        // never silently served as current. Fixed marker text.
        let stale = if r.stale { " [stale]" } else { "" };
        let dependency = if r.dependency_review {
            " [dependency-review]"
        } else {
            ""
        };
        out.push_str(&format!(
            "[{:.2}] {} ({}){}{}{}{} {}\n",
            r.score,
            r.memory.id,
            r.memory.memory_type.as_str(),
            contested,
            stale,
            dependency,
            choice_label(&r.memory),
            summary
        ));
    }
    out.trim_end().to_string()
}

fn choice_label(note: &MemoryNote) -> String {
    let Some(key) = &note.choice_key else {
        return String::new();
    };
    let status = if note.archived_at.is_some() {
        " [archived]"
    } else if note.superseded_by.is_some() {
        " [superseded]"
    } else {
        ""
    };
    format!(" [choice: {key}]{status}")
}

/// Comma-joined anchor labels (`file:src/a.rs:3-9, commit:abc123`) — the one
/// formatting shared by every human surface that lists anchors.
fn anchor_labels(n: &MemoryNote) -> String {
    let labels: Vec<String> = n.anchors.iter().map(ToString::to_string).collect();
    labels.join(", ")
}

/// Compact one-line anchor suffix for human renderings (typed code anchors,
/// ANC-4: `graph <id>` and friends list anchors): ` [anchors: file:src/a.rs,
/// commit:abc123]`, or empty when the note has none.
fn anchors_suffix(n: &MemoryNote) -> String {
    if n.anchors.is_empty() {
        return String::new();
    }
    format!(" [anchors: {}]", anchor_labels(n))
}

/// Render one page of a recording-time point-in-time list (Vikunja #102).
/// JSON: the as-of envelope (`temporal_basis`, `precision`, `metadata`,
/// `truncated`, `next_after`, `notes`) with the rows under `memories`.
/// Human: a header stating the basis and limits, then the rows oldest first.
pub fn render_as_of_list(notes: &[MemoryNote], page: &rb_types::AsOfPage, json: bool) -> String {
    if json {
        let mut value = serde_json::to_value(page).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render as-of JSON");
            serde_json::json!({})
        });
        if let Some(map) = value.as_object_mut() {
            map.insert(
                "memories".to_string(),
                serde_json::to_value(notes).unwrap_or_default(),
            );
        }
        return serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string());
    }
    let mut out = format!(
        "As recorded at {} (temporal basis: recorded; precision: second)\n",
        page.as_of
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    );
    for note in &page.notes {
        out.push_str(&format!("  note: {note}\n"));
    }
    out.push_str(&render_notes(notes, false));
    if let Some(cursor) = page.next_after.as_ref().filter(|_| page.truncated) {
        out.push_str(&format!(
            "\n(truncated: more memories match; continue with --after {})",
            cursor.to_token()
        ));
    }
    out
}

fn origin_label(n: &MemoryNote) -> &'static str {
    if n.legacy_unknown {
        " [quarantined] [legacy unknown origin]"
    } else if n.is_quarantined() {
        " [quarantined]"
    } else if n.origin_channel.is_none() && n.origin_source.is_none() {
        " [unverified origin]"
    } else {
        ""
    }
}

/// Render a list of notes (used by `list` and `graph`).
pub fn render_notes(notes: &[MemoryNote], json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(notes).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render notes JSON");
            "[]".to_string()
        });
    }
    if notes.is_empty() {
        return "No memories.".to_string();
    }
    let mut out = String::new();
    for n in notes {
        let summary = if n.summary.is_empty() {
            n.content.as_str()
        } else {
            n.summary.as_str()
        };
        // Surface the contested flag (Feature C) inline for the human reader.
        let contested = if n.contested { " [contested]" } else { "" };
        out.push_str(&format!(
            "{} (imp {}, {}){}{}{} {}{}\n",
            n.id,
            n.importance,
            n.memory_type.as_str(),
            contested,
            origin_label(n),
            choice_label(n),
            summary,
            anchors_suffix(n)
        ));
    }
    out.trim_end().to_string()
}

pub fn render_choice_conflicts(
    project: &[MemoryNote],
    global: &[MemoryNote],
    json: bool,
) -> anyhow::Result<String> {
    // Full notes may carry outgoing edges into other projects. Only expose holder fields.
    #[derive(serde::Serialize)]
    struct Holder<'a> {
        id: &'a rb_types::MemoryId,
        content: &'a str,
        choice_key: &'a str,
        namespace: &'a rb_types::Namespace,
        origin_channel: Option<rb_types::WriteChannel>,
        legacy_unknown: bool,
        quarantined: bool,
        #[serde(skip)]
        label: &'static str,
    }
    fn holder<'a>(note: &'a MemoryNote, choice_key: &'a str) -> Holder<'a> {
        Holder {
            id: &note.id,
            content: &note.content,
            choice_key,
            namespace: &note.namespace,
            origin_channel: note.origin_channel,
            legacy_unknown: note.legacy_unknown,
            quarantined: note.is_quarantined(),
            label: origin_label(note),
        }
    }
    #[derive(serde::Serialize)]
    struct Conflict<'a> {
        choice_key: &'a str,
        project: Holder<'a>,
        global: Holder<'a>,
    }
    let by_key: std::collections::HashMap<_, _> = global
        .iter()
        .filter_map(|n| Some((n.choice_key.as_deref()?, n)))
        .collect();
    let conflicts: Vec<_> = project
        .iter()
        .filter_map(|project| {
            let choice_key = project.choice_key.as_deref()?;
            let global = *by_key.get(choice_key)?;
            (project.content != global.content).then(|| Conflict {
                choice_key,
                project: holder(project, choice_key),
                global: holder(global, choice_key),
            })
        })
        .collect();
    if json {
        return Ok(serde_json::to_string_pretty(&conflicts)?);
    }
    if conflicts.is_empty() {
        return Ok("No conflicting choices.".into());
    }
    let mut out = String::new();
    for c in conflicts {
        out.push_str(&format!(
            "{}\n  project {}{}: {}\n  global  {}{}: {}\n",
            c.choice_key,
            c.project.id,
            c.project.label,
            terminal_text(c.project.content),
            c.global.id,
            c.global.label,
            terminal_text(c.global.content)
        ));
    }
    Ok(out.trim_end().to_string())
}

/// Render a single fetched memory (or a not-found message).
pub fn render_get(memory: &Option<MemoryNote>, json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(memory).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render memory JSON");
            "null".to_string()
        });
    }
    match memory {
        Some(n) => {
            // Surface the contested flag (Feature C) on the get read path too, so
            // every human surface (recall/list/context/get) marks a contradicted note.
            let contested = if n.contested { " [contested]" } else { "" };
            let anchors = if n.anchors.is_empty() {
                String::new()
            } else {
                format!("\nanchors: {}", anchor_labels(n))
            };
            format!(
                "{}{}{}{}\nnamespace: {}\ntype: {}\nimportance: {}{}\n\n{}",
                n.id,
                contested,
                origin_label(n),
                choice_label(n),
                n.namespace.as_db_string(),
                n.memory_type.as_str(),
                n.importance,
                anchors,
                n.content
            )
        }
        None => "Memory not found.".to_string(),
    }
}

/// Render a remembered id (json: an object `{ "id": "<uuid>" }`).
pub fn render_remembered(id: &rb_types::MemoryId, replay: bool, json: bool) -> String {
    if json && replay {
        // A repeated `--request-id`: `id` is the memory the first call stored.
        format!("{{\"id\":\"{id}\",\"replay\":true}}")
    } else if json {
        format!("{{\"id\":\"{id}\"}}")
    } else {
        format!("Remembered {id}")
    }
}

/// Render a bulk-remember acknowledgement (`remember --batch`). json: an object
/// `{ "count": <n> }`; human: `Remembered <n> memories`.
pub fn render_batch_remembered(count: u64, json: bool) -> String {
    if json {
        format!("{{\"count\":{count}}}")
    } else {
        format!("Remembered {count} memories")
    }
}

/// Render the candidate import plan before writes happen.
pub fn render_import_plan(items: &[ImportItem], json: bool) -> String {
    if json {
        let items: Vec<_> = items
            .iter()
            .map(|item| {
                serde_json::json!({
                    "source": redact(&item.source),
                    "summary": redact(&item.summary),
                    "type": item.memory_type.as_str(),
                    "importance": item.importance,
                })
            })
            .collect();
        return serde_json::json!({"planned": items.len(), "items": items}).to_string();
    }
    if items.is_empty() {
        return "No import candidates found.".to_string();
    }
    let mut out = format!("Import plan: {} candidate memories\n", items.len());
    for item in items {
        out.push_str(&format!(
            "- [{} imp {}] {} ({})\n",
            item.memory_type.as_str(),
            item.importance,
            redact(&item.summary),
            redact(&item.source)
        ));
    }
    out.trim_end().to_string()
}

/// Render an import result. `dry_run` means no writes happened; counts still
/// include duplicate probes.
pub fn render_import_result(
    batch_id: &str,
    mut counts: ImportCounts,
    dry_run: bool,
    json: bool,
) -> String {
    for rejection in &mut counts.rejected {
        rejection.source = redact(&rejection.source);
    }
    if json {
        let mut result = serde_json::json!({
            "batch": batch_id,
            "dry_run": dry_run,
            "new": counts.new,
            "skipped_duplicate": counts.skipped_duplicate,
            "failed": counts.failed,
        });
        if !counts.rejected.is_empty() {
            result["rejected"] = serde_json::json!(counts.rejected);
        }
        return result.to_string();
    }
    let verb = if dry_run {
        "would remember"
    } else {
        "remembered"
    };
    let mut out = format!(
        "Import batch {batch_id}: {verb} {} memories (skipped_duplicate={} failed={})",
        counts.new, counts.skipped_duplicate, counts.failed
    );
    for rejection in counts.rejected {
        out.push_str(&format!(
            "\nRejected {}: {}: {} is already held by {}",
            terminal_text(&rejection.source),
            rejection.code,
            rejection.key,
            rejection.holder
        ));
    }
    if !dry_run && counts.new > 0 {
        out.push_str(&format!("\nUndo with: rusty-brain init --undo {batch_id}"));
    }
    out
}

/// Render an import-batch undo acknowledgement.
pub fn render_import_undo(batch_id: &str, counts: UndoCounts, json: bool) -> String {
    if json {
        serde_json::json!({"batch": batch_id, "deleted": counts.deleted}).to_string()
    } else {
        format!(
            "Undid import batch {batch_id}: deleted {} memories",
            counts.deleted
        )
    }
}

/// Render undoable import batches.
pub fn render_import_batches(batches: &[BatchInfo], json: bool) -> String {
    if json {
        let batches: Vec<_> = batches
            .iter()
            .map(|batch| serde_json::json!({"batch": batch.id, "count": batch.count}))
            .collect();
        return serde_json::json!({"batches": batches}).to_string();
    }
    if batches.is_empty() {
        return "No import batches found.".to_string();
    }
    let mut out = String::from("Import batches:\n");
    for batch in batches {
        out.push_str(&format!("- {} ({} memories)\n", batch.id, batch.count));
    }
    out.trim_end().to_string()
}

/// Render a restore dry-run plan.
pub fn render_restore_plan(items: &[ImportItem], json: bool) -> String {
    if json {
        let items: Vec<_> = items
            .iter()
            .map(|item| {
                let mut preview = serde_json::json!({
                    "summary": redact(&item.summary),
                    "type": item.memory_type.as_str(),
                    "importance": item.importance,
                    "source": redact(&item.source),
                    "legacy_unknown": item.legacy_unknown,
                });
                if let Some(key) = &item.choice_key {
                    preview["choice_key"] = redact(key).into();
                }
                preview
            })
            .collect();
        serde_json::json!({"planned": items.len(), "items": items}).to_string()
    } else if items.is_empty() {
        "No memories to restore.".to_string()
    } else {
        let mut out = format!("Restore plan: {} memories\n", items.len());
        for item in items {
            out.push_str(&format!(
                "- [{} imp {}] {} ({}){}{}\n",
                item.memory_type.as_str(),
                item.importance,
                terminal_text(&redact(&item.summary)),
                terminal_text(&redact(&item.source)),
                item.choice_key
                    .as_deref()
                    .map(|key| format!(" [choice: {}]", terminal_text(&redact(key))))
                    .unwrap_or_default(),
                if item.legacy_unknown {
                    " [quarantined: legacy unknown origin]"
                } else {
                    ""
                }
            ));
        }
        out.trim_end().to_string()
    }
}

/// Render a successful update acknowledgement.
pub fn render_updated(json: bool) -> String {
    if json {
        "{\"updated\":true}".to_string()
    } else {
        "Updated".to_string()
    }
}

/// Render a successful link acknowledgement.
pub fn render_linked(json: bool) -> String {
    if json {
        "{\"linked\":true}".to_string()
    } else {
        "Linked".to_string()
    }
}

/// Render a successful feedback acknowledgement, echoing the post-nudge trust prior.
pub fn render_feedback(confidence: f32, json: bool) -> String {
    if json {
        format!("{{\"confidence\":{confidence}}}")
    } else {
        format!("Feedback recorded (confidence now {confidence:.2})")
    }
}

/// Render a successful delete acknowledgement.
pub fn render_deleted(json: bool) -> String {
    if json {
        "{\"deleted\":true}".to_string()
    } else {
        "Deleted".to_string()
    }
}

/// Render the `context` payload.
pub fn render_context(context: &rb_types::ProjectContext, json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(context).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render context JSON");
            "{}".to_string()
        });
    }
    rb_tokens::context::render_cli_context(context).unwrap_or_default()
}

/// Threshold below which the feedback ratio gets a low-N caveat instead of
/// being presented as a confident signal (doctor/stats PRD risk mitigation).
const FEEDBACK_LOW_N: u64 = 10;

/// Render the `stats` payload: value/health aggregates for one namespace.
/// Counts and ids only — never memory content. JSON: `{stats, provider_model,
/// writer_alive}` with a derived `feedback.net`.
pub fn render_stats(
    stats: &rb_types::MemoryStats,
    provider_model: &str,
    writer_alive: bool,
    json: bool,
) -> String {
    if json {
        let mut value = serde_json::json!({
            "stats": stats,
            "provider_model": provider_model,
            "writer_alive": writer_alive,
        });
        // Derived net trend rides along so scripts need no client-side math.
        if let Some(fb) = value
            .pointer_mut("/stats/feedback")
            .and_then(|v| v.as_object_mut())
        {
            fb.insert("net".to_string(), serde_json::json!(stats.feedback.net()));
        }
        return serde_json::to_string_pretty(&value).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render stats JSON");
            "{}".to_string()
        });
    }

    let mut out = format!(
        "Memory stats for {} (last {} days)\n\n",
        stats.namespace, stats.window_days
    );
    out.push_str(&format!(
        "corpus: {} live, {} archived, {} vectors\n",
        stats.live, stats.archived, stats.vectors
    ));
    out.push_str(&format!(
        "recall: {} total accesses; {} recalled in window; {} never recalled\n",
        stats.total_accesses, stats.accessed_in_window, stats.never_recalled_live
    ));
    let fb = &stats.feedback;
    if fb.total() == 0 {
        out.push_str(
            "feedback: no feedback recorded yet (use `rusty-brain feedback <id> --kind ...`)\n",
        );
    } else {
        out.push_str(&format!(
            "feedback: {} helpful, {} wrong, {} stale (net {:+})\n",
            fb.helpful,
            fb.wrong,
            fb.stale,
            fb.net()
        ));
        if fb.total() < FEEDBACK_LOW_N {
            out.push_str(&format!(
                "  note: only {} feedback event(s) — low-confidence signal\n",
                fb.total()
            ));
        }
    }
    out.push_str(&format!("contested: {}\n", stats.contested));
    // Review-queue trend (PRD 2026-07-02 REV-4), alongside `contested` and
    // `never recalled` above.
    out.push_str(&format!("low confidence: {}\n", stats.low_confidence_live));
    out.push_str(&format!("re-embed backlog: {}\n", stats.reembed_pending));
    // RET-4 visibility: only rendered when a [retention] policy exists /
    // a sweep ever ran — "0 eligible" and "no policy" must not look alike.
    if let Some(eligible) = stats.retention_eligible {
        let last = match stats.last_forget_at {
            Some(ts) => format!("last forget {}", format_ts(ts)),
            None => "last forget never".to_string(),
        };
        out.push_str(&format!(
            "retention: {eligible} eligible to forget; {last}\n"
        ));
    } else if let Some(ts) = stats.last_forget_at {
        out.push_str(&format!(
            "retention: no policy configured; last forget {}\n",
            format_ts(ts)
        ));
    }
    if !stats.top_recalled.is_empty() {
        out.push_str("top recalled:\n");
        for t in &stats.top_recalled {
            out.push_str(&format!("  {}x {}\n", t.access_count, t.id));
        }
    }
    if !stats.created_per_day.is_empty() {
        out.push_str("growth (created per day):\n");
        for b in &stats.created_per_day {
            out.push_str(&format!("  {}: {}\n", b.day, b.count));
        }
    }
    out.trim_end().to_string()
}

/// Compact relative age for a timeline line, e.g. `just now` / `5m ago` /
/// `3d ago` / `2w ago` / `4mo ago` / `1y ago` — the W3.3 age-marker
/// convention (mirrors the rb-mcp projection). Negative deltas (clock skew)
/// read as `just now`.
fn relative_age(created_at: chrono::DateTime<chrono::Utc>) -> String {
    let secs = (chrono::Utc::now() - created_at).num_seconds().max(0);
    let (n, unit) = if secs < 60 {
        return "just now".to_string();
    } else if secs < 3600 {
        (secs / 60, "m")
    } else if secs < 86_400 {
        (secs / 3600, "h")
    } else if secs < 604_800 {
        (secs / 86_400, "d")
    } else if secs < 2_592_000 {
        (secs / 604_800, "w")
    } else if secs < 31_536_000 {
        (secs / 2_592_000, "mo")
    } else {
        (secs / 31_536_000, "y")
    };
    format!("{n}{unit} ago")
}

/// The reader-facing verb for a history edge, from the chain member's side.
fn edge_verb(link_type: rb_types::LinkType, outbound: bool) -> &'static str {
    use rb_types::LinkType;
    match (link_type, outbound) {
        (LinkType::Contradicts, true) => "contradicts",
        (LinkType::Contradicts, false) => "contradicted by",
        (LinkType::Extends, true) => "extends",
        (LinkType::Extends, false) => "extended by",
        (LinkType::References, true) => "references",
        (LinkType::References, false) => "referenced by",
        // The store never emits these on the history edge surface; keep the
        // mapping total so a future payload renders instead of panicking.
        (LinkType::Implements, true) => "implements",
        (LinkType::Implements, false) => "implemented by",
        (LinkType::Supersedes, true) => "supersedes",
        (LinkType::Supersedes, false) => "superseded by",
        (LinkType::DerivedFrom, true) => "derived from",
        (LinkType::DerivedFrom, false) => "source of",
    }
}

pub(crate) fn terminal_text(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.chars().any(char::is_control) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut safe = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() {
            safe.extend(character.escape_debug());
        } else {
            safe.push(character);
        }
    }
    std::borrow::Cow::Owned(safe)
}

/// Render the `history` payload: the decision timeline for one memory.
/// JSON: the raw `MemoryHistory`. Human: one line per chain version (oldest
/// first) with age and `current`/`superseded`/`contested` markers (the W3.3
/// projection vocabulary), plus each version's active links indented below it.
pub fn render_history(history: &rb_types::MemoryHistory, json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(history).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render history JSON");
            "{}".to_string()
        });
    }

    let versions = history.chain.len();
    let bounds = if history.chain_limit == 0 && history.edge_limit == 0 {
        "applied row limits unavailable".to_string()
    } else {
        format!(
            "applied bounds: depth={}, chain={}, edges={}",
            history.depth, history.chain_limit, history.edge_limit
        )
    };
    let mut out = format!(
        "Decision history in {} ({} version{}; {})\n",
        terminal_text(&history.namespace),
        versions,
        if versions == 1 { "" } else { "s" },
        bounds
    );
    for (i, entry) in history.chain.iter().enumerate() {
        let marker = if entry.is_target { "->" } else { "  " };
        let mut flags = String::new();
        if entry.current {
            flags.push_str(" [current]");
        }
        if entry.archived {
            flags.push_str(" [superseded]");
        }
        if entry.contested {
            flags.push_str(" [contested]");
        }
        let origin = match (&entry.origin_user, &entry.origin_source) {
            (Some(user), Some(source)) => {
                format!(", by {} via {}", terminal_text(user), terminal_text(source))
            }
            (Some(user), None) => format!(", by {}", terminal_text(user)),
            (None, Some(source)) => format!(", via {}", terminal_text(source)),
            (None, None) => String::new(),
        };
        out.push_str(&format!(
            "{marker} {}. {} (imp {}, conf {:.2}, {}{}){} {}\n",
            i + 1,
            entry.id,
            entry.importance,
            entry.confidence,
            relative_age(entry.created_at),
            origin,
            flags,
            terminal_text(&entry.summary),
        ));
        if let Some(archived_at) = entry.archived_at {
            // Vikunja #102: when this version stopped being current, as
            // recorded. An older daemon sends no archived_at, so nothing is
            // claimed for it.
            out.push_str(&format!(
                "       current until {}\n",
                archived_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ));
        }
        let predecessors = if entry.predecessors.is_empty() {
            "none in bounded result".to_string()
        } else {
            entry
                .predecessors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        out.push_str(&format!("       predecessors (visible): {predecessors}\n"));
        if let Some(successor) = &entry.superseded_by {
            out.push_str(&format!("       successor: {successor}\n"));
        }
        if entry.is_target {
            if let Some(evidence) = &entry.evidence {
                let source_status = match evidence.source_status {
                    rb_types::HistorySourceStatus::Unavailable => {
                        "unavailable (no stored source locator)"
                    }
                    rb_types::HistorySourceStatus::RecordedUnverified => {
                        "recorded_unverified (not fetched or validated)"
                    }
                };
                let anchors = evidence
                    .anchors
                    .iter()
                    .map(|anchor| {
                        let mut label = anchor.to_string();
                        for (name, hash) in
                            [("file", &anchor.file_hash), ("range", &anchor.range_hash)]
                        {
                            if let Some(hash) = hash {
                                label.push_str(&format!(" {name} sha256:{hash}"));
                            }
                        }
                        terminal_text(&label).into_owned()
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let anchors = if anchors.is_empty() {
                    "none".to_string()
                } else {
                    anchors
                };
                let channel = evidence
                    .origin_channel
                    .as_ref()
                    .map(|channel| channel.as_str().to_string())
                    .unwrap_or_else(|| "unavailable".to_string());
                let updated_at = evidence
                    .updated_at
                    .as_ref()
                    .map(|time| time.to_rfc3339())
                    .unwrap_or_else(|| "unavailable".to_string());
                let last_accessed_at = evidence
                    .last_accessed_at
                    .as_ref()
                    .map(|time| time.to_rfc3339())
                    .unwrap_or_else(|| "unavailable".to_string());
                out.push_str(
                    "       target detail (stored reference data; claim and sources are unverified):\n",
                );
                out.push_str(&format!(
                    "         full claim: {}\n",
                    terminal_text(&evidence.content)
                ));
                out.push_str(&format!(
                    "         context: {}\n",
                    terminal_text(&evidence.context)
                ));
                out.push_str(&format!(
                    "         type: {}; keywords: {:?}; tags: {:?}\n",
                    evidence
                        .memory_type
                        .as_ref()
                        .map(rb_types::MemoryType::as_str)
                        .unwrap_or("unavailable"),
                    evidence.keywords,
                    evidence.tags
                ));
                out.push_str(&format!(
                    "         producer: user={}, host={}, agent={}, source={}, channel={}\n",
                    terminal_text(entry.origin_user.as_deref().unwrap_or("unavailable")),
                    terminal_text(entry.origin_host.as_deref().unwrap_or("unavailable")),
                    terminal_text(entry.origin_agent.as_deref().unwrap_or("unavailable")),
                    terminal_text(entry.origin_source.as_deref().unwrap_or("unavailable")),
                    channel
                ));
                out.push_str(&format!(
                    "         trust: {}; human-curated: {} (unattended-maintenance protection only; not trust/eligibility)\n",
                    evidence.trust_class.as_str(),
                    if evidence.human_curated { "yes" } else { "no" }
                ));
                if evidence.legacy_unknown {
                    out.push_str("         provenance: [quarantined: legacy unknown origin]\n");
                } else if evidence.origin_channel.is_none() && entry.origin_source.is_none() {
                    out.push_str("         provenance: unverified origin (new identity-less write; not historical quarantine)\n");
                }
                out.push_str(&format!(
                    "         created: {}; updated: {}; last accessed: {}\n",
                    entry.created_at.to_rfc3339(),
                    updated_at,
                    last_accessed_at
                ));
                out.push_str(&format!(
                    "         session: {}; related files: {:?}; anchors: {}\n",
                    terminal_text(evidence.session_id.as_deref().unwrap_or("unavailable")),
                    evidence.related_files,
                    anchors
                ));
                out.push_str(&format!("         source status: {source_status}\n"));
            } else {
                out.push_str(
                    "       target detail/provenance unavailable (the responding daemon/payload does not supply full evidence; source status unavailable)\n",
                );
            }
        }
        for edge in history.edges.iter().filter(|e| e.local == entry.id) {
            let contested = if edge.other_contested {
                " [contested]"
            } else {
                ""
            };
            let reason = if edge.reason.is_empty() {
                String::new()
            } else {
                format!(" — {}", terminal_text(&edge.reason))
            };
            out.push_str(&format!(
                "       {} {} (conf {:.2}){} {}{}\n",
                edge_verb(edge.link_type, edge.outbound),
                edge.other,
                edge.other_confidence,
                contested,
                terminal_text(&edge.other_summary),
                reason,
            ));
        }
    }
    if !history.chain.iter().any(|e| e.current) {
        out.push_str("(no current version in this bounded result)\n");
    }
    if history.cycle_detected {
        out.push_str("(cycle detected within the bounded supersede chain)\n");
    }
    if history.truncated {
        out.push_str(
            "(truncated: the depth, chain-member, active-edge, or wire-byte bound omitted rows; \
             use another chain ID to continue the bounded inspection)\n",
        );
    }
    out.trim_end().to_string()
}

/// Everything the extended `status` line-up needs (DOC-1), gathered by the
/// caller: the ping reply, the stats payload, and a client-side stat of the
/// DB file mode (`None` when the file could not be inspected).
pub struct StatusView<'a> {
    pub contract_version: u32,
    pub recall_channels: Option<rb_proto::RecallChannelTotals>,
    pub stats: &'a rb_types::MemoryStats,
    pub provider_model: &'a str,
    pub writer_alive: bool,
    pub db_file_mode: Option<u32>,
}

/// Render the extended `status` payload (daemon up, writer health, embedding
/// identity, DB path/mode, WAL size, corpus counts, namespace).
pub fn render_status(view: &StatusView<'_>, json: bool) -> String {
    let mode_str = view.db_file_mode.map(|m| format!("{m:04o}"));
    if json {
        let value = serde_json::json!({
            "ok": true,
            "contract_version": view.contract_version,
            "writer_alive": view.writer_alive,
            "provider_model": view.provider_model,
            "db": {
                "path": view.stats.db_path,
                "file_mode": mode_str,
                "wal_bytes": view.stats.wal_bytes,
                "embedding_model": view.stats.db_embedding_model,
            },
            "memories": {
                "live": view.stats.live,
                "archived": view.stats.archived,
            },
            "vectors": view.stats.vectors,
            "namespace": view.stats.namespace,
            "recall_channels": view.recall_channels.map(|c| serde_json::json!({
                "recalls": c.recalls,
                "fts_hits": c.fts_hits,
                "vector_hits": c.vector_hits,
                "graph_hits": c.graph_hits,
            })),
        });
        return serde_json::to_string_pretty(&value).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render status JSON");
            "{}".to_string()
        });
    }

    let mut out = format!("daemon: ok (contract v{})\n", view.contract_version);
    out.push_str(&format!(
        "writer: {}\n",
        if view.writer_alive { "alive" } else { "DEAD" }
    ));
    out.push_str(&format!(
        "embedding: {} (db meta: {})\n",
        view.provider_model,
        view.stats.db_embedding_model.as_deref().unwrap_or("none")
    ));
    out.push_str(&format!(
        "db: {} (mode {})\n",
        view.stats.db_path,
        mode_str.as_deref().unwrap_or("unknown")
    ));
    out.push_str(&format!("wal: {} bytes\n", view.stats.wal_bytes));
    out.push_str(&format!(
        "memories: {} live, {} archived (namespace {})\n",
        view.stats.live, view.stats.archived, view.stats.namespace
    ));
    out.push_str(&format!("vectors: {}\n", view.stats.vectors));
    if let Some(c) = view.recall_channels {
        out.push_str(&format!(
            "recalls={} fts_hits={} vector_hits={} graph_hits={}\n",
            c.recalls, c.fts_hits, c.vector_hits, c.graph_hits
        ));
    }
    out.trim_end().to_string()
}

/// Render one streamed subscribe item (a change event or a lagged notice).
/// JSON: a flat object. Human: a single line.
pub fn render_change(item: &rb_proto::SubscribeItem, json: bool) -> String {
    use rb_proto::SubscribeItem;
    match item {
        SubscribeItem::Change(evt) => {
            let kind = match evt.kind {
                rb_types::ChangeKind::Created => "Created",
                rb_types::ChangeKind::Updated => "Updated",
                rb_types::ChangeKind::Archived => "Archived",
            };
            if json {
                let mut value = serde_json::json!({
                    "kind": kind,
                    "namespace": evt.namespace.as_db_string(),
                    "id": evt.id.to_string(),
                });
                // W2.7: surface the oplog cursor so a consumer can resume with
                // `subscribe --since <seq>`. Omitted (not null) when the
                // daemon predates seq stamping.
                if let (Some(seq), Some(obj)) = (evt.seq, value.as_object_mut()) {
                    obj.insert("seq".to_string(), serde_json::json!(seq));
                }
                serde_json::to_string(&value).unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "failed to render change JSON");
                    "{}".to_string()
                })
            } else {
                let seq = evt.seq.map(|s| format!(" (seq {s})")).unwrap_or_default();
                format!(
                    "{} {} {}{}",
                    kind.to_lowercase(),
                    evt.namespace.as_db_string(),
                    evt.id,
                    seq
                )
            }
        }
        SubscribeItem::Lagged(dropped) => {
            if json {
                format!("{{\"lagged\":true,\"dropped\":{dropped}}}")
            } else {
                format!("lagged: {dropped} change event(s) dropped (subscriber fell behind)")
            }
        }
    }
}

/// Render a forget dry-run plan (retention PRD RET-2). JSON: the raw
/// `ForgetPlan`. Human: one reason-annotated line per candidate — age,
/// effective/author importance, last-recalled, archived state, matched rule —
/// so the user can recognize what a pass would touch before allowing it.
pub fn render_forget_plan(plan: &rb_types::ForgetPlan, json: bool) -> String {
    if json {
        // W2.4 consistency (PR #60 review): the JSON branch redacts stored
        // summaries exactly like the human branch and the sibling renderers —
        // a dry-run listing must never be the channel that leaks a secret.
        let redacted = rb_types::ForgetPlan {
            mode: plan.mode,
            candidates: plan
                .candidates
                .iter()
                .map(|c| rb_types::ForgetCandidate {
                    summary: redact(&c.summary),
                    ..c.clone()
                })
                .collect(),
            total_eligible: plan.total_eligible,
        };
        return serde_json::to_string_pretty(&redacted).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render forget plan JSON");
            "{}".to_string()
        });
    }
    let action = match plan.mode {
        rb_types::ForgetMode::Apply => "archive",
        rb_types::ForgetMode::Hard => "PURGE",
    };
    if plan.candidates.is_empty() {
        let guidance = if plan.mode == rb_types::ForgetMode::Hard {
            " No cleanup attempted. To retry cleanup only: rusty-brain forget --retry-cleanup"
        } else {
            ""
        };
        return format!("forget dry-run: nothing eligible to {action}.{guidance}");
    }
    let mut out = format!(
        "forget dry-run: one pass would {action} {} of {} eligible\n",
        plan.candidates.len(),
        plan.total_eligible
    );
    for c in &plan.candidates {
        let last = match c.last_accessed_at {
            Some(ts) => format!("last-recalled {}", format_ts(ts)),
            None => "never recalled".to_string(),
        };
        let rule = match c.rule {
            rb_types::ForgetRule::ArchiveAge => "archive_after_days",
            rb_types::ForgetRule::MaxAge => "max_age_days",
        };
        let state = if c.archived {
            " [already archived]"
        } else {
            ""
        };
        out.push_str(&format!(
            "  {} imp {}/{} age {}d {} [{rule}]{state} {}\n",
            c.id,
            c.importance,
            c.base_importance,
            c.age_days,
            last,
            redact(&c.summary)
        ));
    }
    out.trim_end().to_string()
}

pub const CLEANUP_REMEDIATION: &str = "close long-lived database readers, then run `rusty-brain forget --retry-cleanup`; do not repeat a purge to retry cleanup";

pub fn render_cleanup(
    checkpoint: Option<rb_types::WalCheckpointOutcome>,
    error: Option<&str>,
    sweep: Option<&rb_types::ForgetOutcome>,
    json: bool,
) -> String {
    let risk = error.is_some() || checkpoint.is_none_or(|row| !row.complete(false));
    let warning = "plaintext may remain in the WAL";
    if json {
        let mut value = serde_json::json!({
            "wal_checkpoint": checkpoint,
            "wal_checkpoint_error": error,
            "plaintext_may_remain_in_wal": risk,
            "warning": risk.then_some(warning),
            "remediation": risk.then_some(CLEANUP_REMEDIATION),
        });
        if let Some(outcome) = sweep {
            value["mode"] = serde_json::json!(outcome.mode);
            value["archived"] = outcome.archived.into();
            value["purged"] = outcome.purged.into();
            value["skipped"] = outcome.skipped.into();
            value["total_eligible"] = outcome.total_eligible.into();
            value["remaining"] = outcome.remaining.into();
            value["failure"] = serde_json::json!(outcome.failure);
        }
        return value.to_string();
    }
    let status = if checkpoint.is_some_and(|row| row.busy) {
        "busy"
    } else if risk {
        "unverified"
    } else {
        "complete"
    };
    let mut out = format!("wal_checkpoint={status}");
    if let Some(row) = checkpoint {
        out.push_str(&format!(
            " log_frames={} checkpointed_frames={}",
            row.log_frames, row.checkpointed_frames
        ));
    }
    if let Some(error) = error {
        out.push_str(&format!(" ({error})"));
    }
    if risk {
        out.push_str(&format!("\nwarning: {warning}; {CLEANUP_REMEDIATION}"));
    }
    out
}

/// Committed counts precede the separate cleanup receipt for a hard pass.
pub fn render_forget_outcome(outcome: &rb_types::ForgetOutcome, json: bool) -> String {
    let hard = outcome.mode == rb_types::ForgetMode::Hard;
    if hard && json {
        return render_cleanup(
            outcome.wal_checkpoint,
            outcome.wal_checkpoint_error.as_deref(),
            Some(outcome),
            true,
        );
    }
    if json {
        return serde_json::to_string_pretty(outcome).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render forget outcome JSON");
            "{}".to_string()
        });
    }
    let mut out = format!(
        "forget ({}): archived={} purged={} skipped={} eligible={} remaining={}",
        outcome.mode.as_str(),
        outcome.archived,
        outcome.purged,
        outcome.skipped,
        outcome.total_eligible,
        outcome.remaining
    );
    if let Some(failure) = &outcome.failure {
        out.push_str(&format!("\nFAILED (committed counts above): {failure}"));
    }
    if hard {
        out.push('\n');
        out.push_str(&render_cleanup(
            outcome.wal_checkpoint,
            outcome.wal_checkpoint_error.as_deref(),
            None,
            false,
        ));
    }
    out
}

/// One review-queue member line (REV-1: both sides render summary,
/// importance, confidence, age, provenance). The stored summary passes
/// through the shared redactor — a review listing must never leak a secret.
fn review_member_line(index: usize, m: &rb_types::ReviewMember) -> String {
    let last = match m.last_accessed_at {
        Some(ts) => format!("last-recalled {}", format_ts(ts)),
        None => "never recalled".to_string(),
    };
    let source = m.origin_source.as_deref().unwrap_or("unknown");
    format!(
        "  {}) {} imp {} conf {:.2} age {}d {} [{}] {}",
        index + 1,
        m.id,
        m.importance,
        m.confidence,
        m.age_days,
        last,
        source,
        redact(&m.summary)
    )
}

/// Human rendering of one review item (shared by the plan listing and the
/// interactive loop).
pub fn render_review_item(item: &rb_types::ReviewItem, position: usize, total: usize) -> String {
    let reason = match item.reason {
        rb_types::ReviewReason::Contradiction => "contradiction".to_string(),
        rb_types::ReviewReason::NearDuplicate => match item.similarity {
            Some(sim) => format!("near-duplicate (similarity {sim:.2})"),
            None => "near-duplicate".to_string(),
        },
        rb_types::ReviewReason::LowConfidence => "low confidence".to_string(),
        rb_types::ReviewReason::StaleNeverRecalled => "stale, never recalled".to_string(),
        rb_types::ReviewReason::AnchorChanged => "anchored file changed".to_string(),
        rb_types::ReviewReason::DependencyChanged => "dependency retired or disputed".to_string(),
    };
    let mut out = format!("[{position}/{total}] {reason}\n");
    for (i, m) in item.members.iter().enumerate() {
        out.push_str(&review_member_line(i, m));
        out.push('\n');
    }
    for dependency in &item.dependencies {
        let event = match dependency.event {
            rb_types::DependencyEventKind::Superseded => "superseded",
            rb_types::DependencyEventKind::Archived if dependency.purged => "purged",
            rb_types::DependencyEventKind::Archived => "archived",
            rb_types::DependencyEventKind::MarkedWrong => "marked wrong",
        };
        out.push_str(&format!(
            "     depends on {} ({event} {}) {}\n",
            dependency.id,
            format_ts(dependency.at),
            redact(&dependency.summary)
        ));
    }
    if item.more_dependencies > 0 {
        out.push_str(&format!(
            "     and {} more; they are listed once these are resolved\n",
            item.more_dependencies
        ));
    }
    for observation in &item.drift {
        let lines = match (observation.start_line, observation.end_line) {
            (Some(start), Some(end)) if start != end => format!(":{start}-{end}"),
            (Some(start), _) => format!(":{start}"),
            _ => String::new(),
        };
        out.push_str(&format!(
            "     {} {}{lines}\n",
            observation.status.as_str(),
            redact(&observation.path)
        ));
    }
    out.trim_end().to_string()
}

/// A [`rb_types::ReviewPlan`] with every member summary redacted (W2.4): the
/// one shape BOTH render branches emit, so JSON and human output cannot
/// disagree on redaction (the PR #60 forget-plan lesson).
fn redacted_review_plan(plan: &rb_types::ReviewPlan) -> rb_types::ReviewPlan {
    let mut plan = plan.clone();
    for item in &mut plan.items {
        for m in &mut item.members {
            m.summary = redact(&m.summary);
        }
        for dependency in &mut item.dependencies {
            dependency.summary = redact(&dependency.summary);
        }
    }
    plan
}

/// Render the review queue / dry-run plan (PRD 2026-07-02 REV-1). JSON: the
/// redacted `ReviewPlan`. Human: the totals header, one block per item, and
/// the policy's planned action per item when a policy was named.
pub fn render_review_plan(plan: &rb_types::ReviewPlan, json: bool) -> String {
    let plan = redacted_review_plan(plan);
    if json {
        return serde_json::to_string_pretty(&plan).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render review plan JSON");
            "{}".to_string()
        });
    }
    let t = &plan.totals;
    if plan.items.is_empty() && plan.truncated {
        // Never report an empty queue when items exist but were not sent.
        return "review: items need review but none could be listed; re-run with a smaller \
                --limit"
            .to_string();
    }
    if plan.items.is_empty() {
        let mut out = "review: nothing needs review.".to_string();
        if t.snoozed > 0 {
            out.push_str(&format!(" ({} item(s) snoozed)", t.snoozed));
        }
        return out;
    }
    // The legacy header is unchanged when no anchor has drifted.
    let mut drifted = if t.anchor_changed > 0 {
        format!("anchor-changed {}, ", t.anchor_changed)
    } else {
        String::new()
    };
    if t.dependency_changed > 0 {
        drifted.push_str(&format!("dependency-changed {}, ", t.dependency_changed));
    }
    let mut out = format!(
        "review queue: {} item(s) (contradictions {}, {drifted}near-dups {}, low-confidence {}, \
         stale {}; snoozed {})\n",
        plan.items.len(),
        t.contradictions,
        t.near_duplicates,
        t.low_confidence,
        t.stale_never_recalled,
        t.snoozed
    );
    let total = plan.items.len();
    for (i, item) in plan.items.iter().enumerate() {
        out.push_str(&render_review_item(item, i + 1, total));
        out.push('\n');
        if let Some(policy) = plan.policy {
            match plan.planned.iter().find(|p| p.key == item.key) {
                Some(p) => out.push_str(&format!(
                    "  -> {} would {}\n",
                    policy.as_str(),
                    p.action.kind_str()
                )),
                None => out.push_str(&format!("  -> {} skips this item\n", policy.as_str())),
            }
        }
    }
    if plan.truncated {
        out.push_str("note: the queue was truncated by the item limit; re-run to continue\n");
    }
    out.trim_end().to_string()
}

/// Render a review apply outcome (REV-3). JSON: the raw `ReviewOutcome`.
pub fn render_review_outcome(outcome: &rb_types::ReviewOutcome, json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(outcome).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render review outcome JSON");
            "{}".to_string()
        });
    }
    let policy = outcome
        .policy
        .map(|p| p.as_str())
        .unwrap_or("no-policy")
        .to_string();
    let mut out = format!(
        "review ({policy}): merged={} archived={} demoted={} kept={} snoozed={} \
         skipped={} of {} item(s)",
        outcome.merged,
        outcome.archived,
        outcome.demoted,
        outcome.kept,
        outcome.snoozed,
        outcome.skipped,
        outcome.total_items
    );
    if let Some(failure) = &outcome.failure {
        // A partial pass is loud: the counts above DID commit durably, and
        // the pass is re-runnable once the cause is fixed.
        out.push_str(&format!(
            "\nFAILED partway (completed work kept): {failure}"
        ));
    }
    out
}

/// Render one per-item resolution ack (REV-2 interactive mode). JSON: the raw
/// `ReviewResolution` (ids, action, and post-nudge numbers — no content).
pub fn render_review_resolution(res: &rb_types::ReviewResolution, json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(res).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to render review resolution JSON");
            "{}".to_string()
        });
    }
    let mut out = format!("applied {}", res.action);
    if let Some(id) = &res.merged_into {
        out.push_str(&format!(": merged into {id}"));
    }
    for mc in &res.confidence {
        out.push_str(&format!("; {} confidence -> {:.2}", mc.id, mc.confidence));
    }
    if let Some(until) = res.snoozed_until {
        out.push_str(&format!(": snoozed until {}", format_ts(until)));
    }
    out
}

/// Unix seconds to a short UTC date for the human reason lines.
fn format_ts(ts: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(ts, 0)
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| format!("@{ts}"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use rb_types::{MemoryNote, MemoryType, Namespace, SearchResult};

    #[test]
    fn context_json_preserves_bounded_navigation_and_human_uses_shared_renderer() {
        let mut memory = note(
            &format!("Use one writer. {}", "full exception detail ".repeat(80)),
            9,
        );
        memory.memory_type = MemoryType::Constraint;
        let id = memory.id.to_string();
        let content = memory.content.clone();
        let context = rb_types::ProjectContext {
            stable: vec![rb_types::ContextEntry::from_memory(memory, true, None)],
            snapshot: None,
            repo_state: None,
        };
        let value: serde_json::Value =
            serde_json::from_str(&render_context(&context, true)).unwrap();
        assert_eq!(value["stable"][0]["id"], id);
        assert!(
            value["stable"][0]["subject"]
                .as_str()
                .unwrap()
                .chars()
                .count()
                <= 80
        );
        assert!(value["stable"][0].get("content").is_none());
        assert!(value["stable"][0].get("memory").is_none());
        assert_eq!(value["stable"][0]["stale"], true);
        assert!(value.get("recent").is_none());
        let human = render_context(&context, false);
        assert_eq!(
            human,
            rb_tokens::context::render_project_context(&context, false).unwrap()
        );
        assert!(human.contains(&id));
        assert!(human.contains("[stale]"));
        assert!(rb_tokens::count_tokens(&human) <= rb_tokens::INJECTION_BUDGET);
        assert!(!human.contains(&content));
        assert!(render_context(
            &rb_types::ProjectContext {
                stable: vec![],
                snapshot: None,
                repo_state: None,
            },
            false
        )
        .is_empty());
    }

    #[test]
    fn cli_context_budgets_whole_choice_labels_without_changing_shared_previews() {
        let context = rb_types::ProjectContext {
            stable: (0..10)
                .map(|i| {
                    let mut memory = note("Use one writer", 9);
                    memory.choice_key = Some(format!("{}-{i}", "a1".repeat(31)));
                    rb_types::ContextEntry::from_memory(memory, false, None)
                })
                .collect(),
            snapshot: None,
            repo_state: None,
        };
        let human = render_context(&context, false);
        let shared = rb_tokens::context::render_project_context(&context, false).unwrap();
        assert!(human.contains(&context.stable[0].id.to_string()));
        assert!(rb_tokens::count_tokens(&human) <= rb_tokens::INJECTION_BUDGET);
        for entry in &context.stable {
            let key = entry.choice_key.as_deref().unwrap();
            assert_eq!(
                human.contains(&format!("[choice: {key}]")),
                human.contains(&entry.id.to_string())
            );
            assert!(!shared.contains(key));
        }
    }

    fn note(content: &str, importance: u8) -> MemoryNote {
        MemoryNote::new(
            Namespace::Project("p".into()),
            content.to_string(),
            MemoryType::Insight,
            importance,
        )
    }

    #[test]
    fn human_recall_lists_score_and_summary() {
        let mut n = note("one db one transaction", 8);
        n.summary = "one db one transaction".to_string();
        let results = vec![SearchResult {
            memory: n.clone(),
            score: 0.91,
            channels: rb_types::ChannelHits::default(),
            channel_scores: None,
            stale: false,
            stale_reason: None,
            dependency_review: false,
        }];
        let out = render_recall(&results, false);
        assert!(out.contains("0.91"), "score shown: {out}");
        assert!(
            out.contains("one db one transaction"),
            "summary shown: {out}"
        );
        assert!(out.contains(&n.id.to_string()), "id shown: {out}");
    }

    #[test]
    fn human_recall_marks_contested_results() {
        let mut n = note("conflicting claim", 5);
        n.contested = true;
        let results = vec![SearchResult {
            memory: n,
            score: 0.8,
            channels: rb_types::ChannelHits::default(),
            channel_scores: None,
            stale: false,
            stale_reason: None,
            dependency_review: false,
        }];
        let out = render_recall(&results, false);
        assert!(out.contains("[contested]"), "contested marker shown: {out}");
    }

    #[test]
    fn human_recall_marks_stale_results() {
        // Vikunja #63 / PR #89 review: the human recall line shows the stale
        // marker — a commit-anchored memory whose repo moved past its anchor
        // is visibly stale, never silently served as current.
        let results = vec![
            SearchResult {
                memory: note("current fact", 5),
                score: 0.9,
                channels: rb_types::ChannelHits::default(),
                channel_scores: None,
                stale: false,
                stale_reason: None,
                dependency_review: false,
            },
            SearchResult {
                memory: note("anchored fact from an older head", 5),
                score: 0.8,
                channels: rb_types::ChannelHits::default(),
                channel_scores: None,
                stale: true,
                stale_reason: None,
                dependency_review: false,
            },
        ];
        let out = render_recall(&results, false);
        assert!(
            out.matches("[stale]").count() == 1,
            "exactly the stale hit is marked: {out}"
        );
    }

    #[test]
    fn json_recall_includes_contested_field() {
        let mut n = note("conflicting claim", 5);
        n.contested = true;
        let results = vec![SearchResult {
            memory: n,
            score: 0.8,
            channels: rb_types::ChannelHits::default(),
            channel_scores: None,
            stale: false,
            stale_reason: None,
            dependency_review: false,
        }];
        let out = render_recall(&results, true);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(parsed[0]["memory"]["contested"].as_bool().unwrap());
    }

    #[test]
    fn human_list_marks_contested_notes() {
        let mut n = note("conflicting note", 5);
        n.contested = true;
        let out = render_notes(std::slice::from_ref(&n), false);
        assert!(out.contains("[contested]"), "contested marker shown: {out}");
    }

    #[test]
    fn choice_label_marks_imported_predecessors() {
        let mut n = note("old", 5);
        n.choice_key = Some("transport".into());
        assert_eq!(choice_label(&n), " [choice: transport]");
        n.superseded_by = Some(rb_types::MemoryId::new());
        assert_eq!(choice_label(&n), " [choice: transport] [superseded]");
        n.archived_at = Some(chrono::Utc::now());
        assert_eq!(choice_label(&n), " [choice: transport] [archived]");
    }

    #[test]
    fn choice_rejections_protect_source_labels() {
        let token = format!("sk-proj-{}", "A".repeat(40));
        let counts = ImportCounts {
            failed: 1,
            rejected: vec![crate::import::ChoiceKeyRejection {
                source: format!("restore\x1b[2J {token}"),
                code: "choice_key_conflict",
                key: "transport".into(),
                holder: rb_types::MemoryId::new(),
            }],
            ..Default::default()
        };
        let human = render_import_result("test", counts.clone(), false, false);
        let json = render_import_result("test", counts, false, true);
        assert!(!human.contains(&token) && !json.contains(&token));
        assert!(human.contains(r"restore\u{1b}[2J"));
    }

    #[test]
    fn choice_conflicts_escape_controls_only_for_the_terminal() {
        let mut project = note("project\x1b[2J", 5);
        project.choice_key = Some("transport".into());
        let mut global = note("global\rhidden", 5);
        global.namespace = Namespace::Global;
        global.choice_key = project.choice_key.clone();
        let render = |json| {
            render_choice_conflicts(
                std::slice::from_ref(&project),
                std::slice::from_ref(&global),
                json,
            )
            .unwrap()
        };
        let human = render(false);
        assert!(human.contains(r"project\u{1b}[2J"));
        assert!(human.contains(r"global\rhidden"));
        assert!(!human.contains(['\x1b', '\r']));
        let rows: serde_json::Value = serde_json::from_str(&render(true)).unwrap();
        assert_eq!(rows[0]["project"]["content"], project.content);
        assert_eq!(rows[0]["global"]["content"], global.content);
    }

    #[test]
    fn choice_conflicts_mark_each_quarantined_holder() {
        let mut project = note("Use HTTP", 5);
        project.choice_key = Some("transport".into());
        project.origin_channel = Some(rb_types::WriteChannel::Http);
        let mut global = note("Use HTTPS", 5);
        global.namespace = Namespace::Global;
        global.choice_key = project.choice_key.clone();
        global.legacy_unknown = true;
        let render = |json| {
            render_choice_conflicts(
                std::slice::from_ref(&project),
                std::slice::from_ref(&global),
                json,
            )
            .unwrap()
        };
        let human = render(false);
        assert!(human.contains(&format!("{} [quarantined]: Use HTTP", project.id)));
        assert!(human.contains(&format!(
            "{} [quarantined] [legacy unknown origin]: Use HTTPS",
            global.id
        )));
        let rows: serde_json::Value = serde_json::from_str(&render(true)).unwrap();
        assert_eq!(rows[0]["project"]["origin_channel"], "Http");
        assert_eq!(rows[0]["global"]["legacy_unknown"], true);
        for side in ["project", "global"] {
            assert_eq!(rows[0][side]["quarantined"], true);
        }
    }

    #[test]
    fn human_list_and_get_mark_quarantined_notes() {
        // Vikunja #69: a quarantined (untrusted-origin) row stays listed but
        // visibly marked on every human surface — demotion, never deletion.
        let mut n = note("poisoned row", 5);
        n.origin_channel = Some(rb_types::WriteChannel::Http);
        let out = render_notes(std::slice::from_ref(&n), false);
        assert!(out.contains("[quarantined]"), "list marker shown: {out}");
        let out = render_get(&Some(n.clone()), false);
        assert!(out.contains("[quarantined]"), "get marker shown: {out}");

        // And the JSON surfaces the channel itself for machine consumers.
        let out = render_notes(std::slice::from_ref(&n), true);
        assert!(out.contains("\"origin_channel\""), "json channel: {out}");
        n.origin_channel = None;
        n.legacy_unknown = true;
        for out in [
            render_notes(std::slice::from_ref(&n), false),
            render_get(&Some(n.clone()), false),
        ] {
            assert!(out.contains("[quarantined]") && out.contains("legacy unknown origin"));
        }
        n.legacy_unknown = false;
        let out = render_get(&Some(n), false);
        assert!(out.contains("unverified origin") && !out.contains("quarantined"));
    }

    #[test]
    fn abstaining_recall_is_distinguishable_from_empty_in_both_modes() {
        // Vikunja #62: ABSTAIN (the gate refused a weak match) must render
        // differently from an honestly-empty result set, in JSON (machine
        // consumers read `abstained`) and human text alike.
        let json = render_recall_abstained(&rb_types::AbstainReason::BelowThreshold, true);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["abstained"], "below_threshold");
        assert_eq!(
            parsed["results"].as_array().unwrap().len(),
            0,
            "no results ride an abstention"
        );

        let human = render_recall_abstained(&rb_types::AbstainReason::BelowThreshold, false);
        assert!(human.contains("abstained"), "human refusal: {human}");
        // And distinct from the plain empty-state wording.
        assert_ne!(human, render_recall(&[], false));
        assert!(!human.contains("retry"));
        let outage = rb_types::AbstainReason::DegradedBackend;
        let json = render_recall_abstained(&outage, true);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json).unwrap(),
            serde_json::json!({"abstained":"degraded_backend", "results":[]})
        );
        let human = render_recall_abstained(&outage, false);
        assert!(human.contains("degraded_backend") && human.contains("retry"));
    }
    #[test]
    fn json_recall_is_parseable_array() {
        let n = note("body", 5);
        let results = vec![SearchResult {
            memory: n,
            score: 0.5,
            channels: rb_types::ChannelHits::default(),
            channel_scores: None,
            stale: false,
            stale_reason: None,
            dependency_review: false,
        }];
        let out = render_recall(&results, true);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(parsed.is_array());
        assert_eq!(parsed[0]["score"].as_f64().unwrap(), 0.5);
    }

    #[test]
    fn human_recall_empty_has_guidance() {
        // W1.3: the CLI empty state mirrors the rb-mcp hint wording.
        let out = render_recall(&[], false);
        assert_eq!(out, "No stored memories match.");
        // JSON mode keeps the raw wire shape: an empty array, no hint object.
        let json_out = render_recall(&[], true);
        let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        assert!(parsed.as_array().map(Vec::is_empty).unwrap_or(false));
    }

    #[test]
    fn human_list_shows_each_note() {
        let notes = vec![note("alpha", 7), note("beta", 3)];
        let out = render_notes(&notes, false);
        assert!(out.contains("alpha"));
        assert!(out.contains("beta"));
    }

    #[test]
    fn json_list_is_parseable_array() {
        let notes = vec![note("alpha", 7)];
        let out = render_notes(&notes, true);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed[0]["content"].as_str().unwrap(), "alpha");
    }

    #[test]
    fn batch_remembered_renders_count_in_both_modes() {
        assert_eq!(render_batch_remembered(3, true), "{\"count\":3}");
        assert_eq!(render_batch_remembered(3, false), "Remembered 3 memories");
        // A zero count still renders a valid, truthful object (empty-stdin no-op).
        assert_eq!(render_batch_remembered(0, true), "{\"count\":0}");
        assert_eq!(render_batch_remembered(0, false), "Remembered 0 memories");
        // JSON mode is a parseable object carrying the inserted count.
        let parsed: serde_json::Value =
            serde_json::from_str(&render_batch_remembered(500, true)).unwrap();
        assert_eq!(parsed["count"].as_u64().unwrap(), 500);
    }

    #[test]
    fn import_plan_renders_items_in_both_modes() {
        let items = vec![ImportItem {
            choice_key: None,
            legacy_unknown: false,
            summary: "Use SQLite".to_string(),
            content: "Use SQLite for local-first storage".to_string(),
            memory_type: MemoryType::ArchitectureDecision,
            importance: 8,
            source: "docs/adr.md".to_string(),
            tags: Vec::new(),
            anchors: Vec::new(),
            human_curated: false,
        }];

        let human = render_import_plan(&items, false);
        assert!(human.contains("Use SQLite"), "summary shown: {human}");

        let json = render_import_plan(&items, true);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["planned"].as_u64().unwrap(), 1);
        assert_eq!(
            parsed["items"][0]["type"].as_str().unwrap(),
            "architecture_decision"
        );
    }

    #[test]
    fn import_plan_redacts_preview_metadata() {
        let token = format!("sk-proj-{}", "A".repeat(40));
        let items = vec![ImportItem {
            choice_key: None,
            legacy_unknown: false,
            summary: format!("token {token}"),
            content: "not rendered".to_string(),
            memory_type: MemoryType::Insight,
            importance: 5,
            source: format!("docs/{token}.md"),
            tags: Vec::new(),
            anchors: Vec::new(),
            human_curated: false,
        }];

        let human = render_import_plan(&items, false);
        assert!(
            !human.contains(&token),
            "human preview leaked token: {human}"
        );
        assert!(human.contains("[REDACTED:model-api-key]"), "{human}");

        let json = render_import_plan(&items, true);
        assert!(!json.contains(&token), "json preview leaked token: {json}");
        assert!(json.contains("[REDACTED:model-api-key]"), "{json}");
    }

    #[test]
    fn import_result_includes_undo_hint_only_for_written_batches() {
        let written = render_import_result(
            "import-abc",
            ImportCounts {
                new: 2,
                skipped_duplicate: 1,
                ..Default::default()
            },
            false,
            false,
        );
        assert!(written.contains("init --undo import-abc"));

        let dry_run = render_import_result(
            "import-abc",
            ImportCounts {
                new: 2,
                ..Default::default()
            },
            true,
            false,
        );
        assert!(!dry_run.contains("--undo"));
    }

    #[test]
    fn import_undo_and_batches_render_parseable_json() {
        let undo = render_import_undo("import-abc", UndoCounts { deleted: 2 }, true);
        let parsed: serde_json::Value = serde_json::from_str(&undo).unwrap();
        assert_eq!(parsed["deleted"].as_u64().unwrap(), 2);

        let batches = render_import_batches(
            &[BatchInfo {
                id: "import-abc".to_string(),
                count: 2,
            }],
            true,
        );
        let parsed: serde_json::Value = serde_json::from_str(&batches).unwrap();
        assert_eq!(
            parsed["batches"][0]["batch"].as_str().unwrap(),
            "import-abc"
        );
    }

    #[test]
    fn render_get_some_and_none() {
        let n = note("body", 5);
        let some = render_get(&Some(n.clone()), false);
        assert!(some.contains("body"));
        let none = render_get(&None, false);
        assert!(none.to_lowercase().contains("not found"));
        let json_none = render_get(&None, true);
        assert_eq!(json_none.trim(), "null");
    }

    #[test]
    fn render_surfaces_anchors_on_get_and_notes() {
        // ANC-4: `graph <id>`/`list`/`get` list a memory's anchors.
        let mut n = note("anchored body", 5);
        n.anchors = vec![
            rb_types::MemoryAnchor::parse_file_spec("src/a.rs:3-9").unwrap(),
            rb_types::MemoryAnchor::new(rb_types::AnchorKind::Symbol, "Foo::bar").unwrap(),
        ];
        let got = render_get(&Some(n.clone()), false);
        assert!(
            got.contains("anchors: file:src/a.rs:3-9, symbol:Foo::bar"),
            "{got}"
        );

        let listed = render_notes(&[n], false);
        assert!(
            listed.contains("[anchors: file:src/a.rs:3-9, symbol:Foo::bar]"),
            "{listed}"
        );

        // Anchor-less notes render exactly as before (no empty suffix).
        let plain = render_notes(&[note("plain", 5)], false);
        assert!(!plain.contains("anchors"), "{plain}");
    }

    #[test]
    fn human_get_marks_contested_note() {
        // The get read path must also surface the contested marker (Feature C).
        let mut n = note("body", 5);
        n.contested = true;
        let out = render_get(&Some(n), false);
        assert!(out.contains("[contested]"), "get marks contested: {out}");
    }

    #[test]
    fn delete_json_is_parseable() {
        let out = render_deleted(true);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["deleted"].as_bool(), Some(true));
        assert_eq!(render_deleted(false), "Deleted");
    }

    #[test]
    fn feedback_renders_confidence_in_both_modes() {
        let json = render_feedback(0.4, true);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!((parsed["confidence"].as_f64().unwrap() - 0.4).abs() < 1e-6);
        assert!(render_feedback(0.4, false).contains("0.40"));
    }

    fn sample_stats() -> rb_types::MemoryStats {
        rb_types::MemoryStats {
            namespace: "project:rusty-brain".to_string(),
            window_days: 30,
            db_path: "/tmp/rb.db".to_string(),
            db_file_identity: Some((1, 42)),
            live: 42,
            archived: 3,
            vectors: 42,
            wal_bytes: 12_288,
            db_embedding_model: Some("deterministic".to_string()),
            feedback: rb_types::FeedbackTotals {
                helpful: 5,
                wrong: 1,
                stale: 2,
            },
            total_accesses: 120,
            accessed_in_window: 7,
            top_recalled: vec![rb_types::TopRecalled {
                id: rb_types::MemoryId::new(),
                access_count: 9,
            }],
            never_recalled_live: 12,
            contested: 1,
            low_confidence_live: 2,
            created_per_day: vec![rb_types::GrowthBucket {
                day: "2026-07-10".to_string(),
                count: 2,
            }],
            reembed_pending: 3,
            retention_eligible: Some(4),
            last_forget_at: Some(1_700_000_000),
        }
    }

    fn review_pair_plan() -> rb_types::ReviewPlan {
        let a = rb_types::ReviewMember {
            id: rb_types::MemoryId::new(),
            summary: "left side with key sk-abc123def456ghi789jkl012mno".to_string(),
            importance: 5,
            confidence: 0.9,
            created_at: 1_700_000_000,
            age_days: 12,
            last_accessed_at: None,
            origin_source: Some("cli".to_string()),
            origin_user: None,
            human_curated: false,
        };
        let b = rb_types::ReviewMember {
            id: rb_types::MemoryId::new(),
            summary: "right side".to_string(),
            importance: 7,
            confidence: 0.4,
            created_at: 1_700_000_000,
            age_days: 3,
            last_accessed_at: Some(1_710_000_000),
            origin_source: Some("hook".to_string()),
            origin_user: None,
            human_curated: false,
        };
        let key = rb_types::review_item_key(
            rb_types::ReviewReason::NearDuplicate,
            &[a.id.clone(), b.id.clone()],
        );
        rb_types::ReviewPlan {
            items: vec![rb_types::ReviewItem {
                key: key.clone(),
                reason: rb_types::ReviewReason::NearDuplicate,
                members: vec![a, b],
                similarity: Some(0.97),
                drift: Vec::new(),
                dependencies: Vec::new(),
                more_dependencies: 0,
            }],
            totals: rb_types::ReviewTotals {
                contradictions: 0,
                near_duplicates: 1,
                low_confidence: 2,
                stale_never_recalled: 3,
                anchor_changed: 0,
                dependency_changed: 0,
                snoozed: 4,
            },
            policy: Some(rb_types::ReviewPolicy::AutoMergeDups),
            planned: vec![rb_types::PlannedResolution {
                key,
                action: rb_types::ReviewAction::Merge,
            }],
            truncated: true,
        }
    }

    #[test]
    fn dependency_items_name_the_dependency_and_the_event_redacted() {
        let mut plan = review_pair_plan();
        let dependency = rb_types::MemoryId::new();
        let item = &mut plan.items[0];
        item.reason = rb_types::ReviewReason::DependencyChanged;
        item.members.truncate(1);
        item.similarity = None;
        item.dependencies = vec![rb_types::DependencyEvent {
            id: dependency.clone(),
            event: rb_types::DependencyEventKind::MarkedWrong,
            purged: false,
            at: 1_700_000_000,
            summary: "the old decision, key sk-abc123def456ghi789jkl012mno".to_string(),
            seq: 12,
        }];
        item.more_dependencies = 3;
        plan.totals.dependency_changed = 1;
        plan.policy = None;
        plan.planned.clear();

        let out = render_review_plan(&plan, false);
        assert!(out.contains("dependency retired or disputed"), "{out}");
        assert!(
            out.contains(&format!("depends on {dependency} (marked wrong")),
            "{out}"
        );
        assert!(out.contains("dependency-changed 1"), "{out}");
        assert!(out.contains("and 3 more"), "{out}");
        assert!(!out.contains("sk-abc123"), "summaries are redacted: {out}");
        let json = render_review_plan(&plan, true);
        assert!(json.contains("\"marked_wrong\""), "{json}");
        assert!(!json.contains("purged"));
        let event = &mut plan.items[0].dependencies[0];
        event.summary.clear();
        event.event = rb_types::DependencyEventKind::Archived;
        event.purged = true;
        assert!(render_review_plan(&plan, false).contains("(purged "));
        let json = render_review_plan(&plan, true);
        assert!(json.contains("\"purged\": true"));
        assert!(!json.contains("sk-abc123"), "{json}");
    }

    #[test]
    fn review_plan_renders_both_sides_with_redacted_summaries() {
        let plan = review_pair_plan();
        let out = render_review_plan(&plan, false);
        // Both sides render what the human decision needs (REV-1).
        assert!(out.contains("near-duplicate"), "{out}");
        assert!(out.contains("similarity 0.97"), "{out}");
        assert!(out.contains("imp 5"), "{out}");
        assert!(out.contains("conf 0.90"), "{out}");
        assert!(out.contains("age 12d"), "{out}");
        assert!(out.contains("[cli]"), "{out}");
        // The queue trend totals are visible.
        assert!(out.contains("low-confidence 2"), "{out}");
        assert!(out.contains("snoozed 4"), "{out}");
        // The policy's planned action is announced per item.
        assert!(out.contains("auto-merge-dups"), "{out}");
        assert!(out.contains("merge"), "{out}");
        // Truncation is a visible re-run hint.
        assert!(out.contains("truncated"), "{out}");
        // W2.4: stored summaries pass through the shared redactor.
        assert!(!out.contains("sk-abc123def456ghi789jkl012mno"), "{out}");
        assert!(out.contains("REDACTED"), "{out}");

        let empty = rb_types::ReviewPlan::default();
        let out = render_review_plan(&empty, false);
        assert!(out.contains("nothing needs review"), "{out}");
    }

    #[test]
    fn review_plan_json_redacts_summaries_like_sibling_renderers() {
        // W2.4 consistency (the PR #60 forget-plan fix): the JSON branch
        // must never leak a secret the human branch redacts.
        let plan = review_pair_plan();
        let json_out = render_review_plan(&plan, true);
        assert!(
            !json_out.contains("sk-abc123def456ghi789jkl012mno"),
            "JSON review listing must redact summaries: {json_out}"
        );
        assert!(json_out.contains("REDACTED"), "{json_out}");
        let parsed: rb_types::ReviewPlan = serde_json::from_str(&json_out).unwrap();
        assert_eq!(parsed.items.len(), 1);
        assert_eq!(parsed.totals, plan.totals);
        assert_eq!(parsed.planned.len(), 1);
    }

    #[test]
    fn review_outcome_failure_is_rendered_in_both_modes() {
        let outcome = rb_types::ReviewOutcome {
            policy: Some(rb_types::ReviewPolicy::AutoMergeDups),
            merged: 2,
            skipped: 1,
            total_items: 4,
            failure: Some("merge of near_duplicate:a:b failed: injected".to_string()),
            ..Default::default()
        };
        let human = render_review_outcome(&outcome, false);
        assert!(human.contains("merged=2"), "{human}");
        assert!(human.contains("skipped=1"), "{human}");
        assert!(human.contains("FAILED partway"), "{human}");
        assert!(human.contains("injected"), "{human}");

        let parsed: rb_types::ReviewOutcome =
            serde_json::from_str(&render_review_outcome(&outcome, true)).unwrap();
        assert_eq!(parsed, outcome);
    }

    #[test]
    fn review_resolution_renders_the_effect() {
        let merged = rb_types::MemoryId::new();
        let res = rb_types::ReviewResolution {
            key: "near_duplicate:a:b".to_string(),
            action: "merge".to_string(),
            merged_into: Some(merged.clone()),
            ..Default::default()
        };
        let out = render_review_resolution(&res, false);
        assert!(out.contains("merge"), "{out}");
        assert!(out.contains(&merged.to_string()), "{out}");

        let snoozed = rb_types::ReviewResolution {
            key: "low_confidence:x".to_string(),
            action: "snooze".to_string(),
            snoozed_until: Some(1_800_000_000),
            ..Default::default()
        };
        let out = render_review_resolution(&snoozed, false);
        assert!(out.contains("snoozed until"), "{out}");

        let parsed: rb_types::ReviewResolution =
            serde_json::from_str(&render_review_resolution(&res, true)).unwrap();
        assert_eq!(parsed, res);
    }

    #[test]
    fn human_stats_reports_the_low_confidence_gauge() {
        // The review-queue trend (PRD 2026-07-02 REV-4) is visible in stats.
        let out = render_stats(&sample_stats(), "deterministic", true, false);
        assert!(out.contains("low confidence: 2"), "{out}");
    }

    #[test]
    fn human_stats_reports_retention_gauges_when_present() {
        // RET-4: eligible-forgetting count and last-forget run are visible in
        // the human rendering; absent gauges (no policy / never swept) leave
        // no confusing zero lines.
        let stats = sample_stats();
        let out = render_stats(&stats, "deterministic", true, false);
        assert!(out.contains("retention: 4 eligible"), "{out}");
        assert!(out.contains("last forget"), "{out}");

        let mut bare = sample_stats();
        bare.retention_eligible = None;
        bare.last_forget_at = None;
        let out = render_stats(&bare, "deterministic", true, false);
        assert!(!out.contains("retention:"), "{out}");
    }

    #[test]
    fn forget_plan_renders_reasons_and_redacts_summaries() {
        let plan = rb_types::ForgetPlan {
            mode: rb_types::ForgetMode::Apply,
            candidates: vec![rb_types::ForgetCandidate {
                id: rb_types::MemoryId::new(),
                summary: "old note with key sk-abc123def456ghi789jkl012mno".to_string(),
                created_at: 1_700_000_000,
                age_days: 60,
                importance: 2,
                base_importance: 3,
                last_accessed_at: None,
                archived: false,
                rule: rb_types::ForgetRule::MaxAge,
            }],
            total_eligible: 5,
        };
        let out = render_forget_plan(&plan, false);
        assert!(out.contains("archive 1 of 5 eligible"), "{out}");
        assert!(out.contains("imp 2/3"), "{out}");
        assert!(out.contains("age 60d"), "{out}");
        assert!(out.contains("never recalled"), "{out}");
        assert!(out.contains("max_age_days"), "{out}");
        // Summaries pass through the shared redactor: a stored secret must
        // not leak via a dry-run listing.
        assert!(!out.contains("sk-abc123def456ghi789jkl012mno"), "{out}");

        let empty = rb_types::ForgetPlan::default();
        assert!(render_forget_plan(&empty, false).contains("nothing eligible"));

        let json_out = render_forget_plan(&plan, true);
        let parsed: rb_types::ForgetPlan = serde_json::from_str(&json_out).unwrap();
        // Structure round-trips; the summary comes back REDACTED (W2.4 —
        // pinned separately in the JSON-redaction test).
        assert_eq!(parsed.total_eligible, plan.total_eligible);
        assert_eq!(parsed.candidates.len(), 1);
        assert_eq!(parsed.candidates[0].id, plan.candidates[0].id);
        assert_eq!(
            parsed.candidates[0].summary,
            redact(&plan.candidates[0].summary)
        );
    }

    #[test]
    fn forget_plan_json_redacts_summaries_like_sibling_renderers() {
        // PR #60 review (Copilot): the JSON branch must not leak a stored
        // secret that the human branch redacts — W2.4 consistency across
        // every renderer.
        let plan = rb_types::ForgetPlan {
            mode: rb_types::ForgetMode::Apply,
            candidates: vec![rb_types::ForgetCandidate {
                id: rb_types::MemoryId::new(),
                summary: "note with key sk-abc123def456ghi789jkl012mno".to_string(),
                created_at: 1_700_000_000,
                age_days: 60,
                importance: 2,
                base_importance: 3,
                last_accessed_at: None,
                archived: false,
                rule: rb_types::ForgetRule::MaxAge,
            }],
            total_eligible: 1,
        };
        let json_out = render_forget_plan(&plan, true);
        assert!(
            !json_out.contains("sk-abc123def456ghi789jkl012mno"),
            "JSON dry-run must redact summaries: {json_out}"
        );
        assert!(json_out.contains("REDACTED"), "{json_out}");
    }

    #[test]
    fn forget_empty_confirmation_preview_is_not_a_cleanup_receipt() {
        let plan = rb_types::ForgetPlan {
            mode: rb_types::ForgetMode::Hard,
            ..Default::default()
        };
        let text = render_forget_plan(&plan, false);
        assert!(text.contains("No cleanup attempted") && text.contains("--retry-cleanup"));
    }

    #[test]
    fn forget_outcome_failure_is_rendered_in_both_modes() {
        // PR #60 review (HIGH): a partial pass must be visible — the counts
        // that committed AND the failure that stopped it.
        let outcome = rb_types::ForgetOutcome {
            mode: rb_types::ForgetMode::Hard,
            archived: 0,
            purged: 2,
            skipped: 1,
            total_eligible: 5,
            remaining: 3,
            failure: Some("purge of abc failed: injected".to_string()),
            ..Default::default()
        };
        let human = render_forget_outcome(&outcome, false);
        assert!(human.contains("unverified") && human.contains("--retry-cleanup"));
        assert!(human.contains("purged=2"), "{human}");
        assert!(human.contains("skipped=1"), "{human}");
        assert!(
            human.contains("FAILED") && human.contains("injected"),
            "partial failure must be loud: {human}"
        );
        let parsed: rb_types::ForgetOutcome =
            serde_json::from_str(&render_forget_outcome(&outcome, true)).unwrap();
        assert_eq!(
            parsed.failure.as_deref(),
            Some("purge of abc failed: injected")
        );
    }

    #[test]
    fn forget_outcome_renders_counts_in_both_modes() {
        let outcome = rb_types::ForgetOutcome {
            mode: rb_types::ForgetMode::Hard,
            archived: 0,
            purged: 2,
            skipped: 0,
            total_eligible: 3,
            remaining: 1,
            failure: None,
            ..Default::default()
        };
        let out = render_forget_outcome(&outcome, false);
        assert!(out.contains("hard"), "{out}");
        assert!(out.contains("purged=2"), "{out}");
        assert!(out.contains("skipped=0"), "{out}");
        assert!(out.contains("remaining=1"), "{out}");
        let parsed: rb_types::ForgetOutcome =
            serde_json::from_str(&render_forget_outcome(&outcome, true)).unwrap();
        assert_eq!(parsed, outcome);
    }

    #[test]
    fn human_stats_shows_value_signals_and_low_n_caveat() {
        let stats = sample_stats();
        let out = render_stats(&stats, "deterministic", true, false);
        assert!(out.contains("project:rusty-brain"), "namespace: {out}");
        assert!(out.contains("30"), "window: {out}");
        assert!(out.contains("42"), "live count: {out}");
        assert!(out.contains("5 helpful"), "feedback counts: {out}");
        assert!(out.contains("1 wrong"), "{out}");
        assert!(out.contains("2 stale"), "{out}");
        assert!(out.contains("net +2"), "net trend: {out}");
        assert!(out.contains("12"), "never recalled: {out}");
        assert!(out.contains(&stats.top_recalled[0].id.to_string()), "{out}");
        assert!(out.contains("2026-07-10"), "growth bucket: {out}");
        // 8 total events < 10: raw counts get a low-N caveat, not a confident
        // ratio (PRD risk mitigation).
        assert!(
            out.contains("low") || out.contains("few"),
            "low-N caveat: {out}"
        );
        // Counts and ids only — never memory content.
        assert!(!out.contains("content"), "{out}");
    }

    #[test]
    fn human_stats_without_feedback_says_so() {
        let mut stats = sample_stats();
        stats.feedback = rb_types::FeedbackTotals::default();
        let out = render_stats(&stats, "deterministic", true, false);
        assert!(
            out.to_lowercase().contains("no feedback"),
            "empty-feedback state must be explicit: {out}"
        );
    }

    #[test]
    fn json_stats_is_parseable_and_carries_daemon_fields() {
        let stats = sample_stats();
        let out = render_stats(&stats, "deterministic", true, true);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["stats"]["live"].as_u64(), Some(42));
        assert_eq!(parsed["stats"]["feedback"]["helpful"].as_u64(), Some(5));
        assert_eq!(parsed["stats"]["feedback"]["net"].as_i64(), Some(2));
        assert_eq!(parsed["provider_model"].as_str(), Some("deterministic"));
        assert_eq!(parsed["writer_alive"].as_bool(), Some(true));
    }

    fn sample_history() -> rb_types::MemoryHistory {
        let old_id = rb_types::MemoryId::new();
        let new_id = rb_types::MemoryId::new();
        let rival_id = rb_types::MemoryId::new();
        let now = chrono::Utc::now();
        rb_types::MemoryHistory {
            namespace: "project:rusty-brain".to_string(),
            depth: 100,
            chain_limit: 200,
            edge_limit: 200,
            chain: vec![
                rb_types::HistoryEntry {
                    id: old_id.clone(),
                    summary: "we use rabbitmq".to_string(),
                    importance: 7,
                    confidence: 1.0,
                    created_at: now - chrono::Duration::days(3),
                    archived: true,
                    archived_at: None,
                    contested: false,
                    current: false,
                    is_target: false,
                    superseded_by: Some(new_id.clone()),
                    predecessors: Vec::new(),
                    evidence: None,
                    origin_user: Some("alice".to_string()),
                    origin_host: None,
                    origin_agent: None,
                    origin_source: Some("cli".to_string()),
                },
                rb_types::HistoryEntry {
                    id: new_id.clone(),
                    summary: "we use kafka".to_string(),
                    importance: 8,
                    confidence: 0.9,
                    created_at: now,
                    archived: false,
                    archived_at: None,
                    contested: true,
                    current: true,
                    is_target: true,
                    superseded_by: None,
                    predecessors: vec![old_id],
                    evidence: Some(rb_types::HistoryEvidence {
                        content: "Use Kafka for new services, except the legacy bridge remains on RabbitMQ.".to_string(),
                        context: "The bridge migration is not complete; do not change its broker yet.".to_string(),
                        keywords: vec!["kafka".to_string()],
                        tags: vec!["decision".to_string()],
                        memory_type: Some(rb_types::MemoryType::ArchitectureDecision),
                        updated_at: Some(now),
                        last_accessed_at: Some(now),
                        related_files: vec!["src/events.rs".to_string()],
                        origin_channel: Some(rb_types::WriteChannel::Cli),
                        session_id: Some("session-42".to_string()),
                        anchors: vec![rb_types::MemoryAnchor {
                            file_hash: None, range_hash: None,
                            kind: rb_types::AnchorKind::File,
                            value: "src/events.rs".to_string(),
                            start_line: Some(12),
                            end_line: Some(18),
                        }],
                        trust_class: rb_types::TrustClass::HumanConfirmed,
                        human_curated: true,
                        legacy_unknown: false,
                        source_status: rb_types::HistorySourceStatus::RecordedUnverified,
                    }),
                    origin_user: Some("bob".to_string()),
                    origin_host: Some("devbox".to_string()),
                    origin_agent: Some("codex".to_string()),
                    origin_source: Some("cli".to_string()),
                },
            ],
            edges: vec![rb_types::HistoryEdge {
                link_type: rb_types::LinkType::Contradicts,
                local: new_id,
                other: rival_id,
                outbound: false,
                reason: "bench results disagree".to_string(),
                other_summary: "kafka too slow for us".to_string(),
                other_confidence: 0.6,
                other_contested: true,
                created_at: now,
            }],
            cycle_detected: false,
            truncated: false,
        }
    }

    #[test]
    fn human_history_escapes_controls_without_changing_json_evidence() {
        let mut history = sample_history();
        let payload = "\u{1b}[2J\u{1b}[HFORGED\rpolicy\n\u{7}";
        history.namespace = payload.to_string();
        for entry in &mut history.chain {
            entry.summary = payload.to_string();
            entry.origin_user = Some(payload.to_string());
            entry.origin_host = Some(payload.to_string());
            entry.origin_agent = Some(payload.to_string());
            entry.origin_source = Some(payload.to_string());
        }
        let evidence = history.chain[1].evidence.as_mut().unwrap();
        evidence.content = format!("{}{}", "a".repeat(160), payload);
        evidence.context = payload.to_string();
        evidence.session_id = Some(payload.to_string());
        evidence.anchors[0].value = payload.to_string();
        evidence.related_files = vec![payload.to_string()];
        evidence.keywords = vec![payload.to_string()];
        evidence.tags = vec![payload.to_string()];
        history.edges[0].reason = payload.to_string();
        history.edges[0].other_summary = payload.to_string();

        let human = render_history(&history, false);
        assert!(!human.chars().any(|c| c.is_control() && c != '\n'));
        assert!(!human.contains("policy\n"));
        assert!(human.contains("\\u{1b}[2J\\u{1b}[HFORGED\\rpolicy\\n\\u{7}"));
        let json = render_history(&history, true);
        assert!(!json.contains('\u{1b}'));
        let decoded: rb_types::MemoryHistory = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, history);
    }

    #[test]
    fn human_history_marks_current_superseded_contested_and_target() {
        let history = sample_history();
        let out = render_history(&history, false);
        assert!(out.contains("project:rusty-brain"), "namespace: {out}");
        assert!(out.contains("2 versions"), "chain length: {out}");
        assert!(out.contains("[superseded]"), "archived marker: {out}");
        assert!(out.contains("[current]"), "current-truth marker: {out}");
        assert!(out.contains("[contested]"), "contested marker: {out}");
        assert!(out.contains("->"), "target arrow: {out}");
        assert!(out.contains("we use rabbitmq"), "old summary: {out}");
        assert!(out.contains("we use kafka"), "new summary: {out}");
        assert!(out.contains("3d ago"), "age marker: {out}");
        assert!(out.contains("by alice via cli"), "provenance: {out}");
        // The contradiction renders under its chain member with the far
        // memory's summary and the edge reason (acceptance criterion).
        assert!(out.contains("contradicted by"), "edge verb: {out}");
        assert!(out.contains("kafka too slow for us"), "far summary: {out}");
        assert!(out.contains("bench results disagree"), "edge reason: {out}");
        assert!(!out.contains("truncated"), "no truncation note: {out}");
    }

    #[test]
    fn human_history_exposes_target_evidence_and_followable_chain_ids() {
        let history = sample_history();
        let old_id = history.chain[0].id.to_string();
        let new_id = history.chain[1].id.to_string();
        let out = render_history(&history, false);
        assert!(out
            .contains("Use Kafka for new services, except the legacy bridge remains on RabbitMQ."));
        assert!(out.contains("The bridge migration is not complete; do not change its broker yet."));
        assert!(out.contains(&format!("successor: {new_id}")));
        assert!(out.contains(&format!("predecessors (visible): {old_id}")));
        assert!(out.contains("channel=cli"));
        assert!(out.contains("producer: user=bob"));
        assert!(out.contains("host=devbox"));
        assert!(out.contains("agent=codex"));
        assert!(out.contains("source=cli"));
        assert!(out.contains("trust: human_confirmed"));
        assert!(out.contains("human-curated: yes"));
        assert!(out.contains("not fetched or validated"));
        assert!(out.contains("src/events.rs"));
        assert!(out.contains("session-42"));
        assert!(out.contains("created:"));
        assert!(out.contains("updated:"));
        assert!(out.contains("last accessed:"));
    }

    #[test]
    fn human_history_distinguishes_quarantined_history_from_new_unverified_origin() {
        let mut history = sample_history();
        history.chain[1].origin_source = None;
        let evidence = history.chain[1].evidence.as_mut().unwrap();
        evidence.origin_channel = None;
        evidence.human_curated = true;
        evidence.legacy_unknown = true;
        let historical = render_history(&history, false);
        assert!(historical.contains("[quarantined: legacy unknown origin]"));
        assert!(historical.contains("human-curated: yes"));
        history.chain[1].evidence.as_mut().unwrap().legacy_unknown = false;
        let unverified = render_history(&history, false);
        assert!(unverified.contains("unverified origin (new identity-less write"));
        assert!(!unverified.contains("[quarantined: legacy unknown origin]"));
    }

    #[test]
    fn human_history_marks_legacy_source_unavailable() {
        let mut history = sample_history();
        let target = &mut history.chain[1];
        target.origin_user = None;
        target.origin_host = None;
        target.origin_agent = None;
        target.origin_source = None;
        let evidence = target.evidence.as_mut().unwrap();
        evidence.anchors.clear();
        evidence.related_files.clear();
        evidence.session_id = None;
        evidence.origin_channel = None;
        evidence.source_status = rb_types::HistorySourceStatus::Unavailable;

        let out = render_history(&history, false);
        assert!(out.contains("source status: unavailable (no stored source locator)"));
        assert!(out.contains(
            "producer: user=unavailable, host=unavailable, agent=unavailable, source=unavailable, channel=unavailable"
        ));
        assert!(out.contains("related files: []; anchors: none"));
    }

    #[test]
    fn human_history_marks_missing_legacy_evidence_unavailable() {
        let mut history = sample_history();
        history.chain[1].evidence = None;
        let out = render_history(&history, false);
        assert!(out.contains("target detail/provenance unavailable"));
        assert!(out.contains("source status unavailable"));
    }

    #[test]
    fn human_history_renders_current_until_only_when_archived_at_is_known() {
        // Vikunja #102: an older daemon sends no archived_at — claim nothing.
        let mut history = sample_history();
        assert!(!render_history(&history, false).contains("current until"));
        history.chain[0].archived_at = chrono::DateTime::from_timestamp(1_785_542_400, 0);
        let out = render_history(&history, false);
        assert!(out.contains("current until 2026-08-01T00:00:00Z"), "{out}");
        let json: serde_json::Value =
            serde_json::from_str(&render_history(&history, true)).unwrap();
        assert_eq!(json["chain"][0]["archived_at"], "2026-08-01T00:00:00Z");
        assert!(json["chain"][1].get("archived_at").is_none());
    }

    #[test]
    fn as_of_list_states_its_basis_and_cursor() {
        let t = chrono::DateTime::from_timestamp(1_786_752_000, 0).unwrap();
        let cursor = rb_types::AsOfCursor {
            created_at: chrono::DateTime::from_timestamp(1_785_542_400, 0).unwrap(),
            memory_id: rb_types::MemoryId::new(),
        };
        let page = rb_types::AsOfPage::recorded(t, Some(cursor.clone()));
        let notes = vec![MemoryNote::new(
            rb_types::Namespace::Global,
            "Use Linear fusion".into(),
            rb_types::MemoryType::ArchitectureDecision,
            6,
        )];
        let human = render_as_of_list(&notes, &page, false);
        assert!(
            human.contains("As recorded at 2026-08-15T00:00:00Z"),
            "{human}"
        );
        assert!(human.contains("temporal basis: recorded; precision: second"));
        assert!(
            human.contains("metadata (summary, tags, importance, confidence) is the current value")
        );
        assert!(human.contains("purged rows never appear"));
        assert!(human.contains("Use Linear fusion"));
        assert!(
            human.contains(&format!("--after {}", cursor.to_token())),
            "{human}"
        );

        let json: serde_json::Value =
            serde_json::from_str(&render_as_of_list(&notes, &page, true)).unwrap();
        assert_eq!(json["temporal_basis"], "recorded");
        assert_eq!(json["precision"], "second");
        assert_eq!(json["metadata"], "current");
        assert_eq!(json["truncated"], true);
        assert_eq!(json["memories"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn human_history_orders_oldest_first_with_indices() {
        let history = sample_history();
        let out = render_history(&history, false);
        let old_pos = out.find("we use rabbitmq").unwrap();
        let new_pos = out.find("we use kafka").unwrap();
        assert!(old_pos < new_pos, "oldest first: {out}");
        assert!(out.contains(" 1. "), "indexed timeline: {out}");
        assert!(out.contains(" 2. "), "indexed timeline: {out}");
    }

    #[test]
    fn human_history_notes_truncation_and_a_fully_archived_chain() {
        let mut history = sample_history();
        history.truncated = true;
        history.chain_limit = 7;
        history.edge_limit = 8;
        history.cycle_detected = true;
        history.chain[1].archived = true;
        history.chain[1].current = false;
        let out = render_history(&history, false);
        assert!(out.contains("truncated"), "truncation note: {out}");
        assert!(out.contains("applied bounds: depth=100, chain=7, edges=8"));
        assert!(out.contains("cycle detected within the bounded supersede chain"));
        assert!(
            out.contains("no current version"),
            "all-archived note: {out}"
        );
    }

    #[test]
    fn json_history_is_the_raw_payload() {
        let history = sample_history();
        let out = render_history(&history, true);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        let successor_id = history.chain[1].id.to_string();
        assert_eq!(parsed["namespace"].as_str(), Some("project:rusty-brain"));
        assert_eq!(parsed["chain"].as_array().map(Vec::len), Some(2));
        assert_eq!(parsed["chain"][1]["current"].as_bool(), Some(true));
        assert_eq!(parsed["chain"][1]["is_target"].as_bool(), Some(true));
        assert_eq!(parsed["chain"][0]["archived"].as_bool(), Some(true));
        assert_eq!(
            parsed["chain"][0]["superseded_by"].as_str(),
            Some(successor_id.as_str())
        );
        assert_eq!(parsed["chain_limit"].as_u64(), Some(200));
        assert_eq!(
            parsed["chain"][1]["evidence"]["content"].as_str(),
            Some("Use Kafka for new services, except the legacy bridge remains on RabbitMQ.")
        );
        assert_eq!(
            parsed["chain"][1]["evidence"]["source_status"].as_str(),
            Some("recorded_unverified")
        );
        assert_eq!(
            parsed["chain"][1]["evidence"]["anchors"][0]["value"].as_str(),
            Some("src/events.rs")
        );
        assert_eq!(
            parsed["chain"][1]["evidence"]["human_curated"].as_bool(),
            Some(true)
        );
        assert_eq!(
            parsed["edges"][0]["link_type"].as_str(),
            Some("Contradicts")
        );
        assert_eq!(
            parsed["edges"][0]["other_summary"].as_str(),
            Some("kafka too slow for us")
        );
        // The round trip back into the typed payload is lossless.
        let back: rb_types::MemoryHistory = serde_json::from_str(&out).unwrap();
        assert_eq!(back, history);
    }

    #[test]
    fn status_renders_health_payload_in_both_modes() {
        let stats = sample_stats();
        let view = StatusView {
            contract_version: rb_proto::CONTRACT_VERSION,
            recall_channels: Some(rb_proto::RecallChannelTotals {
                recalls: 4,
                fts_hits: 9,
                vector_hits: 11,
                graph_hits: 2,
            }),
            stats: &stats,
            provider_model: "deterministic",
            writer_alive: true,
            db_file_mode: Some(0o600),
        };
        let human = render_status(&view, false);
        assert!(
            human.contains(&format!("ok (contract v{})", rb_proto::CONTRACT_VERSION)),
            "{human}"
        );
        assert!(human.contains("writer: alive"), "{human}");
        assert!(human.contains("deterministic"), "{human}");
        assert!(human.contains("/tmp/rb.db"), "{human}");
        assert!(human.contains("0600"), "db file mode: {human}");
        assert!(human.contains("42 live"), "{human}");
        assert!(human.contains("3 archived"), "{human}");
        assert!(human.contains("project:rusty-brain"), "{human}");
        assert!(human.contains("recalls=4"), "{human}");

        let json = render_status(&view, true);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["ok"].as_bool(), Some(true));
        assert_eq!(
            parsed["contract_version"].as_u64(),
            Some(u64::from(rb_proto::CONTRACT_VERSION))
        );
        assert_eq!(parsed["writer_alive"].as_bool(), Some(true));
        assert_eq!(parsed["provider_model"].as_str(), Some("deterministic"));
        assert_eq!(parsed["db"]["path"].as_str(), Some("/tmp/rb.db"));
        assert_eq!(parsed["db"]["file_mode"].as_str(), Some("0600"));
        assert_eq!(parsed["db"]["wal_bytes"].as_u64(), Some(12_288));
        assert_eq!(parsed["memories"]["live"].as_u64(), Some(42));
        assert_eq!(parsed["memories"]["archived"].as_u64(), Some(3));
        assert_eq!(parsed["vectors"].as_u64(), Some(42));
        assert_eq!(parsed["namespace"].as_str(), Some("project:rusty-brain"));
        assert_eq!(parsed["recall_channels"]["recalls"].as_u64(), Some(4));
    }

    #[test]
    fn status_marks_a_dead_writer() {
        let stats = sample_stats();
        let view = StatusView {
            contract_version: rb_proto::CONTRACT_VERSION,
            recall_channels: None,
            stats: &stats,
            provider_model: "deterministic",
            writer_alive: false,
            db_file_mode: None,
        };
        let human = render_status(&view, false);
        assert!(
            human.contains("writer: DEAD"),
            "a dead writer must be loud: {human}"
        );
    }

    #[test]
    fn human_change_shows_kind_namespace_and_id() {
        use rb_proto::SubscribeItem;
        use rb_types::{ChangeKind, MemoryChanged, MemoryId, Namespace};
        let id = MemoryId::new();
        let item = SubscribeItem::Change(MemoryChanged {
            id: id.clone(),
            namespace: Namespace::Project("p".into()),
            kind: ChangeKind::Created,
            seq: Some(4),
        });
        let out = render_change(&item, false);
        assert!(out.contains("created"), "kind shown: {out}");
        assert!(out.contains("project:p"), "namespace shown: {out}");
        assert!(out.contains(&id.to_string()), "id shown: {out}");
    }

    #[test]
    fn human_lagged_shows_dropped_count() {
        use rb_proto::SubscribeItem;
        let out = render_change(&SubscribeItem::Lagged(9), false);
        assert!(out.to_lowercase().contains("lagged"), "lagged shown: {out}");
        assert!(out.contains('9'), "dropped count shown: {out}");
    }

    #[test]
    fn json_change_is_parseable_object() {
        use rb_proto::SubscribeItem;
        use rb_types::{ChangeKind, MemoryChanged, MemoryId, Namespace};
        let id = MemoryId::new();
        let item = SubscribeItem::Change(MemoryChanged {
            id: id.clone(),
            namespace: Namespace::Global,
            kind: ChangeKind::Archived,
            seq: None,
        });
        let out = render_change(&item, true);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["kind"], "Archived");
        assert_eq!(parsed["namespace"], "global");
        assert_eq!(parsed["id"], id.to_string());
    }

    #[test]
    fn json_lagged_is_parseable_object() {
        use rb_proto::SubscribeItem;
        let out = render_change(&SubscribeItem::Lagged(4), true);
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["lagged"], true);
        assert_eq!(parsed["dropped"], 4);
    }
    #[test]
    fn restore_preview_exposes_historical_quarantine_in_both_formats() {
        let item = ImportItem {
            choice_key: Some("db.engine\x1b[2J".into()),
            summary: "inspect\rbefore recovery".into(),
            content: "historic claim".into(),
            memory_type: rb_types::MemoryType::Insight,
            importance: 5,
            source: "restore:\ttest".into(),
            tags: vec![],
            anchors: vec![],
            human_curated: false,
            legacy_unknown: true,
        };
        let human = render_restore_plan(std::slice::from_ref(&item), false);
        assert!(human.contains("quarantined: legacy unknown origin"));
        assert!(human.contains(r"[choice: db.engine\u{1b}[2J]"));
        assert!(human.contains(r"inspect\rbefore recovery (restore:\ttest)"));
        assert!(!human.contains(['\x1b', '\r', '\t']));
        let json = render_restore_plan(&[item], true);
        let parsed: serde_json::Value =
            serde_json::from_str(&json).expect("valid restore preview JSON");
        assert_eq!(parsed["items"][0]["legacy_unknown"], true);
        assert_eq!(parsed["items"][0]["choice_key"], "db.engine\x1b[2J");
        assert_eq!(parsed["items"][0]["summary"], "inspect\rbefore recovery");
        assert_eq!(parsed["items"][0]["source"], "restore:\ttest");
    }

    #[test]
    fn remembered_marks_a_replay_only_in_json_and_only_when_it_is_one() {
        let id = rb_types::MemoryId::new();
        assert_eq!(
            render_remembered(&id, false, true),
            format!("{{\"id\":\"{id}\"}}")
        );
        assert_eq!(
            render_remembered(&id, true, true),
            format!("{{\"id\":\"{id}\",\"replay\":true}}")
        );
        // The human line is the same either way; the note goes to stderr.
        assert_eq!(
            render_remembered(&id, false, false),
            format!("Remembered {id}")
        );
        assert_eq!(
            render_remembered(&id, true, false),
            format!("Remembered {id}")
        );
    }
}
