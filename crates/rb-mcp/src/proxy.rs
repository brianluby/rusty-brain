//! `DaemonProxy`: the seam between the MCP adapter and the daemon. The real
//! `rb_proto::Client` implements it (in the bin); tests inject an in-memory fake.
//! Plus the pure tool-call router (`build_request`) and response mapper.

use crate::jsonrpc::{JsonRpcError, INVALID_PARAMS, METHOD_NOT_FOUND};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rb_proto::{Request, Response};
use rb_tokens::context::render_preparation;
use rb_types::{
    Decision, DecisionWrite, FeedbackKind, MemoryId, MemoryNote, MemoryType, MemoryUpdates,
    ProjectContext,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::str::FromStr;

/// The daemon-facing capability the adapter needs: send one `Request`, get one
/// `Response`. Implemented by `rb_proto::Client` (via a thin wrapper in the bin)
/// and by an in-memory fake in tests. Mirrors `Client::request`: a daemon-side
/// error is `Ok(Response::Error { .. })`; local validation and transport failures are `Err`.
/// The host must hash decision file locators before forwarding the request.
#[async_trait]
pub trait DaemonProxy: Send {
    /// Forward one request to the daemon and return its response.
    async fn call(&mut self, request: Request) -> rb_types::Result<Response>;
}

/// A tool-routing error already shaped as a JSON-RPC error (code + message).
pub type ToolError = JsonRpcError;

fn invalid(msg: impl Into<String>) -> ToolError {
    JsonRpcError::new(INVALID_PARAMS, msg.into())
}

fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("missing required string argument '{key}'")))
}

fn opt_string(args: &Value, key: &str) -> Result<Option<String>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(invalid(format!("'{key}' must be a string"))),
    }
}

/// Parse an optional array-of-strings argument. Absent or null yields an empty
/// vec; an array with any non-string element fails closed with `INVALID_PARAMS`
/// (the schema declares `items: { type: string }`, so partial coercion would be
/// silently lossy).
fn opt_string_vec(args: &Value, key: &str) -> Result<Vec<String>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(elems)) => elems
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| invalid(format!("'{key}' must be an array of strings")))
            })
            .collect(),
        Some(_) => Err(invalid(format!("'{key}' must be an array of strings"))),
    }
}

fn opt_u8(args: &Value, key: &str) -> Result<Option<u8>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| invalid(format!("'{key}' must be an integer in 0..=255"))),
    }
}

/// Parse an optional importance field (1..=10). Reuses `rb_types::validate_importance`
/// as the single source of truth for the valid range. `depth` must NOT use this;
/// use `opt_u8` instead (depth is a traversal depth, not an importance value).
fn opt_importance(args: &Value, key: &str) -> Result<Option<u8>, ToolError> {
    match opt_u8(args, key)? {
        None => Ok(None),
        Some(v) => {
            rb_types::validate_importance(v)
                .map_err(|_| invalid(format!("'{key}' must be in the range 1..=10")))?;
            Ok(Some(v))
        }
    }
}

/// Optional confidence argument: a JSON number validated against the
/// canonical 0.0..=1.0 range (`rb_types::validate_confidence` is the single
/// source of truth, mirroring `opt_importance`).
fn opt_confidence(args: &Value, key: &str) -> Result<Option<f32>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => {
            let v = n
                .as_f64()
                .ok_or_else(|| invalid(format!("'{key}' must be a number")))?
                as f32;
            rb_types::validate_confidence(v)
                .map_err(|_| invalid(format!("'{key}' must be in the range 0.0..=1.0")))?;
            Ok(Some(v))
        }
        Some(_) => Err(invalid(format!("'{key}' must be a number"))),
    }
}

const MAX_LIMIT: usize = 100;

fn opt_usize(args: &Value, key: &str, default: usize) -> Result<usize, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => match v.as_u64().and_then(|n| usize::try_from(n).ok()) {
            Some(n) if n <= MAX_LIMIT => Ok(n),
            Some(_) => Err(invalid(format!("'{key}' must be <= {MAX_LIMIT}"))),
            None => Err(invalid(format!("'{key}' must be a non-negative integer"))),
        },
    }
}

fn parse_type(args: &Value, key: &str) -> Result<Option<MemoryType>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => MemoryType::parse(s)
            .map(Some)
            .map_err(|e| invalid(format!("invalid '{key}': {e}"))),
        Some(_) => Err(invalid(format!("'{key}' must be a string"))),
    }
}

fn parse_id(args: &Value) -> Result<MemoryId, ToolError> {
    let raw = require_str(args, "id")?;
    MemoryId::from_str(raw).map_err(|e| invalid(format!("invalid memory id '{raw}': {e}")))
}

/// Optional strict boolean argument (no string/number coercion).
fn opt_bool(args: &Value, key: &str) -> Result<Option<bool>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(invalid(format!("'{key}' must be a boolean"))),
    }
}

/// Optional RFC 3339 timestamp argument.
fn opt_timestamp(args: &Value, key: &str) -> Result<Option<DateTime<Utc>>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => DateTime::parse_from_rfc3339(s)
            .map(|ts| Some(ts.with_timezone(&Utc)))
            .map_err(|e| {
                invalid(format!(
                    "'{key}' must be an RFC 3339 timestamp (e.g. 2026-07-10T12:00:00Z): {e}"
                ))
            }),
        Some(_) => Err(invalid(format!("'{key}' must be an RFC 3339 string"))),
    }
}

/// Optional `source` array, validated against the producer surfaces the daemon
/// actually stamps (fail closed on typos rather than silently matching nothing).
fn opt_sources(args: &Value, key: &str) -> Result<Vec<String>, ToolError> {
    const SOURCES: [&str; 4] = ["hook", "mcp", "cli", "job"];
    let sources = opt_string_vec(args, key)?;
    for s in &sources {
        if !SOURCES.contains(&s.as_str()) {
            return Err(invalid(format!(
                "unknown {key} '{s}': expected one of hook, mcp, cli, job"
            )));
        }
    }
    Ok(sources)
}

/// Parse the optional anchor FILTER params shared by `recall` and `list`
/// (PRD 2026-07-02 typed-code-anchors): `file` (path only — line ranges are
/// a clean error, shared rule with the CLI via
/// `rb_types::parse_file_filter`), `commit`, `symbol`. Each is a single
/// string; multiple anchor kinds compose all-of.
fn parse_anchor_filters(args: &Value) -> Result<Vec<rb_types::AnchorFilter>, ToolError> {
    let mut anchors = Vec::new();
    if let Some(spec) = opt_string(args, "file")? {
        anchors.push(rb_types::parse_file_filter(&spec).map_err(|e| invalid(e.to_string()))?);
    }
    for (key, kind) in [
        ("commit", rb_types::AnchorKind::Commit),
        ("symbol", rb_types::AnchorKind::Symbol),
    ] {
        if let Some(value) = opt_string(args, key)? {
            let filter = rb_types::AnchorFilter { kind, value };
            filter.validate().map_err(|e| invalid(e.to_string()))?;
            anchors.push(filter);
        }
    }
    Ok(anchors)
}

/// Parse the anchor CAPTURE params on `remember` (PRD 2026-07-02): `files`
/// (`PATH[:LINE[-END]]` specs), `commits`, `symbols` — optional string
/// arrays, each entry validated fail-closed.
fn parse_capture_anchors(args: &Value) -> Result<Vec<rb_types::MemoryAnchor>, ToolError> {
    let mut anchors = Vec::new();
    for spec in opt_string_vec(args, "files")? {
        anchors.push(
            rb_types::MemoryAnchor::parse_file_spec(&spec).map_err(|e| invalid(e.to_string()))?,
        );
    }
    for (key, kind) in [
        ("commits", rb_types::AnchorKind::Commit),
        ("symbols", rb_types::AnchorKind::Symbol),
    ] {
        for value in opt_string_vec(args, key)? {
            anchors.push(
                rb_types::MemoryAnchor::new(kind, &value).map_err(|e| invalid(e.to_string()))?,
            );
        }
    }
    Ok(anchors)
}

/// Parse the unified filter dimensions shared by the `recall` and `list` tools
/// (PRD 2026-07-02 search-filter parity). Does NOT read `type`/`tags` — the
/// callers route those (legacy wire slots for recall; filter fields for list).
fn parse_filter(args: &Value) -> Result<rb_types::RecallFilter, ToolError> {
    let filter = rb_types::RecallFilter {
        min_importance: opt_importance(args, "min_importance")?,
        max_importance: opt_importance(args, "max_importance")?,
        min_confidence: opt_confidence(args, "min_confidence")?,
        max_confidence: opt_confidence(args, "max_confidence")?,
        since: opt_timestamp(args, "since")?,
        until: opt_timestamp(args, "until")?,
        sources: opt_sources(args, "source")?,
        contested: opt_bool(args, "contested")?,
        state: if opt_bool(args, "archived")?.unwrap_or(false) {
            rb_types::MemoryState::Archived
        } else {
            rb_types::MemoryState::Active
        },
        anchors: parse_anchor_filters(args)?,
        ..Default::default()
    };
    // Fail fast on inverted ranges at the tool boundary (the daemon would
    // reject them anyway; INVALID_PARAMS is the better surface).
    filter.validate().map_err(|e| invalid(e.to_string()))?;
    Ok(filter)
}

