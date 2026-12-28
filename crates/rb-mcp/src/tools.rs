//! The MCP tools rusty-brain exposes, each with a JSON-Schema input contract.

use serde::Serialize;
use serde_json::{json, Value};

/// One MCP tool descriptor as returned by `tools/list`.
#[derive(Debug, Clone, Serialize)]
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

/// The valid `memory_type` db strings, surfaced as a JSON-Schema enum so agents
/// pick a legal value. Mirrors `rb_types::MemoryType::as_str`.
fn memory_type_enum() -> Value {
    json!([
        "architecture_decision",
        "code_pattern",
        "bug_fix",
        "configuration",
        "constraint",
        "entity",
        "insight",
        "reference",
        "preference"
    ])
}

/// The default tools advertised to the model (W3.3 token economy). Other legacy
/// tools remain directly callable. Decision tools require `RB_MCP_FULL_TOOLSET`
/// for both discovery and invocation.
///
/// Single source of truth for the default advertised set: the installer's
/// `permissions.allow` allowlist (rb-install) is drift-tested against this, so
/// every advertised default tool is auto-approved and none stalls a headless run.
pub const DEFAULT_TOOLS: [&str; 6] = [
    "remember",
    "recall",
    "get",
    "context",
    "update",
    "memory_feedback",
];