/// Route a `tools/call` (tool name + JSON arguments) to an `rb_proto::Request`.
/// Unknown tools fail with `METHOD_NOT_FOUND`; bad arguments with `INVALID_PARAMS`.
pub fn build_request(name: &str, args: &Value) -> Result<Request, ToolError> {
    match name {
        "decision_write" if args.is_object() => {
            let write = DecisionWrite::<String>::deserialize(args)
                .map_err(|_| invalid("expected choice_key, content, rationale, file, request_id and optional supersedes UUID"))?
                .parse_file().map_err(|e| invalid(e.to_string()))?;
            Ok(Request::Decision(Decision::Write(write)))
        }
        "decision_write" => Err(invalid("decision_write requires an arguments object")),
        "decision_get" | "decision_impact" => {
            // The tool selects the tagged action; never accept it from arguments.
            let mut fields = args
                .as_object()
                .filter(|fields| !fields.contains_key("action"))
                .ok_or_else(|| invalid("expected an arguments object without action"))?
                .clone();
            fields.insert(
                "action".into(),
                json!(if name == "decision_get" {
                    "get"
                } else {
                    "impact"
                }),
            );
            let mut decision: Decision =
                serde_json::from_value(Value::Object(fields)).map_err(|_| {
                    invalid(format!(
                        "invalid {name} arguments; check required fields and UUIDs"
                    ))
                })?;
            decision.normalize().map_err(|e| invalid(e.to_string()))?;
            Ok(Request::Decision(decision))
        }
        "remember" => {
            let content = require_str(args, "content")?.to_owned();
            let memory_type = parse_type(args, "type")?.unwrap_or(MemoryType::Insight);
            let importance = opt_importance(args, "importance")?.unwrap_or(5);
            Ok(Request::Remember {
                choice_key: None,
                request_id: None,
                legacy_unknown: None,
                content,
                context: opt_string(args, "context")?,
                memory_type,
                importance,
                keywords: Vec::new(),
                tags: opt_string_vec(args, "tags")?,
                related_files: Vec::new(),
                // MCP-tool writes declare no explicit prior (W0.5: only hook
                // captures declare a lower one). `None` keeps the full-trust
                // 1.0 baseline and lets an enricher fill it (fix #4).
                confidence: None,
                // The MCP `remember` tool stores plainly; update-as-supersede
                // (W3.1) is driven by the hook capture path, not this tool.
                supersedes: None,
                anchors: parse_capture_anchors(args)?,
                // The MCP tool surface is agent-authored: no evidence, no
                // class — the write lands at the channel's context default
                // (`agent_attested`) like every plain tool write.
                evidence: None,
                human_curated: None,
                allow_curated_supersede: None,
            })
        }
        "recall" => Ok(Request::Recall {
            query: require_str(args, "query")?.to_owned(),
            // A single type + tags ride the LEGACY wire slots (old daemons
            // keep honoring them); the new dimensions ride the additive filter.
            memory_type: parse_type(args, "type")?,
            tags: opt_string_vec(args, "tags")?,
            limit: opt_usize(args, "limit", 10)?,
            filter: parse_filter(args)?,
        }),
        "get" => Ok(Request::Get {
            id: parse_id(args)?,
        }),
        "list" => {
            let mut filter = parse_filter(args)?;
            // List has no legacy type/tags slots — they ride the filter.
            filter.types = parse_type(args, "type")?.into_iter().collect();
            filter.tags = opt_string_vec(args, "tags")?;
            // min_importance DOES have a legacy slot; split it back out so an
            // old daemon still honors it (mirrors Client::list_filtered).
            let (min_importance, filter) = filter.split_list_legacy();
            Ok(Request::List {
                min_importance,
                limit: opt_usize(args, "limit", 20)?,
                filter,
            })
        }
        "graph" => {
            let depth = opt_u8(args, "depth")?.unwrap_or(1);
            Ok(Request::Graph {
                id: parse_id(args)?,
                depth,
            })
        }
        "update" => {
            let id = parse_id(args)?;
            // Tags absent -> leave unchanged (None); tags present -> validate the
            // whole array, failing closed on any non-string element.
            let tags = match args.get("tags") {
                None | Some(Value::Null) => None,
                Some(_) => Some(opt_string_vec(args, "tags")?),
            };
            let updates = MemoryUpdates {
                content: opt_string(args, "content")?,
                summary: opt_string(args, "summary")?,
                choice_key: None,
                importance: opt_importance(args, "importance")?,
                tags,
                context: opt_string(args, "context")?,
                confidence: opt_confidence(args, "confidence")?,
                human_curated: opt_bool(args, "human_curated")?,
            };
            Ok(Request::Update { id, updates })
        }
        "link" => {
            let from_raw = require_str(args, "from")?;
            let from = MemoryId::from_str(from_raw)
                .map_err(|e| invalid(format!("invalid memory id '{from_raw}': {e}")))?;
            let to_raw = require_str(args, "to")?;
            let to = MemoryId::from_str(to_raw)
                .map_err(|e| invalid(format!("invalid memory id '{to_raw}': {e}")))?;
            let link_type_raw = require_str(args, "type")?;
            let link_type = rb_types::LinkType::parse(link_type_raw)
                .map_err(|e| invalid(format!("invalid link type '{link_type_raw}': {e}")))?;
            // Reject the one type the engine rejects (and which the schema enum
            // already omits) at the boundary, so a hand-crafted call fails with
            // INVALID_PARAMS instead of a round-trip error.
            if link_type == rb_types::LinkType::Supersedes {
                return Err(invalid(
                    "supersedes links are created by storing a replacement memory, not by linking"
                        .to_string(),
                ));
            }
            Ok(Request::Link {
                from,
                to,
                link_type,
                reason: opt_string(args, "reason")?,
            })
        }
        "delete" => Ok(Request::Delete {
            id: parse_id(args)?,
        }),
        // Full-toolset-gated (PRD 2026-07-02 decision history): not in the
        // default advertised set, but still routable like other legacy tools.
        "history" => Ok(Request::History {
            id: parse_id(args)?,
            // The daemon clamps to its safety cap; opt_u8's 0..=255 range is
            // ample (the cap is 100) and matches the `graph.depth` parsing.
            depth: opt_u8(args, "depth")?.map(u32::from),
        }),
        "context" => Ok(Request::Context),
        "memory_feedback" => {
            let id = parse_id(args)?;
            let kind_raw = require_str(args, "kind")?;
            // Forward FeedbackKind's own guidance ("expected helpful, wrong, or
            // stale") as INVALID_PARAMS, mirroring the `link` type parse.
            let kind = FeedbackKind::parse(kind_raw).map_err(|e| invalid(e.to_string()))?;
            Ok(Request::Feedback { id, kind })
        }
        other => Err(JsonRpcError::new(
            METHOD_NOT_FOUND,
            format!("unknown tool '{other}'"),
        )),
    }
}

/// A projected MCP tool result (W3.3 token economy): compact markdown `text`
/// the model reads, the full `structured` JSON exposed separately as optional
/// `structuredContent`, and the daemon-error flag. Recall/list/context render as
/// one compact line per memory; everything else keeps the full JSON as `text`.
pub struct ToolContent {
    pub text: String,
    pub structured: Value,
    pub is_error: bool,
}

impl ToolContent {
    /// A result whose model-facing `text` is just the structured JSON
    /// stringified — for tools with no compact markdown projection (e.g.
    /// `poll_changes`, `get`, acks).
    #[must_use]
    pub fn json(structured: Value, is_error: bool) -> Self {
        let text = serde_json::to_string(&structured).unwrap_or_else(|e| {
            // Build the fallback via serde so an error string containing quotes /
            // backslashes cannot produce invalid JSON.
            json!({ "error": format!("serialize failed: {e}") }).to_string()
        });
        Self {
            text,
            structured,
            is_error,
        }
    }
}

/// Compact relative age for a memory line, e.g. `just now` / `5m ago` / `3d ago`
/// / `2w ago` / `4mo ago` / `1y ago`. Negative deltas (clock skew) read as
/// `just now`.
fn relative_age(created_at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - created_at).num_seconds().max(0);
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

/// Truncate `s` to at most `max` chars on a char boundary, appending `…` when cut.
fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// One compact markdown line with a real detail handle. Even a short summary
/// is incomplete evidence: late qualifications may live only in full detail.
/// Newlines/control chars cannot inject fake markdown structure.
fn memory_md_line(m: &MemoryNote, now: DateTime<Utc>) -> String {
    let raw = if m.summary.trim().is_empty() {
        m.content.trim()
    } else {
        m.summary.trim()
    };
    let body: String = truncate_chars(raw, 200)
        .chars()
        // Flatten every line-breaking char (ASCII controls + the Unicode
        // separators U+2028/U+2029 that `is_control` misses) so stored content
        // cannot inject a visual line break into the one-line projection.
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let contested = if m.contested { " ⚠ contested" } else { "" };
    // Vikunja #69: quarantined rows stay visible in listings (quarantine is
    // demotion from recall/injection, never silent deletion) — and the model
    // must SEE why before it reaches for one by id.
    let quarantined = if m.legacy_unknown {
        " ⛔ quarantined (legacy unknown origin)"
    } else if m.is_quarantined() {
        " ⛔ quarantined (untrusted origin)"
    } else if m.origin_channel.is_none() && m.origin_source.is_none() {
        " ⚠ unverified origin"
    } else {
        ""
    };
    format!(
        "[{}, imp {}, {}] incomplete subject: {} (id {}; get/history for full detail){}{}",
        m.memory_type.as_str(),
        m.importance,
        relative_age(m.created_at, now),
        body,
        m.id,
        contested,
        quarantined,
    )
}

/// Render memories as a numbered compact markdown list (one [`memory_md_line`]
/// per entry).
fn render_indexed<'a>(
    memories: impl IntoIterator<Item = &'a MemoryNote>,
    now: DateTime<Utc>,
) -> String {
    let mut out = String::new();
    for (i, m) in memories.into_iter().enumerate() {
        out.push_str(&format!("{}. {}\n", i + 1, memory_md_line(m, now)));
    }
    out
}

/// Recall results as a numbered compact markdown list, carrying the STALE
/// marker (Vikunja #63, PR #89 review): a commit-anchored memory whose repo
/// state moved past its anchor must be visibly stale in the model-facing
/// text — never silently injected as current — matching the UserPromptSubmit
/// injection's `[stale]` and sitting alongside the contested/quarantined
/// markers. Fixed marker text; content cannot forge it.
fn render_indexed_results(results: &[rb_types::SearchResult], now: DateTime<Utc>) -> String {
    let mut out = String::new();
    for (i, r) in results.iter().enumerate() {
        let stale = if r.stale { " ⚠ stale" } else { "" };
        // Rests on a superseded, archived or disputed memory and has not
        // been reviewed since (openspec `dependency-review`).
        let dependency = if r.dependency_review {
            " ⚠ dependency retired or disputed"
        } else {
            ""
        };
        out.push_str(&format!(
            "{}. {}{}{}\n",
            i + 1,
            memory_md_line(&r.memory, now),
            stale,
            dependency
        ));
    }
    out
}

/// Stable model-facing navigation and the complete current context payload.
pub(crate) fn context_to_content(context: &ProjectContext, notice: Option<&str>) -> ToolContent {
    ToolContent {
        text: render_preparation(Some(context), false, &[], notice)
            .unwrap_or_else(|| "no stored project context".to_string()),
        structured: json!(context),
        is_error: false,
    }
}