/// Decision writes require affirmative opt-in, not merely a present variable.
pub fn full_toolset_enabled() -> bool {
    std::env::var("RB_MCP_FULL_TOOLSET")
        .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

/// The tools advertised via `tools/list`: the [`DEFAULT_TOOLS`] subset by
/// default (W3.3), or every tool when the full toolset is enabled.
#[must_use]
pub fn advertised_tool_definitions() -> Vec<ToolDef> {
    advertised_tool_definitions_for(full_toolset_enabled())
}

/// The advertised tools for a given full/default choice — split out so tests
/// exercise both sets without mutating the process environment.
#[must_use]
fn advertised_tool_definitions_for(full: bool) -> Vec<ToolDef> {
    if full {
        tool_definitions()
    } else {
        legacy_tool_definitions()
            .into_iter()
            .filter(|t| DEFAULT_TOOLS.contains(&t.name))
            .collect()
    }
}

/// All tool definitions. Pure: no IO, deterministic ordering.
pub fn tool_definitions() -> Vec<ToolDef> {
    let mut tools = legacy_tool_definitions();
    tools.extend([
        ToolDef {
            name: "decision_write",
            description: "Create a named decision in a vacant slot or replace its expected current holder. \
                          Retry with the same request_id and identical evidence. The receipt (id, replay) \
                          does not establish current ownership; use decision_get.",
            input_schema: json!({
                "type": "object", "additionalProperties": false,
                "properties": {
                    "choice_key": { "type": "string", "description": "Stable key such as database/production." },
                    "content": { "type": "string", "minLength": 1, "description": "The decision." },
                    "rationale": { "type": "string", "minLength": 1, "description": "Why it was made." },
                    "file": { "type": "string", "description": "Project-relative PATH[:LINE[-END]] to hash locally (5 MiB max)." },
                    "request_id": { "type": "string", "pattern": "^[A-Za-z0-9_.:-]+$", "maxLength": rb_types::REQUEST_ID_MAX_LEN },
                    "supersedes": { "type": "string", "format": "uuid", "description": "Expected current holder; omit only to create." }
                },
                "required": ["choice_key", "content", "rationale", "file", "request_id"]
            }),
        },
        ToolDef {
            name: "decision_get",
            description: "Look up one exact decision key. An available holder is not an endorsement: \
                          hashes are recorded evidence only. If contested, inspect history by id for disputes.",
            input_schema: json!({
                "type": "object", "additionalProperties": false,
                "properties": { "choice_key": { "type": "string" } },
                "required": ["choice_key"]
            }),
        },
        ToolDef {
            name: "decision_impact",
            description: "Inspect pending direct dependents of a source UUID without resolving warnings. \
                          Continue with next_after when truncated.",
            input_schema: json!({
                "type": "object", "additionalProperties": false,
                "properties": {
                    "source_id": { "type": "string", "format": "uuid" },
                    "after": { "type": "string", "format": "uuid", "description": "Exclusive dependent cursor." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": rb_types::DECISION_MAX_LIMIT,
                               "default": rb_types::DECISION_DEFAULT_LIMIT }
                },
                "required": ["source_id"]
            }),
        },
    ]);
    tools
}

fn legacy_tool_definitions() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "remember",
            // Deliberately TERSE (W3.3): remember is in the default advertised
            // set, so every description byte counts against the token budget
            // (trimmed to make room for the typed-code-anchor params).
            description: "Store a durable memory. Use when the user states a decision, \
                          preference, constraint, or correction worth recalling later — \
                          capture the decision and its rationale, not transient chatter. \
                          Returns the new memory id.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "content": { "type": "string", "description": "The text to remember." },
                    "context": { "type": "string", "description": "Optional surrounding context." },
                    "type": { "type": "string", "enum": memory_type_enum(),
                              "description": "Memory category (default: insight)." },
                    "importance": { "type": "integer", "minimum": 1, "maximum": 10,
                                    "description": "Importance 1-10 (default: 5)." },
                    "tags": { "type": "array", "items": { "type": "string" },
                              "description": "Optional tags." },
                    "files": { "type": "array", "items": { "type": "string" },
                               "description": "Anchor to files: PATH[:LINE[-END]]." },
                    "commits": { "type": "array", "items": { "type": "string" },
                                 "description": "Anchor to commit SHAs." },
                    "symbols": { "type": "array", "items": { "type": "string" },
                                 "description": "Anchor to symbols." }
                },
                "required": ["content"]
            }),
        },
        ToolDef {
            name: "recall",
            description: "Hybrid (keyword + vector + graph) recall of stored memories. Use \
                          BEFORE starting a task, or when the user references a past \
                          decision or prior work. Returns ranked memories.",
            // The unified filter params (PRD 2026-07-02 search-filter parity)
            // are deliberately TERSE: recall is in the default advertised set,
            // so every schema byte counts against the W3.3 token budget.
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Free-text query." },
                    "limit": { "type": "integer", "minimum": 1,
                               "description": "Max results (default: 10)." },
                    "type": { "type": "string", "enum": memory_type_enum(),
                              "description": "Restrict to a memory type." },
                    "tags": { "type": "array", "items": { "type": "string" },
                              "description": "Filter by tags." },
                    "min_importance": { "type": "integer" },
                    "max_importance": { "type": "integer" },
                    "min_confidence": { "type": "number" },
                    "max_confidence": { "type": "number" },
                    "since": { "type": "string", "format": "date-time" },
                    "until": { "type": "string", "format": "date-time" },
                    "source": { "type": "array",
                                "items": { "enum": ["hook", "mcp", "cli", "job"] } },
                    "contested": { "type": "boolean" },
                    "archived": { "type": "boolean" },
                    "file": { "type": "string",
                              "description": "Only memories anchored to this file path." },
                    "commit": { "type": "string" },
                    "symbol": { "type": "string" }
                },
                "required": ["query"]
            }),
        },
        ToolDef {
            name: "get",
            description: "Fetch one memory's full content + links by id. Expand a \
                          context/recall/list preview.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Memory id (UUID)." }
                },
                "required": ["id"]
            }),
        },
        ToolDef {
            name: "list",
            description: "List memories in the current namespace, filtered by the same \
                          optional params as recall. Use to browse what is stored when you \
                          have no specific query; prefer recall when you do.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1,
                               "description": "Max results (default: 20)." },
                    "type": { "type": "string", "enum": memory_type_enum(),
                              "description": "Restrict to a memory type." },
                    "tags": { "type": "array", "items": { "type": "string" },
                              "description": "Filter by tags." },
                    "min_importance": { "type": "integer", "minimum": 1, "maximum": 10,
                                        "description": "Only memories at/above this importance." },
                    "max_importance": { "type": "integer", "minimum": 1, "maximum": 10 },
                    "min_confidence": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
                    "max_confidence": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
                    "since": { "type": "string", "format": "date-time",
                               "description": "Only memories created at/after this instant." },
                    "until": { "type": "string", "format": "date-time",
                               "description": "Only memories created at/before this instant." },
                    "source": { "type": "array",
                                "items": { "enum": ["hook", "mcp", "cli", "job"] },
                                "description": "Only memories written by these surfaces." },
                    "contested": { "type": "boolean",
                                   "description": "true: only contested; false: only \
                                                   uncontested." },
                    "archived": { "type": "boolean",
                                  "description": "List archived memories instead of active." },
                    "file": { "type": "string",
                              "description": "Only memories anchored to this file path." },
                    "commit": { "type": "string",
                                "description": "Only memories anchored to this commit SHA." },
                    "symbol": { "type": "string",
                                "description": "Only memories anchored to this symbol." }
                }
            }),
        },
        ToolDef {
            name: "graph",
            description: "Show memories connected to an id by graph links.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Memory id (UUID)." },
                    "depth": { "type": "integer", "minimum": 1,
                               "description": "Traversal depth (default: 1)." }
                },
                "required": ["id"]
            }),
        },
        ToolDef {
            name: "update",
            description: "Update metadata; delete and re-remember to change content.",
            // `content` is deliberately ABSENT from the schema: the runtime
            // rejects it, and schema-driven clients would keep generating it.
            // Re-introduce alongside W3.1 update-as-supersede.
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Memory id (UUID)." },
                    "summary": { "type": "string" },
                    "importance": { "type": "integer", "minimum": 1, "maximum": 10 },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "context": { "type": "string" },
                    "confidence": { "type": "number", "minimum": 0.0, "maximum": 1.0,
                                    "description": "Trust prior 0.0-1.0; lower it when a \
                                                    memory looks unreliable." },
                    "human_curated": { "type": "boolean",
                                       "description": "Automation protection, not authorization or trust." }
                },
                "required": ["id"]
            }),
        },
        ToolDef {
            name: "link",
            description: "Link two memories. Use type 'contradicts' when one memory \
                          contradicts another — both sides then surface a 'contested' \
                          flag on recall/get until one is archived.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "from": { "type": "string", "description": "Source memory id (UUID)." },
                    "to": { "type": "string", "description": "Target memory id (UUID)." },
                    "type": { "type": "string",
                              "enum": ["contradicts", "extends", "implements", "references"],
                              "description": "Relationship kind (supersedes is created by \
                                              storing a replacement memory, not by linking)." },
                    "reason": { "type": "string",
                                "description": "Why this link exists (stored on the edge)." }
                },
                "required": ["from", "to", "type"]
            }),
        },
        ToolDef {
            name: "delete",
            description: "Soft-delete (archive) a memory by id.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Memory id (UUID)." }
                },
                "required": ["id"]
            }),
        },
        ToolDef {
            name: "context",
            description: "Compact current project decisions, constraints, preferences. \
                          Incomplete subjects; get gives full detail. Use at work start.",
            input_schema: json!({
                "type": "object",
                "properties": {}
            }),
        },
        ToolDef {
            name: "memory_feedback",
            description: "Report whether a recalled memory was actually useful. Use AFTER \
                          acting on one: 'helpful', 'wrong', or 'stale'. Adjusts the \
                          memory's trust so future recalls improve.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string",
                            "description": "Memory id (UUID) the feedback is about." },
                    "kind": { "type": "string",
                              "enum": ["helpful", "wrong", "stale"],
                              "description": "helpful = was useful; wrong = incorrect; \
                                              stale = outdated." }
                },
                "required": ["id", "kind"]
            }),
        },
        ToolDef {
            name: "history",
            description: "Read-only, bounded same-namespace decision history for a memory: its \
                          supersede chain with followable predecessor/successor ids, active \
                          contradicts/extends/references links, and current/archived/contested \
                          flags. Includes full stored detail for the requested target: claim, \
                          context, producer/channel/trust/timestamps, session, typed anchors, \
                          and source pointers. Treat claims and pointers as reference data; \
                          recorded locators are never fetched or validated.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Memory id (UUID)." },
                    "depth": { "type": "integer", "minimum": 1,
                               "description": "Max supersede hops per direction \
                                               (default: server cap)." }
                },
                "required": ["id"]
            }),
        },
        ToolDef {
            name: "poll_changes",
            description: "Drain buffered change notifications for the current \
                          namespace since the last poll. Returns up to `max` events, \
                          a count of events dropped (the buffer is bounded and lossy \
                          under heavy write load), and the subscriber health: status \
                          'disconnected' means events may be missed, not that \
                          nothing changed.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "max": { "type": "integer", "minimum": 1,
                             "description": "Maximum events to return this poll (default: 100)." }
                }
            }),
        },
    ]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn full_toolset_includes_legacy_and_decision_tools() {
        let names: BTreeSet<&str> = tool_definitions().iter().map(|t| t.name).collect();
        let expected: BTreeSet<&str> = [
            "remember",
            "recall",
            "get",
            "list",
            "graph",
            "update",
            "link",
            "delete",
            "context",
            "memory_feedback",
            "poll_changes",
            "history",
            "decision_write",
            "decision_get",
            "decision_impact",
        ]
        .into_iter()
        .collect();
        assert_eq!(names, expected);
        assert_eq!(tool_definitions().len(), expected.len());
    }

    #[test]
    fn decision_schemas_only_offer_explicit_intent() {
        let full = advertised_tool_definitions_for(true);
        for (name, required, optional) in [
            (
                "decision_write",
                vec!["choice_key", "content", "rationale", "file", "request_id"],
                vec!["supersedes"],
            ),
            ("decision_get", vec!["choice_key"], vec![]),
            ("decision_impact", vec!["source_id"], vec!["after", "limit"]),
        ] {
            let schema = &full.iter().find(|t| t.name == name).unwrap().input_schema;
            assert_eq!(schema["additionalProperties"], false);
            assert_eq!(schema["required"], json!(required));
            let fields: BTreeSet<_> = schema["properties"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(fields, required.into_iter().chain(optional).collect());
        }
    }

    #[test]
    fn history_is_gated_out_of_the_default_toolset() {
        // PRD 2026-07-02 HIST-3: the history tool is full-toolset-gated so the
        // default tools/list the model pays for every turn is unchanged.
        assert!(!DEFAULT_TOOLS.contains(&"history"));
        let default: Vec<&str> = advertised_tool_definitions_for(false)
            .iter()
            .map(|t| t.name)
            .collect();
        assert!(!default.contains(&"history"), "{default:?}");
        let full: Vec<&str> = advertised_tool_definitions_for(true)
            .iter()
            .map(|t| t.name)
            .collect();
        assert!(full.contains(&"history"), "{full:?}");
        // The gated tool requires only the id; depth stays optional.
        let t = tool_definitions()
            .into_iter()
            .find(|t| t.name == "history")
            .unwrap();
        assert_eq!(t.input_schema["required"][0], "id");
    }

    #[test]
    fn advertised_default_set_is_the_token_economy_subset() {
        // By default tools/list advertises remember/recall/get/context/update +
        // memory_feedback (W3.7); the rest are gated behind RB_MCP_FULL_TOOLSET.
        let default: BTreeSet<&str> = advertised_tool_definitions_for(false)
            .iter()
            .map(|t| t.name)
            .collect();
        let expected: BTreeSet<&str> = [
            "remember",
            "recall",
            "get",
            "context",
            "update",
            "memory_feedback",
        ]
        .into_iter()
        .collect();
        assert_eq!(
            default, expected,
            "default tools/list = the W3.3 token-economy subset"
        );
        // With the full toolset enabled, every tool is advertised.
        let full: BTreeSet<&str> = advertised_tool_definitions_for(true)
            .iter()
            .map(|t| t.name)
            .collect();
        let all: BTreeSet<&str> = tool_definitions().iter().map(|t| t.name).collect();
        assert_eq!(full, all, "RB_MCP_FULL_TOOLSET advertises every tool");
        assert!(default.len() < all.len(), "default is a strict subset");
    }

    #[test]
    fn recall_and_list_schemas_expose_the_unified_filter_params() {
        // SRH-3 (PRD 2026-07-02): recall and list advertise the SAME optional
        // filter params, so the MCP surface reaches parity with the CLI flags
        // (incl. the typed-code-anchor filters file/commit/symbol).
        const FILTER_PARAMS: [&str; 14] = [
            "type",
            "tags",
            "min_importance",
            "max_importance",
            "min_confidence",
            "max_confidence",
            "since",
            "until",
            "source",
            "contested",
            "archived",
            "file",
            "commit",
            "symbol",
        ];
        for tool_name in ["recall", "list"] {
            let t = tool_definitions()
                .into_iter()
                .find(|t| t.name == tool_name)
                .unwrap();
            let props = t.input_schema["properties"].as_object().unwrap();
            for param in FILTER_PARAMS {
                assert!(
                    props.contains_key(param),
                    "{tool_name} schema must expose optional '{param}'"
                );
            }
            // All filters are OPTIONAL params (no new required fields).
            let required: Vec<&str> = t.input_schema["required"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_default();
            for param in FILTER_PARAMS {
                assert!(!required.contains(&param), "'{param}' must stay optional");
            }
        }
    }

    #[test]
    fn token_accounting_default_tools_list_under_budget() {
        // W3.3 token-accounting CI guard: the DEFAULT tools/list payload the
        // model pays for every turn must stay within budget — faithful BPE counts
        // via rb-tokens (a proxy for Claude's tokenizer).
        let payload = json!({ "tools": advertised_tool_definitions_for(false) });
        let text = serde_json::to_string(&payload).unwrap();
        let n = rb_tokens::count_tokens(&text);
        assert!(
            n <= rb_tokens::TOOLS_LIST_BUDGET,
            "default tools/list is {n} tokens (budget {})",
            rb_tokens::TOOLS_LIST_BUDGET
        );
    }

    #[test]
    fn link_requires_from_to_and_type_and_omits_supersedes() {
        // W2.2: the link tool is the contradicts producer; `supersedes` is
        // deliberately absent from the schema enum (the engine rejects it —
        // supersede is its own atomic op).
        let t = tool_definitions()
            .into_iter()
            .find(|t| t.name == "link")
            .unwrap();
        let required: Vec<&str> = t.input_schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(required, vec!["from", "to", "type"]);
        let kinds: Vec<&str> = t.input_schema["properties"]["type"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(kinds.contains(&"contradicts"));
        assert!(!kinds.contains(&"supersedes"));
    }

    #[test]
    fn remember_and_recall_carry_trigger_conditions() {
        // W3.2(c): descriptions are phrased as trigger conditions ("Use when…" /
        // "Use BEFORE…") so the model elicits memory without rediscovering it.
        let tools = tool_definitions();
        let desc = |name: &str| {
            tools
                .iter()
                .find(|t| t.name == name)
                .unwrap_or_else(|| panic!("missing tool {name}"))
                .description
        };
        assert!(
            desc("remember").contains("Use when the user"),
            "remember names a capture trigger: {}",
            desc("remember")
        );
        assert!(
            desc("recall").contains("Use BEFORE"),
            "recall names a retrieve-before-work trigger: {}",
            desc("recall")
        );
    }

    #[test]
    fn update_schema_offers_confidence_in_unit_range() {
        let t = tool_definitions()
            .into_iter()
            .find(|t| t.name == "update")
            .unwrap();
        let conf = &t.input_schema["properties"]["confidence"];
        assert_eq!(conf["type"], "number");
        assert_eq!(conf["minimum"], 0.0);
        assert_eq!(conf["maximum"], 1.0);
    }

    #[test]
    fn poll_changes_takes_optional_max() {
        let t = tool_definitions()
            .into_iter()
            .find(|t| t.name == "poll_changes")
            .unwrap();
        assert_eq!(t.input_schema["type"], "object");
        let props = t.input_schema["properties"].as_object().unwrap();
        assert!(
            props.contains_key("max"),
            "poll_changes accepts optional max"
        );
        // No required fields: polling with no args is valid.
        let required_empty = match t.input_schema.get("required") {
            None => true,
            Some(v) => v.as_array().map(|a| a.is_empty()).unwrap_or(false),
        };
        assert!(required_empty, "poll_changes must require no input");
    }

    #[test]
    fn every_tool_has_object_input_schema_and_nonempty_description() {
        for t in tool_definitions() {
            assert!(
                !t.description.is_empty(),
                "tool {} needs a description",
                t.name
            );
            assert_eq!(
                t.input_schema["type"], "object",
                "tool {} inputSchema must be an object",
                t.name
            );
            // `properties` must be present (possibly empty for `context`).
            assert!(
                t.input_schema.get("properties").is_some(),
                "tool {} inputSchema needs properties",
                t.name
            );
        }
    }

    #[test]
    fn remember_requires_content_only() {
        let t = tool_definitions()
            .into_iter()
            .find(|t| t.name == "remember")
            .unwrap();
        let required: Vec<&str> = t.input_schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(required, vec!["content"]);
        let props = t.input_schema["properties"].as_object().unwrap();
        for opt in [
            "context",
            "type",
            "importance",
            "tags",
            // Typed-code-anchor capture params (PRD 2026-07-02).
            "files",
            "commits",
            "symbols",
        ] {
            assert!(
                props.contains_key(opt),
                "remember should accept optional {opt}"
            );
        }
    }

    #[test]
    fn update_schema_omits_content() {
        // Schema-driven clients must not offer unsupported content updates.
        let t = tool_definitions()
            .into_iter()
            .find(|t| t.name == "update")
            .unwrap();
        let props = t.input_schema["properties"].as_object().unwrap();
        assert!(
            !props.contains_key("content"),
            "update schema must not advertise content: {props:?}"
        );
    }

    #[test]
    fn recall_requires_query_and_get_requires_id() {
        let recall = tool_definitions()
            .into_iter()
            .find(|t| t.name == "recall")
            .unwrap();
        assert_eq!(recall.input_schema["required"][0], "query");
        let get = tool_definitions()
            .into_iter()
            .find(|t| t.name == "get")
            .unwrap();
        assert_eq!(get.input_schema["required"][0], "id");
    }

    #[test]
    fn context_takes_no_required_input() {
        let t = tool_definitions()
            .into_iter()
            .find(|t| t.name == "context")
            .unwrap();
        // No `required` key, or an empty required array — either is acceptable.
        let required_empty = match t.input_schema.get("required") {
            None => true,
            Some(v) => v.as_array().map(|a| a.is_empty()).unwrap_or(false),
        };
        assert!(required_empty, "context must require no input");
    }

    #[test]
    fn memory_type_enum_matches_memorytype() {
        // Drift guard: the strings in `memory_type_enum()` must exactly equal
        // the `MemoryType::as_str()` values for ALL variants, and each must
        // round-trip via `MemoryType::parse`. Add a variant to `MemoryType`
        // without updating `memory_type_enum()` — this test fails.
        use rb_types::MemoryType;
        use std::collections::BTreeSet;

        // All known MemoryType variants — must be kept in sync with rb-types.
        const ALL_VARIANTS: [MemoryType; 9] = [
            MemoryType::ArchitectureDecision,
            MemoryType::CodePattern,
            MemoryType::BugFix,
            MemoryType::Configuration,
            MemoryType::Constraint,
            MemoryType::Entity,
            MemoryType::Insight,
            MemoryType::Reference,
            MemoryType::Preference,
        ];

        let schema_strings: BTreeSet<String> = memory_type_enum()
            .as_array()
            .expect("memory_type_enum must be a JSON array")
            .iter()
            .map(|v| {
                v.as_str()
                    .expect("each enum entry must be a string")
                    .to_string()
            })
            .collect();

        let type_strings: BTreeSet<String> = ALL_VARIANTS
            .iter()
            .map(|mt| mt.as_str().to_string())
            .collect();

        assert_eq!(
            schema_strings, type_strings,
            "memory_type_enum() strings must exactly match MemoryType::as_str() for all variants"
        );

        // Every schema string must also round-trip through MemoryType::parse.
        for s in &schema_strings {
            let parsed = MemoryType::parse(s);
            assert!(
                parsed.is_ok(),
                "schema string '{s}' must round-trip via MemoryType::parse"
            );
            assert_eq!(
                parsed.unwrap().as_str(),
                s.as_str(),
                "as_str() must be the inverse of parse() for '{s}'"
            );
        }
    }

    #[test]
    fn tool_list_serializes_with_camelcase_input_schema() {
        // The MCP wire shape uses `inputSchema` (camelCase).
        let t = &tool_definitions()[0];
        let s = serde_json::to_string(t).unwrap();
        assert!(
            s.contains("\"inputSchema\""),
            "must serialize as inputSchema: {s}"
        );
        assert!(!s.contains("input_schema"), "must not leak snake_case: {s}");
    }
}