pub fn response_to_content(resp: Response, now: DateTime<Utc>) -> ToolContent {
    match resp {
        Response::DecisionCurrent { current } => ToolContent::json(json!(current), false),
        Response::DecisionImpact { impact } => ToolContent::json(json!(impact), false),
        Response::Remembered { id, .. } => {
            ToolContent::json(json!({ "id": id.to_string() }), false)
        }
        Response::HistoricalDuplicate { found } => {
            ToolContent::json(json!({ "found": found }), false)
        }
        // Anchor verification is a hook/CLI client pass, never an MCP tool;
        // these only render if a raw caller sends the requests.
        Response::HashedAnchors { anchors } => {
            ToolContent::json(json!({ "anchors": anchors }), false)
        }
        Response::AnchorObservationsRecorded { recorded } => {
            ToolContent::json(json!({ "recorded": recorded }), false)
        }
        // W3.3: recall renders as compact markdown (one line per hit) for the
        // model; the full results ride structuredContent. W1.3 empty state +
        // W1.6d degraded warning, and the Vikunja #62 ABSTAIN distinction
        // (refusal with a reason code ≠ an honestly-empty result set) are
        // all preserved. Projection only — no CONTRACT_VERSION bump.
        Response::Recalled {
            results,
            degraded,
            abstained,
            snapshot,
        } => {
            let text = if let Some(reason) = &abstained {
                // ABSTAIN: the refusal and its code, with wording that
                // MATCHES the code (PR #89 review) — only
                // `below_threshold` is a gate refusing a weak match;
                // `degraded_backend` is a retrieval outage and must not be
                // phrased as a finding about stored memories. Never filler.
                let why = match reason {
                    rb_types::AbstainReason::NoCandidates => {
                        "the corpus has no candidate for this query"
                    }
                    rb_types::AbstainReason::BelowThreshold => {
                        "no memory clears the calibrated abstention bar for this query"
                    }
                    rb_types::AbstainReason::FilterExcluded => {
                        "every candidate was excluded by the active filters; the query may be answerable unfiltered"
                    }
                    rb_types::AbstainReason::DegradedBackend => {
                        "retrieval was degraded (a channel failed or timed out); retry before concluding anything about the corpus"
                    }
                };
                format!("recall abstained ({reason}) — {why}")
            } else if results.is_empty() {
                let mut t = "no stored memories match".to_string();
                if degraded {
                    t.push_str(" (vector search unavailable — keyword + graph channels only)");
                }
                t
            } else {
                let mut t = render_indexed_results(&results, now);
                if degraded {
                    t.push_str(
                        "⚠ vector search unavailable (embedding provider error); \
                         keyword + graph results only\n",
                    );
                }
                t
            };
            let mut structured = if abstained.is_some() {
                json!({
                    "results": [],
                    "abstained": abstained,
                    "hint": "recall abstained; see the abstained reason code",
                })
            } else if results.is_empty() {
                json!({ "results": [], "hint": "no stored memories match" })
            } else {
                json!({ "results": results })
            };
            if let Some(snap) = &snapshot {
                if let Some(obj) = structured.as_object_mut() {
                    obj.insert("snapshot".to_string(), json!(snap));
                }
            }
            if degraded {
                if let Some(obj) = structured.as_object_mut() {
                    obj.insert(
                        "warning".to_string(),
                        json!(
                            "vector search unavailable (embedding provider error); \
                             results from keyword and graph channels only"
                        ),
                    );
                }
            }
            ToolContent {
                text,
                structured,
                is_error: false,
            }
        }
        // `get` returns full content (the model fetched it deliberately), so it
        // keeps the full JSON as text rather than a truncated projection.
        Response::Got { memory } => ToolContent::json(json!({ "memory": memory }), false),
        Response::Listed { memories } => {
            let text = if memories.is_empty() {
                "no stored memories".to_string()
            } else {
                render_indexed(memories.iter(), now)
            };
            ToolContent {
                text,
                structured: json!({ "memories": memories }),
                is_error: false,
            }
        }
        // The MCP tools never set `as_of`, but render the envelope with the
        // rows if a raw caller does, so the basis is never dropped (#102).
        Response::ListedAsOf { memories, as_of } => {
            ToolContent::json(json!({ "memories": memories, "as_of": as_of }), false)
        }
        Response::GraphResult { memories } => {
            ToolContent::json(json!({ "memories": memories }), false)
        }
        Response::Updated => ToolContent::json(json!({ "ok": true }), false),
        Response::Linked => ToolContent::json(json!({ "ok": true }), false),
        // W3.7: an ack like Updated/Linked/Deleted — JSON in `text` (not a
        // projected markdown line), so clients that parse `content[].text` as
        // JSON for non-recall tools stay consistent. Echoes the post-nudge
        // trust prior so the model sees the effect.
        Response::FeedbackRecorded { confidence } => {
            ToolContent::json(json!({ "ok": true, "confidence": confidence }), false)
        }
        Response::Deleted => ToolContent::json(json!({ "ok": true }), false),
        Response::ContextResult { context } => context_to_content(&context, None),
        Response::Pong {
            contract_version, ..
        } => ToolContent::json(json!({ "contract_version": contract_version }), false),
        Response::JobRan {
            scanned,
            changed,
            skipped,
        } => ToolContent::json(
            json!({ "scanned": scanned, "changed": changed, "skipped": skipped }),
            false,
        ),
        // Namespace rename is a CLI admin op (W0.3 carryover) with no MCP tool
        // surface; projected anyway so the mapping stays total.
        Response::NamespaceRenamed { moved, vectors } => {
            ToolContent::json(json!({ "moved": moved, "vectors": vectors }), false)
        }
        // Scrub is a CLI admin op (W2.4) with no MCP tool surface; projected
        // anyway so the mapping stays total.
        Response::Scrubbed {
            scanned,
            redacted,
            reembed_pending,
            wal_checkpoint,
            wal_checkpoint_error,
        } => ToolContent::json(
            json!({
                "scanned": scanned,
                "redacted": redacted,
                "reembed_pending": reembed_pending,
                "wal_checkpoint": wal_checkpoint,
                "wal_checkpoint_error": wal_checkpoint_error,
            }),
            false,
        ),
        // Never project operator-only evidence or hook receipt identities.
        Response::ProjectReadiness { .. } | Response::FoldReceipt { .. } => ToolContent::json(
            json!({"error":{"kind":"protocol","message":"unexpected operator reply"}}),
            true,
        ),
        // Stats is a CLI observability surface (doctor/stats PRD) with no MCP
        // tool yet; projected anyway so the mapping stays total.
        Response::Stats {
            stats,
            provider_model,
            writer_alive,
        } => ToolContent::json(
            json!({
                "stats": stats,
                "provider_model": provider_model,
                "writer_alive": writer_alive,
            }),
            false,
        ),
        // Forget is DELIBERATELY not an MCP tool (retention PRD): a
        // destructive surface stays off the model-facing toolset (and the
        // tools/list budget sits at 893/900). Projected anyway so the
        // mapping stays total.
        Response::ForgetPlanned { plan } => ToolContent::json(json!({ "plan": plan }), false),
        Response::ForgetDone { outcome } => ToolContent::json(json!({ "outcome": outcome }), false),
        Response::CleanupRetried {
            wal_checkpoint,
            wal_checkpoint_error,
        } => ToolContent::json(
            json!({"wal_checkpoint": wal_checkpoint, "wal_checkpoint_error": wal_checkpoint_error}),
            wal_checkpoint_error.is_some() || wal_checkpoint.is_none_or(|row| !row.complete(false)),
        ),
        // The decision-history timeline (full-toolset-gated `history` tool):
        // the model fetched it deliberately, so keep the full JSON as text
        // (the `get` convention).
        Response::History { history } => ToolContent::json(json!({ "history": history }), false),
        // Review is DELIBERATELY not an MCP tool (the forget precedent): a
        // destructive surface stays off the model-facing toolset (and the
        // tools/list budget sits at 897/900). Projected anyway so the
        // mapping stays total.
        Response::ReviewPlanned { plan } => ToolContent::json(json!({ "plan": plan }), false),
        Response::ReviewDone { outcome } => ToolContent::json(json!({ "outcome": outcome }), false),
        Response::Resolved { resolution } => {
            ToolContent::json(json!({ "resolution": resolution }), false)
        }
        Response::Error { kind, message } => ToolContent::json(
            json!({ "error": { "kind": kind, "message": message } }),
            true,
        ),
        // Streamed subscribe frames (and the subscribe ack) never reach the
        // request/response proxy path; map them defensively to an error content
        // (unreachable in practice).
        Response::Change(_) | Response::Lagged { .. } | Response::SubscribeAck => {
            ToolContent::json(
                json!({
                    "error": {
                        "kind": "protocol",
                        "message": "unexpected streamed frame on a request/response call",
                    }
                }),
                true,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use rb_proto::Request;
    use rb_types::{MemoryId, MemoryNote, MemoryType, Namespace, SearchResult};
    use serde_json::json;

    fn note() -> MemoryNote {
        MemoryNote::new(
            Namespace::Project("rusty-brain".into()),
            "one db one transaction".into(),
            MemoryType::ArchitectureDecision,
            8,
        )
    }

    #[test]
    fn md_line_marks_quarantined_memories() {
        // Vikunja #69: quarantined (untrusted-origin) rows stay listed but
        // visibly marked — the model sees the demotion before reaching for
        // the row by id.
        let mut m = note();
        m.origin_channel = Some(rb_types::WriteChannel::Http);
        let line = memory_md_line(&m, chrono::Utc::now());
        assert!(
            line.contains("quarantined (untrusted origin)"),
            "marker shown: {line}"
        );

        let clean = memory_md_line(&note(), chrono::Utc::now());
        assert!(
            !clean.contains("quarantined"),
            "trusted rows unmarked: {clean}"
        );
        m.origin_channel = None;
        m.legacy_unknown = true;
        let historical = memory_md_line(&m, chrono::Utc::now());
        assert!(historical.contains("quarantined (legacy unknown origin)"));
        m.legacy_unknown = false;
        let unverified = memory_md_line(&m, chrono::Utc::now());
        assert!(unverified.contains("unverified origin") && !unverified.contains("quarantined"));
    }

    #[test]
    fn decision_routing_normalizes_closed_requests_without_reading_files() {
        let id = MemoryId::new();
        let write = build_request("decision_write", &json!({
            "choice_key":"Database/Production", "content":"Use PostgreSQL", "rationale":"Transactions",
            "file":"./src/missing.rs:2-4", "request_id":"db.1", "supersedes": id,
        })).unwrap();
        let wire = json!(write);
        assert_eq!(wire["action"], "write");
        assert_eq!(wire["choice_key"], "database/production");
        assert_eq!(wire["supersedes"], json!(id));
        assert_eq!(
            wire["file"],
            json!({"kind":"file","value":"src/missing.rs","start_line":2,"end_line":4})
        );
        let get = build_request("decision_get", &json!({"choice_key":"DB_Name"})).unwrap();
        assert_eq!(
            json!(get),
            json!({"op":"Decision","action":"get","choice_key":"db-name"})
        );
        let page = build_request("decision_impact", &json!({"source_id":id})).unwrap();
        assert_eq!(json!(page)["limit"], 50);
        let cursor = MemoryId::new();
        let page = build_request(
            "decision_impact",
            &json!({"source_id":id,"after":cursor,"limit":500}),
        )
        .unwrap();
        assert_eq!(
            json!(page),
            json!({"op":"Decision","action":"impact","source_id":id,"after":cursor,"limit":500})
        );
    }

    #[test]
    fn decision_invalid_arguments_never_downgrade_intent_or_echo_claims() {
        let id = MemoryId::new();
        let write = json!({"choice_key":"db", "content":"private claim", "rationale":"why",
                           "file":"db.rs", "request_id":"db:1"});
        for (field, value) in [
            ("supersedes", Value::Null),
            ("supersedes", json!("broken")),
            ("file", json!({"value":"db.rs"})),
            ("file", json!("db.rs:3-1")),
            ("content", json!("  ")),
            ("rationale", json!("\t")),
            ("request_id", json!("not valid")),
            ("allow_curated_supersede", json!(true)),
            ("human_curated", json!(true)),
            ("origin_user", json!("private claim")),
        ] {
            let mut args = write.clone();
            args[field] = value;
            let err = build_request("decision_write", &args).unwrap_err();
            assert_eq!(err.code, INVALID_PARAMS, "{field}");
            assert!(!err.message.contains("private claim"));
        }
        for (name, args) in [
            (
                "decision_write",
                json!(["db", "claim", "why", "db.rs", "id"]),
            ),
            ("decision_get", json!({"choice_key":"!"})),
            (
                "decision_get",
                json!({"choice_key":"db", "namespace":"other"}),
            ),
            ("decision_get", json!({"action":"impact", "source_id": id})),
            ("decision_impact", json!({"source_id":id, "after":null})),
            ("decision_impact", json!({"source_id":id, "after":"broken"})),
            ("decision_impact", json!({"source_id":id, "limit":0})),
            ("decision_impact", json!({"source_id":id, "limit":501})),
            ("decision_impact", json!({"source_id":id, "apply": true})),
        ] {
            assert_eq!(
                build_request(name, &args).unwrap_err().code,
                INVALID_PARAMS,
                "{args}"
            );
        }
    }

    #[test]
    fn recall_text_marks_stale_results() {
        // Vikunja #63 / PR #89 review: the model-facing recall projection
        // must show the stale marker, not only structuredContent — a
        // commit-anchored memory whose repo moved past its anchor is never
        // silently injected as current.
        let mut stale = note();
        stale.content = "anchored fact from an older head".into();
        let results = vec![
            rb_types::SearchResult {
                memory: note(),
                score: 0.9,
                channels: rb_types::ChannelHits::default(),
                channel_scores: None,
                stale: false,
                stale_reason: None,
                dependency_review: false,
            },
            rb_types::SearchResult {
                memory: stale,
                score: 0.8,
                channels: rb_types::ChannelHits::default(),
                channel_scores: None,
                stale: true,
                stale_reason: None,
                dependency_review: false,
            },
        ];
        let content = response_to_content(
            Response::Recalled {
                results,
                degraded: false,
                abstained: None,
                snapshot: None,
            },
            Utc::now(),
        );
        assert!(
            content.text.matches("⚠ stale").count() == 1,
            "exactly the stale hit is marked: {}",
            content.text
        );
        assert!(
            content.text.contains("anchored fact from an older head"),
            "the stale memory is still shown (marked, not dropped): {}",
            content.text
        );
    }
    #[test]
    fn dependency_review_marks_results_only_while_pending() {
        let mut flagged = note();
        flagged.content = "built on a decision that was superseded".into();
        let hit = |memory, dependency_review| rb_types::SearchResult {
            memory,
            score: 0.9,
            channels: rb_types::ChannelHits::default(),
            channel_scores: None,
            stale: false,
            stale_reason: None,
            dependency_review,
        };
        let content = response_to_content(
            Response::Recalled {
                results: vec![hit(note(), false), hit(flagged.clone(), true)],
                degraded: false,
                abstained: None,
                snapshot: None,
            },
            Utc::now(),
        );
        assert_eq!(
            content
                .text
                .matches("⚠ dependency retired or disputed")
                .count(),
            1,
            "exactly the flagged hit is marked: {}",
            content.text
        );
        assert!(
            content
                .text
                .contains("built on a decision that was superseded"),
            "marked, not dropped: {}",
            content.text
        );
        let resolved = response_to_content(
            Response::Recalled {
                results: vec![hit(flagged, false)],
                degraded: false,
                abstained: None,
                snapshot: None,
            },
            Utc::now(),
        );
        assert!(!resolved.text.contains("dependency retired or disputed"));
        assert!(resolved.text.contains("built on a decision"));
    }

    #[test]
    fn build_remember_request_with_defaults() {
        let req = build_request("remember", &json!({ "content": "hello" })).unwrap();
        match req {
            Request::Remember {
                content,
                context,
                memory_type,
                importance,
                tags,
                ..
            } => {
                assert_eq!(content, "hello");
                assert!(context.is_none());
                assert_eq!(memory_type, MemoryType::Insight, "default type is insight");
                assert_eq!(importance, 5, "default importance is 5");
                assert!(tags.is_empty());
            }
            other => panic!("expected Remember, got {other:?}"),
        }
    }

    #[test]
    fn build_remember_request_with_all_fields() {
        let req = build_request(
            "remember",
            &json!({
                "content": "c",
                "context": "ctx",
                "type": "bug_fix",
                "importance": 9,
                "tags": ["a", "b"]
            }),
        )
        .unwrap();
        match req {
            Request::Remember {
                memory_type,
                importance,
                tags,
                context,
                ..
            } => {
                assert_eq!(memory_type, MemoryType::BugFix);
                assert_eq!(importance, 9);
                assert_eq!(tags, vec!["a".to_string(), "b".to_string()]);
                assert_eq!(context.as_deref(), Some("ctx"));
            }
            other => panic!("expected Remember, got {other:?}"),
        }
    }

    #[test]
    fn build_recall_request_maps_query_limit_type_tags() {
        let req = build_request(
            "recall",
            &json!({ "query": "q", "limit": 3, "type": "insight", "tags": ["t"] }),
        )
        .unwrap();
        match req {
            Request::Recall {
                query,
                memory_type,
                tags,
                limit,
                ..
            } => {
                assert_eq!(query, "q");
                assert_eq!(limit, 3);
                assert_eq!(memory_type, Some(MemoryType::Insight));
                assert_eq!(tags, vec!["t".to_string()]);
            }
            other => panic!("expected Recall, got {other:?}"),
        }
    }

    #[test]
    fn build_recall_request_maps_the_unified_filter_params() {
        // New dimensions ride the additive filter; the single type + tags stay
        // in the legacy wire slots (old daemons keep honoring them).
        let req = build_request(
            "recall",
            &json!({
                "query": "q",
                "type": "insight",
                "tags": ["t"],
                "min_importance": 3,
                "max_importance": 9,
                "min_confidence": 0.2,
                "max_confidence": 0.9,
                "since": "2026-07-01T00:00:00Z",
                "until": "2026-07-10T12:00:00Z",
                "source": ["hook", "mcp"],
                "contested": true,
                "archived": true
            }),
        )
        .unwrap();
        match req {
            Request::Recall {
                memory_type,
                tags,
                filter,
                ..
            } => {
                assert_eq!(memory_type, Some(MemoryType::Insight));
                assert_eq!(tags, vec!["t".to_string()]);
                assert!(filter.types.is_empty(), "single type rides the legacy slot");
                assert!(filter.tags.is_empty(), "tags ride the legacy slot");
                assert_eq!(filter.min_importance, Some(3));
                assert_eq!(filter.max_importance, Some(9));
                assert_eq!(filter.min_confidence, Some(0.2));
                assert_eq!(filter.max_confidence, Some(0.9));
                assert_eq!(
                    filter.since,
                    Some("2026-07-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap())
                );
                assert_eq!(
                    filter.until,
                    Some("2026-07-10T12:00:00Z".parse::<DateTime<Utc>>().unwrap())
                );
                assert_eq!(filter.sources, vec!["hook".to_string(), "mcp".to_string()]);
                assert_eq!(filter.contested, Some(true));
                assert_eq!(filter.state, rb_types::MemoryState::Archived);
            }
            other => panic!("expected Recall, got {other:?}"),
        }
    }

    #[test]
    fn build_list_request_maps_the_same_filter_params() {
        let req = build_request(
            "list",
            &json!({
                "min_importance": 5,
                "type": "constraint",
                "tags": ["infra"],
                "source": ["cli"],
                "contested": false,
                "since": "2026-07-01T00:00:00Z"
            }),
        )
        .unwrap();
        match req {
            Request::List {
                min_importance,
                filter,
                ..
            } => {
                assert_eq!(
                    min_importance,
                    Some(5),
                    "min_importance rides the legacy slot"
                );
                assert_eq!(filter.min_importance, None);
                assert_eq!(filter.types, vec![MemoryType::Constraint]);
                assert_eq!(filter.tags, vec!["infra".to_string()]);
                assert_eq!(filter.sources, vec!["cli".to_string()]);
                assert_eq!(filter.contested, Some(false));
                assert!(filter.since.is_some());
                assert_eq!(filter.state, rb_types::MemoryState::Active);
            }
            other => panic!("expected List, got {other:?}"),
        }
    }

    #[test]
    fn filter_params_fail_closed_on_bad_values() {
        for (tool, args) in [
            ("recall", json!({ "query": "q", "since": "not-a-time" })),
            ("recall", json!({ "query": "q", "min_confidence": 1.5 })),
            ("recall", json!({ "query": "q", "source": "hook" })),
            ("recall", json!({ "query": "q", "source": ["pigeon"] })),
            ("recall", json!({ "query": "q", "contested": "yes" })),
            ("recall", json!({ "query": "q", "archived": 1 })),
            ("list", json!({ "until": 12345 })),
            ("list", json!({ "max_importance": 0 })),
        ] {
            let err = build_request(tool, &args).unwrap_err();
            assert_eq!(
                err.code, INVALID_PARAMS,
                "{tool} {args} must fail closed, got {err:?}"
            );
        }
    }

    #[test]
    fn build_remember_request_parses_anchor_capture_params() {
        let req = build_request(
            "remember",
            &json!({
                "content": "c",
                "files": ["src/a.rs:12-40", "./src/b.rs"],
                "commits": ["abc123"],
                "symbols": ["Foo::bar"]
            }),
        )
        .unwrap();
        match req {
            Request::Remember { anchors, .. } => {
                assert_eq!(anchors.len(), 4);
                assert_eq!(anchors[0].kind, rb_types::AnchorKind::File);
                assert_eq!(anchors[0].value, "src/a.rs");
                assert_eq!(
                    (anchors[0].start_line, anchors[0].end_line),
                    (Some(12), Some(40))
                );
                assert_eq!(anchors[1].value, "src/b.rs", "paths normalize");
                assert_eq!(anchors[2].kind, rb_types::AnchorKind::Commit);
                assert_eq!(anchors[2].value, "abc123");
                assert_eq!(anchors[3].kind, rb_types::AnchorKind::Symbol);
                assert_eq!(anchors[3].value, "Foo::bar");
            }
            other => panic!("expected Remember, got {other:?}"),
        }
        // Absent params -> no anchors (the pre-anchor behavior).
        match build_request("remember", &json!({ "content": "c" })).unwrap() {
            Request::Remember { anchors, .. } => assert!(anchors.is_empty()),
            other => panic!("expected Remember, got {other:?}"),
        }
    }

    #[test]
    fn recall_and_list_map_anchor_filter_params() {
        for tool in ["recall", "list"] {
            let mut args = json!({
                "file": "./src/server.rs",
                "commit": "abc123",
                "symbol": "Engine::recall"
            });
            if tool == "recall" {
                args["query"] = json!("q");
            }
            let req = build_request(tool, &args).unwrap();
            let filter = match req {
                Request::Recall { filter, .. } | Request::List { filter, .. } => filter,
                other => panic!("expected Recall/List, got {other:?}"),
            };
            assert_eq!(filter.anchors.len(), 3, "{tool}");
            assert_eq!(filter.anchors[0].kind, rb_types::AnchorKind::File);
            assert_eq!(filter.anchors[0].value, "src/server.rs", "normalized");
            assert_eq!(filter.anchors[1].kind, rb_types::AnchorKind::Commit);
            assert_eq!(filter.anchors[2].kind, rb_types::AnchorKind::Symbol);
        }
    }

    #[test]
    fn anchor_params_fail_closed_on_garbage() {
        for (tool, args) in [
            // Capture: bad line ranges and empty values are clean errors.
            ("remember", json!({ "content": "c", "files": ["a.rs:12-"] })),
            ("remember", json!({ "content": "c", "files": ["a.rs:0"] })),
            ("remember", json!({ "content": "c", "files": [""] })),
            ("remember", json!({ "content": "c", "commits": ["  "] })),
            ("remember", json!({ "content": "c", "symbols": [42] })),
            // Filters: line ranges are capture-only; empty values rejected.
            ("recall", json!({ "query": "q", "file": "a.rs:12-40" })),
            ("recall", json!({ "query": "q", "file": "" })),
            ("recall", json!({ "query": "q", "commit": " " })),
            ("list", json!({ "file": "a.rs:3" })),
            ("list", json!({ "symbol": ["not-a-string"] })),
        ] {
            let err = build_request(tool, &args).unwrap_err();
            assert_eq!(
                err.code, INVALID_PARAMS,
                "{tool} {args} must fail closed, got {err:?}"
            );
        }
    }

    #[test]
    fn build_get_graph_delete_parse_ids() {
        let id = MemoryId::new();
        let g = build_request("get", &json!({ "id": id.to_string() })).unwrap();
        assert!(matches!(g, Request::Get { .. }));
        let gr = build_request("graph", &json!({ "id": id.to_string(), "depth": 2 })).unwrap();
        match gr {
            Request::Graph { depth, .. } => assert_eq!(depth, 2),
            other => panic!("expected Graph, got {other:?}"),
        }
        let d = build_request("delete", &json!({ "id": id.to_string() })).unwrap();
        assert!(matches!(d, Request::Delete { .. }));
    }

    #[test]
    fn build_history_parses_id_and_optional_depth() {
        let id = MemoryId::new();
        let h = build_request("history", &json!({ "id": id.to_string() })).unwrap();
        match h {
            Request::History { id: got, depth } => {
                assert_eq!(got, id);
                assert_eq!(depth, None, "absent depth defers to the daemon cap");
            }
            other => panic!("expected History, got {other:?}"),
        }
        let h = build_request("history", &json!({ "id": id.to_string(), "depth": 3 })).unwrap();
        match h {
            Request::History { depth, .. } => assert_eq!(depth, Some(3)),
            other => panic!("expected History, got {other:?}"),
        }
        // Bad ids and non-numeric depths fail closed with INVALID_PARAMS.
        let err = build_request("history", &json!({ "id": "not-a-uuid" })).unwrap_err();
        assert_eq!(err.code, crate::jsonrpc::INVALID_PARAMS);
        let err = build_request("history", &json!({ "id": id.to_string(), "depth": "deep" }))
            .unwrap_err();
        assert_eq!(err.code, crate::jsonrpc::INVALID_PARAMS);
        let err = build_request("history", &json!({})).unwrap_err();
        assert_eq!(err.code, crate::jsonrpc::INVALID_PARAMS);
    }

    #[test]
    fn history_response_projects_same_evidence_to_text_and_structured_json() {
        use rb_proto::Response;
        let prior_id = MemoryId::new();
        let id = MemoryId::new();
        let rival_id = MemoryId::new();
        let rival_id_string = rival_id.to_string();
        let now = Utc::now();
        let content = response_to_content(
            Response::History {
                history: rb_types::MemoryHistory {
                    namespace: "project:p".to_string(),
                    depth: 100,
                    chain_limit: 200,
                    edge_limit: 200,
                    chain: vec![
                        rb_types::HistoryEntry {
                            id: prior_id.clone(),
                            summary: "prior production claim".to_string(),
                            importance: 7,
                            confidence: 0.9,
                            created_at: now - chrono::Duration::days(1),
                            archived: true,
                            archived_at: None,
                            contested: false,
                            current: false,
                            is_target: false,
                            superseded_by: Some(id.clone()),
                            predecessors: Vec::new(),
                            evidence: None,
                            origin_user: None,
                            origin_host: None,
                            origin_agent: None,
                            origin_source: None,
                        },
                        rb_types::HistoryEntry {
                            id: id.clone(),
                            summary: "current production claim".to_string(),
                            importance: 8,
                            confidence: 0.95,
                            created_at: now,
                            archived: false,
                            archived_at: None,
                            contested: true,
                            current: true,
                            is_target: true,
                            superseded_by: None,
                            predecessors: vec![prior_id.clone()],
                            evidence: Some(rb_types::HistoryEvidence {
                                content: "Production uses PostgreSQL; never use SQLite there."
                                    .to_string(),
                                context: "This does not apply to test fixtures.".to_string(),
                                keywords: vec!["postgresql".to_string()],
                                tags: vec!["decision".to_string()],
                                memory_type: Some(rb_types::MemoryType::ArchitectureDecision),
                                updated_at: Some(now),
                                last_accessed_at: None,
                                related_files: vec!["src/storage.rs".to_string()],
                                origin_channel: Some(rb_types::WriteChannel::Cli),
                                session_id: Some("session-history".to_string()),
                                anchors: vec![rb_types::MemoryAnchor {
                                    file_hash: None,
                                    range_hash: None,
                                    kind: rb_types::AnchorKind::File,
                                    value: "src/storage.rs".to_string(),
                                    start_line: Some(12),
                                    end_line: Some(14),
                                }],
                                trust_class: rb_types::TrustClass::HumanConfirmed,
                                human_curated: true,
                                legacy_unknown: false,
                                source_status: rb_types::HistorySourceStatus::RecordedUnverified,
                            }),
                            origin_user: Some("alice".to_string()),
                            origin_host: Some("devbox".to_string()),
                            origin_agent: Some("codex".to_string()),
                            origin_source: Some("cli".to_string()),
                        },
                    ],
                    edges: vec![rb_types::HistoryEdge {
                        link_type: rb_types::LinkType::Contradicts,
                        local: id.clone(),
                        other: rival_id,
                        outbound: true,
                        reason: "competing claim".to_string(),
                        other_summary: "Production uses SQLite".to_string(),
                        other_confidence: 0.8,
                        other_contested: true,
                        created_at: now,
                    }],
                    cycle_detected: false,
                    truncated: false,
                },
            },
            now,
        );
        assert!(!content.is_error);
        assert_eq!(
            content.structured["history"]["chain"][1]["id"],
            id.to_string()
        );
        assert_eq!(
            content.structured["history"]["chain"][0]["superseded_by"],
            id.to_string()
        );
        assert_eq!(
            content.structured["history"]["chain"][1]["predecessors"][0],
            prior_id.to_string()
        );
        assert_eq!(
            content.structured["history"]["chain"][1]["evidence"]["content"],
            "Production uses PostgreSQL; never use SQLite there."
        );
        assert_eq!(
            content.structured["history"]["chain"][1]["evidence"]["anchors"][0]["value"],
            "src/storage.rs"
        );
        assert_eq!(
            content.structured["history"]["chain"][1]["evidence"]["source_status"],
            "recorded_unverified"
        );
        assert_eq!(
            content.structured["history"]["chain"][1]["evidence"]["human_curated"],
            true
        );
        // Like `get`, the deliberate fetch is full JSON; both views expose
        // exactly the same history evidence and followable IDs.
        let text: serde_json::Value = serde_json::from_str(&content.text).unwrap();
        assert_eq!(text["history"]["depth"], 100);
        assert_eq!(
            text["history"]["chain"],
            content.structured["history"]["chain"]
        );
        assert_eq!(
            content.structured["history"]["edges"][0]["other"].as_str(),
            Some(rival_id_string.as_str())
        );
        assert_eq!(
            content.structured["history"]["edges"][0]["other_summary"],
            "Production uses SQLite"
        );
        assert_eq!(
            text["history"]["edges"],
            content.structured["history"]["edges"]
        );
    }

    #[test]
    fn build_memory_feedback_parses_id_and_kind() {
        let id = MemoryId::new();
        let f = build_request(
            "memory_feedback",
            &json!({ "id": id.to_string(), "kind": "stale" }),
        )
        .unwrap();
        match f {
            Request::Feedback { kind, .. } => assert_eq!(kind, rb_types::FeedbackKind::Stale),
            other => panic!("expected Feedback, got {other:?}"),
        }
        // An unknown kind fails closed with INVALID_PARAMS + guidance.
        let err = build_request(
            "memory_feedback",
            &json!({ "id": id.to_string(), "kind": "useless" }),
        )
        .unwrap_err();
        assert_eq!(err.code, crate::jsonrpc::INVALID_PARAMS);
        assert!(
            err.message.contains("helpful, wrong, or stale"),
            "{}",
            err.message
        );
        // A missing kind is a missing-required-string error.
        let err = build_request("memory_feedback", &json!({ "id": id.to_string() })).unwrap_err();
        assert_eq!(err.code, crate::jsonrpc::INVALID_PARAMS);
    }

    #[test]
    fn build_update_maps_partial_fields() {
        let id = MemoryId::new();
        let u = build_request(
            "update",
            &json!({ "id": id.to_string(), "importance": 7, "tags": ["x"] }),
        )
        .unwrap();
        match u {
            Request::Update { updates, .. } => {
                assert_eq!(updates.importance, Some(7));
                assert_eq!(updates.tags, Some(vec!["x".to_string()]));
                assert!(updates.content.is_none());
            }
            other => panic!("expected Update, got {other:?}"),
        }
    }

    #[test]
    fn build_update_maps_and_validates_confidence() {
        let id = MemoryId::new();
        let u = build_request(
            "update",
            &json!({ "id": id.to_string(), "confidence": 0.25 }),
        )
        .unwrap();
        match u {
            Request::Update { updates, .. } => {
                assert_eq!(updates.confidence, Some(0.25));
            }
            other => panic!("expected Update, got {other:?}"),
        }
        for bad in [json!(-0.1), json!(1.5), json!("high")] {
            let err = build_request(
                "update",
                &json!({ "id": id.to_string(), "confidence": bad }),
            )
            .unwrap_err();
            assert_eq!(err.code, crate::jsonrpc::INVALID_PARAMS, "{bad:?}");
        }
    }

    #[test]
    fn build_link_maps_ids_type_and_reason() {
        let a = MemoryId::new();
        let b = MemoryId::new();
        let l = build_request(
            "link",
            &json!({
                "from": a.to_string(),
                "to": b.to_string(),
                "type": "contradicts",
                "reason": "newer decision disagrees"
            }),
        )
        .unwrap();
        match l {
            Request::Link {
                from,
                to,
                link_type,
                reason,
            } => {
                assert_eq!(from, a);
                assert_eq!(to, b);
                assert_eq!(link_type, rb_types::LinkType::Contradicts);
                assert_eq!(reason.as_deref(), Some("newer decision disagrees"));
            }
            other => panic!("expected Link, got {other:?}"),
        }
        // Bad link type and missing required args are INVALID_PARAMS.
        let err = build_request(
            "link",
            &json!({ "from": a.to_string(), "to": b.to_string(), "type": "depends_on" }),
        )
        .unwrap_err();
        assert_eq!(err.code, crate::jsonrpc::INVALID_PARAMS);
        let err = build_request("link", &json!({ "from": a.to_string() })).unwrap_err();
        assert_eq!(err.code, crate::jsonrpc::INVALID_PARAMS);
    }

    #[test]
    fn build_context_and_list_defaults() {
        assert!(matches!(
            build_request("context", &json!({})).unwrap(),
            Request::Context
        ));
        match build_request("list", &json!({})).unwrap() {
            Request::List {
                min_importance,
                limit,
                ..
            } => {
                assert!(min_importance.is_none());
                assert_eq!(limit, 20, "default list limit is 20");
            }
            other => panic!("expected List, got {other:?}"),
        }
    }

    #[test]
    fn missing_required_arg_is_invalid_params() {
        let err = build_request("remember", &json!({})).unwrap_err();
        assert_eq!(err.code, crate::jsonrpc::INVALID_PARAMS);
        let err = build_request("get", &json!({})).unwrap_err();
        assert_eq!(err.code, crate::jsonrpc::INVALID_PARAMS);
    }

    #[test]
    fn bad_id_and_bad_type_are_invalid_params() {
        let err = build_request("get", &json!({ "id": "not-a-uuid" })).unwrap_err();
        assert_eq!(err.code, crate::jsonrpc::INVALID_PARAMS);
        let err =
            build_request("remember", &json!({ "content": "c", "type": "nope" })).unwrap_err();
        assert_eq!(err.code, crate::jsonrpc::INVALID_PARAMS);
    }

    #[test]
    fn non_string_tag_element_is_invalid_params() {
        // The schema declares `tags: { items: { type: string } }`; an array with
        // any non-string element is malformed and must fail closed (no partial
        // store), across every tool that accepts tags.
        for tool in ["remember", "recall", "update"] {
            let args = match tool {
                "remember" => json!({ "content": "c", "tags": [1, "x"] }),
                "recall" => json!({ "query": "q", "tags": [1, "x"] }),
                _ => json!({ "id": MemoryId::new().to_string(), "tags": [1, "x"] }),
            };
            let err = build_request(tool, &args).unwrap_err();
            assert_eq!(
                err.code,
                crate::jsonrpc::INVALID_PARAMS,
                "{tool} must reject non-string tag elements"
            );
        }
        // A valid all-string array still works.
        let req = build_request("recall", &json!({ "query": "q", "tags": ["a", "b"] })).unwrap();
        match req {
            Request::Recall { tags, .. } => {
                assert_eq!(tags, vec!["a".to_string(), "b".to_string()]);
            }
            other => panic!("expected Recall, got {other:?}"),
        }
    }

    #[test]
    fn non_string_type_arg_is_invalid_params() {
        // A present-but-non-string `type` (e.g. an integer or boolean) must fail
        // closed with INVALID_PARAMS, not silently degrade to `None` / a default.
        for (tool, args) in [
            ("remember", json!({ "content": "c", "type": 123 })),
            ("remember", json!({ "content": "c", "type": true })),
            ("recall", json!({ "query": "q", "type": 123 })),
        ] {
            let err = build_request(tool, &args).unwrap_err();
            assert_eq!(
                err.code,
                crate::jsonrpc::INVALID_PARAMS,
                "{tool} with non-string 'type' must be INVALID_PARAMS (args={args})"
            );
        }
        // A valid string type still succeeds.
        let ok = build_request("remember", &json!({ "content": "c", "type": "insight" }));
        assert!(ok.is_ok(), "valid string type must succeed");
        // Absent type yields Ok (defaults applied in callers).
        let ok = build_request("remember", &json!({ "content": "c" }));
        assert!(ok.is_ok(), "absent type must succeed");
    }

    #[test]
    fn non_string_context_or_summary_is_invalid_params() {
        // opt_string must fail closed on a non-string value, not silently drop it.
        for (tool, args) in [
            ("remember", json!({ "content": "c", "context": false })),
            ("remember", json!({ "content": "c", "context": {} })),
            (
                "update",
                json!({ "id": MemoryId::new().to_string(), "summary": 123 }),
            ),
            (
                "update",
                json!({ "id": MemoryId::new().to_string(), "context": [] }),
            ),
        ] {
            let err = build_request(tool, &args).unwrap_err();
            assert_eq!(
                err.code,
                crate::jsonrpc::INVALID_PARAMS,
                "{tool} with non-string optional string field must be INVALID_PARAMS (args={args})"
            );
        }
        // A valid string context still works.
        let ok = build_request(
            "remember",
            &json!({ "content": "c", "context": "some context" }),
        );
        assert!(ok.is_ok(), "valid string context must succeed");
        // Absent context is fine.
        let ok = build_request("remember", &json!({ "content": "c" }));
        assert!(ok.is_ok(), "absent context must succeed");
    }

    #[test]
    fn out_of_range_importance_is_invalid_params() {
        // importance must be 1..=10; 0, 42, 255 must all fail with INVALID_PARAMS.
        for (tool, args) in [
            ("remember", json!({ "content": "c", "importance": 0 })),
            ("remember", json!({ "content": "c", "importance": 42 })),
            (
                "update",
                json!({ "id": MemoryId::new().to_string(), "importance": 255 }),
            ),
            ("list", json!({ "min_importance": 0 })),
            ("list", json!({ "min_importance": 255 })),
        ] {
            let err = build_request(tool, &args).unwrap_err();
            assert_eq!(
                err.code,
                crate::jsonrpc::INVALID_PARAMS,
                "{tool} with out-of-range importance must be INVALID_PARAMS (args={args})"
            );
        }
        // Valid importance is fine.
        let ok = build_request("remember", &json!({ "content": "c", "importance": 5 }));
        assert!(ok.is_ok(), "valid importance 5 must succeed");
        let ok = build_request("remember", &json!({ "content": "c", "importance": 1 }));
        assert!(ok.is_ok(), "valid importance 1 must succeed");
        let ok = build_request("remember", &json!({ "content": "c", "importance": 10 }));
        assert!(ok.is_ok(), "valid importance 10 must succeed");
        // graph{depth:3} must still work (depth uses opt_u8, not opt_importance).
        let ok = build_request(
            "graph",
            &json!({ "id": MemoryId::new().to_string(), "depth": 3 }),
        );
        assert!(
            ok.is_ok(),
            "graph depth=3 must succeed (not clamped to 1..=10)"
        );
    }

    #[test]
    fn limit_above_max_is_invalid_params() {
        // A hostile client requesting >100 results must be rejected.
        for (tool, args) in [
            ("recall", json!({ "query": "q", "limit": 1_000_000u64 })),
            ("list", json!({ "limit": 101 })),
        ] {
            let err = build_request(tool, &args).unwrap_err();
            assert_eq!(
                err.code,
                crate::jsonrpc::INVALID_PARAMS,
                "{tool} with limit > MAX_LIMIT must be INVALID_PARAMS (args={args})"
            );
        }
        // limit at the boundary is fine.
        let ok = build_request("recall", &json!({ "query": "q", "limit": 50 }));
        assert!(ok.is_ok(), "limit=50 must succeed");
        let ok = build_request("recall", &json!({ "query": "q", "limit": 100 }));
        assert!(ok.is_ok(), "limit=100 (MAX_LIMIT) must succeed");
        // absent limit uses the default.
        let ok = build_request("recall", &json!({ "query": "q" }));
        assert!(ok.is_ok(), "absent limit must use default");
    }

    #[test]
    fn fold_receipt_never_exposes_a_hook_id_to_tools() {
        let id = rb_types::MemoryId::new();
        let content = response_to_content(
            Response::FoldReceipt {
                id: Some(id.clone()),
            },
            Utc::now(),
        );
        assert!(content.is_error);
        assert!(!content.text.contains(&id.to_string()));
        assert!(!content.structured.to_string().contains(&id.to_string()));
    }

    #[test]
    fn project_readiness_never_becomes_tool_content() {
        assert_eq!(
            build_request("project_readiness", &json!({}))
                .unwrap_err()
                .code,
            crate::jsonrpc::METHOD_NOT_FOUND
        );
        let reply = serde_json::from_value(json!({"result":"ProjectReadiness", "readiness":{
            "namespace":"project:private", "db_path":"/private/db", "writer_alive":true,
            "enrichment_active":false, "model":"private", "dimension":8, "input_version":"v2"
        }}))
        .unwrap();
        let content = response_to_content(reply, Utc::now());
        assert!(content.is_error);
        assert!(!content.text.contains("private"));
        assert!(!content.structured.to_string().contains("private"));
    }

    #[test]
    fn unknown_tool_is_method_not_found() {
        let err = build_request("frobnicate", &json!({})).unwrap_err();
        assert_eq!(err.code, crate::jsonrpc::METHOD_NOT_FOUND);
    }

    #[test]
    fn listed_as_of_keeps_its_envelope_in_tool_content() {
        // Vikunja #102: a raw as-of answer never loses its temporal basis.
        let t = chrono::DateTime::from_timestamp(1_782_864_000, 0).unwrap();
        let content = response_to_content(
            rb_proto::Response::ListedAsOf {
                memories: vec![note()],
                as_of: rb_types::AsOfPage::recorded(t, None),
            },
            Utc::now(),
        );
        assert!(!content.is_error);
        assert_eq!(content.structured["as_of"]["temporal_basis"], "recorded");
        assert_eq!(content.structured["memories"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn response_to_content_renders_structured_json_plus_compact_markdown() {
        use rb_proto::Response;
        let now = Utc::now();
        let id = MemoryId::new();
        let remembered = response_to_content(
            Response::Remembered {
                replay: false,
                id: id.clone(),
            },
            now,
        );
        assert_eq!(remembered.structured["id"], id.to_string());

        // The anchor-verification replies are never produced by an MCP tool,
        // but a raw caller still gets structured JSON, not a panic.
        let listed = response_to_content(
            Response::HashedAnchors {
                anchors: vec![rb_types::HashedAnchor {
                    memory_id: id.clone(),
                    anchor: rb_types::MemoryAnchor::new(rb_types::AnchorKind::File, "a.rs")
                        .unwrap(),
                }],
            },
            now,
        );
        assert_eq!(listed.structured["anchors"][0]["memory_id"], id.to_string());
        let recorded =
            response_to_content(Response::AnchorObservationsRecorded { recorded: 3 }, now);
        assert_eq!(recorded.structured["recorded"], 3);

        let recalled = response_to_content(
            Response::Recalled {
                results: vec![SearchResult {
                    memory: note(),
                    score: 0.5,
                    channels: rb_types::ChannelHits::default(),
                    channel_scores: None,
                    stale: false,
                    stale_reason: None,
                    dependency_review: false,
                }],
                degraded: false,
                abstained: None,
                snapshot: None,
            },
            now,
        );
        // Full shape rides structuredContent (the wire Response is unchanged).
        assert!(recalled.structured["results"].is_array());
        assert_eq!(recalled.structured["results"][0]["score"], 0.5);
        // W3.3: the model-facing text is a compact markdown line — type +
        // importance + age + id — NOT the full JSON.
        assert!(
            recalled
                .text
                .starts_with("1. [architecture_decision, imp 8, "),
            "compact line: {}",
            recalled.text
        );
        assert!(recalled.text.contains("just now"));
        assert!(recalled.text.contains("one db one transaction"));
        assert!(recalled.text.contains("(id "));
        assert!(
            !recalled.text.contains("\"score\""),
            "no raw JSON in the model text"
        );
        assert!(!recalled.is_error);

        let got = response_to_content(
            Response::Got {
                memory: Some(note()),
            },
            now,
        );
        assert!(got.structured["memory"]["content"].is_string());

        let none = response_to_content(Response::Got { memory: None }, now);
        assert!(none.structured["memory"].is_null());

        let ctx = response_to_content(
            Response::ContextResult {
                context: ProjectContext {
                    stable: vec![rb_types::ContextEntry::from_memory(note(), false, None)],
                    snapshot: None,
                    repo_state: None,
                },
            },
            now,
        );
        assert_eq!(ctx.structured["stable"].as_array().unwrap().len(), 1);
        assert!(ctx.text.contains("one db one transaction"));
        assert!(ctx.structured.get("recent").is_none());

        let err = response_to_content(
            Response::Error {
                kind: "not_found".into(),
                message: "nope".into(),
            },
            now,
        );
        assert!(
            err.structured.get("error").is_some(),
            "error variant carries an `error` key"
        );
        assert!(err.is_error, "error variant sets the isError flag");

        // W3.7: feedback is an ack — JSON in `text` (== structured), like
        // Updated/Linked/Deleted — echoing the post-nudge confidence.
        let fb = response_to_content(Response::FeedbackRecorded { confidence: 0.4 }, now);
        assert!(!fb.is_error);
        let fb_text: serde_json::Value = serde_json::from_str(&fb.text).unwrap();
        assert!((fb_text["confidence"].as_f64().unwrap() - 0.4).abs() < 1e-6);
        assert!((fb.structured["confidence"].as_f64().unwrap() - 0.4).abs() < 1e-6);
    }

    #[test]
    fn recall_result_carries_contested_flag() {
        use rb_proto::Response;
        // Feature C: the additive `contested` boolean surfaces both in the
        // structured schema and as a ⚠ marker on the compact line.
        let mut contested = note();
        contested.contested = true;
        let recalled = response_to_content(
            Response::Recalled {
                results: vec![SearchResult {
                    memory: contested,
                    score: 0.9,
                    channels: rb_types::ChannelHits::default(),
                    channel_scores: None,
                    stale: false,
                    stale_reason: None,
                    dependency_review: false,
                }],
                degraded: false,
                abstained: None,
                snapshot: None,
            },
            Utc::now(),
        );
        assert_eq!(
            recalled.structured["results"][0]["memory"]["contested"],
            true
        );
        assert!(
            recalled.text.contains("⚠ contested"),
            "contested marker on the compact line: {}",
            recalled.text
        );
    }

    #[test]
    fn empty_recall_returns_model_legible_empty_state() {
        use rb_proto::Response;
        // W1.3: below-floor/empty recall renders `{results: [], hint: ...}` so
        // the model can tell "nothing stored matches" from a tool failure.
        let recalled = response_to_content(
            Response::Recalled {
                results: Vec::new(),
                degraded: false,
                abstained: None,
                snapshot: None,
            },
            Utc::now(),
        );
        assert!(recalled.structured["results"].is_array());
        assert_eq!(
            recalled.structured["results"].as_array().map(Vec::len),
            Some(0)
        );
        assert_eq!(recalled.structured["hint"], "no stored memories match");
        assert_eq!(recalled.text, "no stored memories match");
    }

    #[test]
    fn non_empty_recall_carries_no_hint() {
        use rb_proto::Response;
        // The hint is the EMPTY state only — a populated recall keeps its
        // pre-W1.3 structured shape.
        let recalled = response_to_content(
            Response::Recalled {
                results: vec![SearchResult {
                    memory: note(),
                    score: 0.9,
                    channels: rb_types::ChannelHits::default(),
                    channel_scores: None,
                    stale: false,
                    stale_reason: None,
                    dependency_review: false,
                }],
                degraded: false,
                abstained: None,
                snapshot: None,
            },
            Utc::now(),
        );
        assert!(
            recalled.structured.get("hint").is_none(),
            "hint only on empty results"
        );
    }

    #[test]
    fn recall_audit_omission_preserves_warning_and_reason_or_hit() {
        for refused in [false, true] {
            for verified in [false, true] {
                let snapshot = verified.then_some(rb_types::CorpusSnapshot {
                    memories: 1,
                    generation: 9,
                    last_write_epoch_s: 77,
                });
                let results = if refused {
                    vec![]
                } else {
                    vec![SearchResult {
                        memory: note(),
                        score: 0.9,
                        channels: Default::default(),
                        channel_scores: None,
                        stale: false,
                        stale_reason: None,
                        dependency_review: true,
                    }]
                };
                let response = response_to_content(
                    rb_proto::Response::Recalled {
                        results,
                        degraded: true,
                        snapshot,
                        abstained: refused.then_some(rb_types::AbstainReason::DegradedBackend),
                    },
                    Utc::now(),
                );
                let data = response.structured;
                assert_eq!(
                    data.get("snapshot"),
                    snapshot.map(|s| serde_json::json!(s)).as_ref()
                );
                assert!(data["warning"]
                    .as_str()
                    .unwrap()
                    .contains("vector search unavailable"));
                if refused {
                    assert_eq!(data["abstained"], "degraded_backend");
                } else {
                    assert_eq!(data["results"][0]["dependency_review"], true);
                }
            }
        }
    }

    #[test]
    fn abstained_recall_warns_only_on_backend_failure() {
        use rb_types::AbstainReason::{
            BelowThreshold, DegradedBackend, FilterExcluded, NoCandidates,
        };
        for (reason, degraded) in [
            (NoCandidates, false),
            (FilterExcluded, false),
            (BelowThreshold, false),
            (DegradedBackend, true),
        ] {
            let recall = response_to_content(
                rb_proto::Response::Recalled {
                    results: Vec::new(),
                    degraded,
                    abstained: Some(reason),
                    snapshot: None,
                },
                Utc::now(),
            );
            assert_eq!(recall.structured["results"], json!([]));
            assert_eq!(recall.structured["abstained"], reason.as_str());
            assert_eq!(recall.structured.get("warning").is_some(), degraded);
            assert!(recall.text.contains(reason.as_str()));
            assert_eq!(recall.text.contains("retry"), degraded);
        }
    }

    #[test]
    fn degraded_recall_renders_a_one_line_warning() {
        use rb_proto::Response;
        // W1.6d: a degraded recall (embedder outage; keyword+graph only)
        // surfaces a warning in BOTH the structured payload and the compact text.
        let recalled = response_to_content(
            Response::Recalled {
                results: vec![SearchResult {
                    memory: note(),
                    score: 0.9,
                    channels: rb_types::ChannelHits::default(),
                    channel_scores: None,
                    stale: false,
                    stale_reason: None,
                    dependency_review: false,
                }],
                degraded: true,
                abstained: None,
                snapshot: None,
            },
            Utc::now(),
        );
        let warning = recalled.structured["warning"]
            .as_str()
            .expect("degraded recall must carry a warning line");
        assert!(
            warning.contains("vector search unavailable"),
            "warning names the degradation: {warning}"
        );
        assert!(
            recalled.text.contains("vector search unavailable"),
            "degraded warning also in the compact text: {}",
            recalled.text
        );

        let empty = response_to_content(
            Response::Recalled {
                results: Vec::new(),
                degraded: true,
                abstained: None,
                snapshot: None,
            },
            Utc::now(),
        );
        assert_eq!(empty.structured["hint"], "no stored memories match");
        assert!(
            empty.structured["warning"].is_string(),
            "the empty state keeps the degradation warning too"
        );
        assert!(
            empty.text.contains("vector search unavailable"),
            "empty+degraded text still flags the outage: {}",
            empty.text
        );
    }

    #[test]
    fn non_degraded_recall_carries_no_warning() {
        use rb_proto::Response;
        let recalled = response_to_content(
            Response::Recalled {
                results: Vec::new(),
                degraded: false,
                abstained: None,
                snapshot: None,
            },
            Utc::now(),
        );
        assert!(
            recalled.structured.get("warning").is_none(),
            "warning only when degraded"
        );
    }
}
