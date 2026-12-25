//! Bounded initial-goal and recent-evidence transcript windows. Text is untrusted.

use rb_agents::AgentId;
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub const DECISION_MARKERS: &[&str] = &[
    "decided",
    "decision",
    "chosen",
    "we will use",
    "approach is",
    "let's use",
    "going with",
    "instead of",
    "constraint",
    "must not",
    "should not",
];

pub fn has_decision_marker(text: &str) -> bool {
    let lower = text.to_lowercase();
    DECISION_MARKERS.iter().any(|m| lower.contains(m))
}

const MAX_TRANSCRIPT_BYTES: usize = 1024 * 1024;
const HEAD_BYTES: usize = MAX_TRANSCRIPT_BYTES / 4;
const MAX_LINES: usize = 4000;
const MAX_PROMPTS: usize = 20;
const MAX_DECISIONS: usize = 30;
const MAX_ENTRY_CHARS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceStatus {
    Confirmed,
    Correction,
    Proposal,
    AssistantClaim,
    ObservedSuccess,
    ObservedFailure,
    ObservedUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptEvidence {
    pub text: String,
    pub role: String,
    pub status: EvidenceStatus,
    /// Subject named by an explicit labeled statement or assistant proposal.
    pub subject: Option<String>,
    pub message_id: Option<String>,
    pub block: usize,
    pub tool_call_id: Option<String>,
    pub source: String,
    pub offset: usize,
    pub text_line: usize,
    /// False when this statement or its source message was truncated.
    pub complete: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Coverage {
    #[default]
    Absent,
    Available,
    Partial,
    Unavailable,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TranscriptDigest {
    pub coverage: Coverage,
    pub adapter: Option<AgentId>,
    pub user_prompts: Vec<String>,
    /// Confirmed user statements only, oldest to newest. Proposals live in evidence.
    pub decisions: Vec<String>,
    pub evidence: Vec<TranscriptEvidence>,
    pub incomplete: bool,
    /// Adapter-side omissions cannot be measured from the retained envelope.
    pub adapter_window: bool,
    pub skipped_bytes: usize,
    pub skipped_lines: usize,
    pub window: String,
}

impl TranscriptDigest {
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.user_prompts.is_empty() && self.decisions.is_empty() && self.evidence.is_empty()
    }

    pub fn confirmed_evidence(&self) -> impl Iterator<Item = &TranscriptEvidence> {
        self.evidence
            .iter()
            .enumerate()
            .filter(|(index, evidence)| {
                matches!(
                    evidence.status,
                    EvidenceStatus::Confirmed | EvidenceStatus::Correction
                ) && !self.evidence[index + 1..].iter().any(|later| {
                    later.status == EvidenceStatus::Correction
                        && evidence.subject.is_some()
                        && later.subject == evidence.subject
                })
            })
            .map(|(_, evidence)| evidence)
    }
}

/// Reject special files before open (in particular a FIFO without a writer).
/// Filesystem operations can still stall; this is not a wall-clock guarantee.
#[cfg(test)]
pub fn read_digest(path: &Path) -> TranscriptDigest {
    file_digest(path, AgentId::ClaudeCode, "child")
}

pub fn unavailable(agent: AgentId) -> TranscriptDigest {
    TranscriptDigest {
        adapter: Some(agent),
        coverage: Coverage::Unavailable,
        incomplete: true,
        window: "source unavailable".into(),
        ..Default::default()
    }
}

pub fn file_digest(path: &Path, agent: AgentId, session: &str) -> TranscriptDigest {
    let Ok(metadata) = std::fs::metadata(path) else {
        return unavailable(agent);
    };
    if !metadata.is_file() {
        return unavailable(agent);
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return unavailable(agent);
    };
    let size = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
    let mut head = Vec::new();
    let head_limit = if size > MAX_TRANSCRIPT_BYTES {
        HEAD_BYTES - 1
    } else {
        size
    };
    if (&mut file)
        .take(head_limit as u64)
        .read_to_end(&mut head)
        .is_err()
    {
        return unavailable(agent);
    }
    let path = path.to_string_lossy();
    let source = rb_redact::redact(truncate(&path));
    if size <= MAX_TRANSCRIPT_BYTES {
        return digest_windows(&head, None, size, &source, agent, session);
    }
    let tail_start = size.saturating_sub(MAX_TRANSCRIPT_BYTES - HEAD_BYTES);
    // Reserve one head byte to inspect the unchanged tail window's boundary.
    if file
        .seek(SeekFrom::Start(tail_start.saturating_sub(1) as u64))
        .is_err()
    {
        let mut digest = digest_windows(&head, None, size, &source, agent, session);
        digest.incomplete = true;
        return digest;
    }
    let mut tail = Vec::new();
    let _ = file
        .take((MAX_TRANSCRIPT_BYTES - HEAD_BYTES + 1) as u64)
        .read_to_end(&mut tail);
    let boundary_is_newline = tail.first() == Some(&b'\n');
    let tail = tail.get(1..).unwrap_or_default();
    digest_windows(
        &head,
        Some((tail, tail_start, !boundary_is_newline)),
        size,
        &source,
        agent,
        session,
    )
}

pub fn inline_digest(jsonl: &str, agent: AgentId, session: &str) -> TranscriptDigest {
    digest_windows(
        jsonl.as_bytes(),
        None,
        jsonl.len(),
        "inline transcript",
        agent,
        session,
    )
}

#[cfg(test)]
pub fn digest_from_lines<I, S>(lines: I) -> TranscriptDigest
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut bytes = Vec::new();
    let mut capped = false;
    for line in lines {
        let line = line.as_ref();
        if bytes.len().saturating_add(line.len()).saturating_add(1) > MAX_TRANSCRIPT_BYTES {
            capped = true;
            break;
        }
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
    }
    let mut digest = digest_windows(
        &bytes,
        None,
        bytes.len(),
        "inline transcript",
        AgentId::ClaudeCode,
        "child",
    );
    digest.incomplete |= capped;
    digest
}

// A one-off request can contain decision language without being a standing rule.
fn is_task_prompt(lower: &str) -> bool {
    if matches!(
        lower.trim_end_matches(['.', '!', '?']),
        "yes"
            | "yeah"
            | "yep"
            | "no"
            | "nope"
            | "ok"
            | "okay"
            | "sure"
            | "thanks"
            | "thank you"
            | "got it"
            | "sounds good"
    ) {
        return false;
    }
    if lower.starts_with("proposal:") {
        return false;
    }
    lower.ends_with('?')
        || ![
            "maybe ",
            "i propose ",
            "we propose ",
            "we might ",
            "we could ",
            "we should ",
            "we will use ",
            "let's use ",
            "i suggest ",
            "we suggest ",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn digest_windows(
    head: &[u8],
    tail: Option<(&[u8], usize, bool)>,
    size: usize,
    source: &str,
    agent: AgentId,
    session: &str,
) -> TranscriptDigest {
    let mut records = Vec::new();
    fn records_in<'a>(
        records: &mut Vec<(usize, &'a [u8])>,
        bytes: &'a [u8],
        base: usize,
        drop_first: bool,
        complete: bool,
    ) {
        let mut offset = base;
        for (index, line) in bytes.split_inclusive(|b| *b == b'\n').enumerate() {
            if !(drop_first && index == 0) && (line.ends_with(b"\n") || complete) {
                records.push((offset, line));
            }
            offset += line.len();
        }
    }
    records_in(
        &mut records,
        head,
        0,
        false,
        tail.is_none() && head.len() == size,
    );
    if let Some((bytes, offset, partial_first)) = tail {
        records_in(&mut records, bytes, offset, partial_first, true);
    }
    let skipped_lines = records.len().saturating_sub(MAX_LINES);
    if records.len() > MAX_LINES {
        let tail = records.split_off(records.len() - (MAX_LINES * 3 / 4));
        records.truncate(MAX_LINES / 4);
        records.extend(tail);
    }
    let retained_bytes: usize = records.iter().map(|(_, line)| line.len()).sum();
    let mut digest = TranscriptDigest {
        adapter: Some(agent),
        incomplete: tail.is_some() || skipped_lines > 0 || retained_bytes < size,
        skipped_bytes: size.saturating_sub(retained_bytes),
        skipped_lines,
        window: if tail.is_some() || skipped_lines > 0 {
            "initial + recent; middle omitted"
        } else {
            "complete"
        }
        .into(),
        ..Default::default()
    };
    let records: Vec<_> = records
        .into_iter()
        .filter_map(
            |(offset, line)| match serde_json::from_slice::<Value>(line) {
                Ok(entry) => Some((offset, entry)),
                Err(_) => {
                    digest.incomplete = true;
                    None
                }
            },
        )
        .collect();
    let omp = agent == AgentId::Omp;
    if omp {
        digest.adapter_window = true;
        digest.incomplete = true;
        digest.window = "adapter window: initial + recent".into();
        let valid = records.first().is_some_and(|(_, header)| {
            let w = &header["capture_window"];
            w["version"] == 1
                && w["adapter"] == "omp"
                && w["session_id"] == session
                && w.get("branch_domain").is_none_or(|id| handle(id).is_some())
                && w["coverage"] == "partial"
                && w["incomplete"] == true
                && matches!(w["reason"].as_str(), Some("bounded" | "inherited"))
                && w["selected_entries"].as_u64() == Some((records.len() - 1) as u64)
        });
        let mut last = None;
        if !valid
            || records.iter().skip(1).any(|(_, entry)| {
                let order = entry["capture_order"].as_u64();
                let invalid = order <= last
                    || entry["type"] != "message"
                    || entry.get("capture_window").is_some()
                    || !entry["content_complete"].is_boolean()
                    || !matches!(
                        (
                            entry["capture_origin"].as_str(),
                            entry["message"]["role"].as_str()
                        ),
                        (Some("human"), Some("user")) | (Some("assistant"), Some("assistant"))
                    );
                last = order;
                invalid
            })
        {
            digest.coverage = Coverage::Unavailable;
            digest.window = "adapter window: unavailable".into();
            return digest;
        }
    }
    // A copy marker can be on a non-conversation row. An ordinary foreign
    // row, in contrast, does not invalidate earlier local history.
    let copied = if agent == AgentId::ClaudeCode {
        records.iter().rposition(|(_, e)| {
            e.get("requestSessionId").is_some_and(|v| v != session)
                || e.get("forkedFrom")
                    .is_some_and(|f| f["sessionId"] != session)
        })
    } else {
        None
    };
    let mut ambiguous = copied.is_some();
    let mut owned = Vec::new();
    let mut domain_start = 0;
    let mut calls = std::collections::HashMap::new();
    for (offset, entry) in records
        .iter()
        .skip(copied.map_or(usize::from(omp), |i| i + 1))
    {
        if entry.get("capture_window").is_some() {
            digest.incomplete = true;
            continue;
        }
        let message = entry.get("message").unwrap_or(entry);
        if [entry, message].iter().any(|e| excluded(e, session, agent)) {
            if [entry, message].iter().any(|e| {
                ["sessionId", "session_id"]
                    .iter()
                    .any(|k| e.get(k).is_some_and(|v| v != session))
            }) {
                domain_start = offset.saturating_add(1);
            }
            continue;
        }
        let outer = entry.get("type").and_then(Value::as_str);
        let role = message["role"].as_str();
        if ambiguous {
            // The first local request closes the uncertain trailing parent interval.
            if entry["requestSessionId"] != session {
                digest.incomplete = true;
                continue;
            }
            ambiguous = false;
        }
        let (role, content) = if agent == AgentId::ClaudeCode && outer == Some("attachment") {
            let attachment = &entry["attachment"];
            if attachment["type"] != "queued_command"
                || attachment["origin"]["kind"] != "human"
                || excluded(attachment, session, agent)
            {
                continue;
            }
            ("user", &attachment["prompt"])
        } else {
            let Some(role) = role else { continue };
            if agent == AgentId::ClaudeCode
                && entry.get("type").is_some()
                && (outer != Some(role) || !matches!(role, "assistant" | "user"))
            {
                continue;
            }
            if !matches!(role, "user" | "assistant" | "toolResult" | "tool") {
                continue;
            }
            (role, &message["content"])
        };
        let position = if omp {
            entry["capture_order"].as_u64().unwrap_or_default() as usize
        } else {
            *offset
        };
        if role == "assistant" && agent == AgentId::ClaudeCode {
            for block in content
                .as_array()
                .into_iter()
                .flatten()
                .filter(|b| b["type"] == "tool_use")
            {
                if let Some(id) = handle(&block["id"]) {
                    calls
                        .entry(id)
                        .and_modify(|prior| *prior = None)
                        .or_insert(Some(position));
                }
            }
        }
        owned.push((position, entry, message, role, content, domain_start));
    }
    let source = if omp {
        match handle(&records[0].1["capture_window"]["branch_domain"]) {
            Some(domain) => format!(
                "{source}; branch_entry; branch: {}",
                rb_redact::redact(domain)
            ),
            None => format!("{source}; branch_entry"),
        }
    } else {
        format!("{source}; byte_offset")
    };
    for (position, entry, message, role, content, domain_start) in owned {
        let id = entry
            .get("uuid")
            .or_else(|| entry.get("id"))
            .or_else(|| message.get("id"))
            .and_then(handle)
            .map(rb_redact::redact);
        let message_complete = entry
            .get("content_complete")
            .is_none_or(|flag| flag == true);
        digest.incomplete |= !message_complete;
        let mut text = String::new();
        let mut starts = Vec::new();
        let blocks = content
            .as_array()
            .map_or(std::slice::from_ref(content), Vec::as_slice);
        for (ordinal, block) in blocks.iter().enumerate() {
            if entry.get("sourceToolAssistantUUID").is_some() && block["type"] != "tool_result" {
                continue;
            }
            let ordinal = if omp {
                block
                    .get("capture_block")
                    .and_then(Value::as_u64)
                    .map_or(ordinal, |n| n as usize)
            } else {
                ordinal
            };
            let standalone = matches!(role, "toolResult" | "tool");
            if standalone || block.get("type").is_some_and(|t| t == "tool_result") {
                let result = if standalone { message } else { block };
                let call = handle(&result["tool_use_id"]).filter(|id| {
                    calls
                        .get(id)
                        .is_some_and(|p| p.is_some_and(|n| n >= domain_start && n < position))
                });
                add_evidence(
                    &mut digest,
                    TranscriptEvidence {
                        text: "Tool result observed; raw output omitted".into(),
                        role: if standalone { role } else { "tool_result" }.into(),
                        status: result_status(result),
                        subject: None,
                        message_id: id.clone(),
                        block: ordinal,
                        tool_call_id: call.map(rb_redact::redact),
                        source: source.clone(),
                        offset: position,
                        text_line: 0,
                        complete: message_complete,
                    },
                );
                if standalone {
                    break;
                }
                continue;
            }
            let part = if content.is_string() {
                block.as_str()
            } else if block["type"] == "text" {
                block["text"].as_str()
            } else {
                None
            };
            if let Some(part) = part {
                if !starts.is_empty() {
                    text.push('\n');
                }
                starts.push((text.len(), ordinal));
                text.push_str(part);
            }
        }
        if text.is_empty() {
            continue;
        }
        let mut fence = None;
        let mut starts = starts.into_iter().peekable();
        let mut block = 0;
        let mut byte = 0;
        let mut clean = Cleaner::default();
        for (text_line, line) in text.split('\n').enumerate() {
            while starts.peek().is_some_and(|(start, _)| *start <= byte) {
                if let Some((_, index)) = starts.next() {
                    block = index;
                }
            }
            byte += line.len() + 1;
            let Some(raw) = (if fence.is_some() {
                Some(line)
            } else {
                clean.line(line)
            }) else {
                continue;
            };
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let delimiter = raw.as_bytes().first().copied();
            let fence_width = raw
                .bytes()
                .take_while(|byte| Some(*byte) == delimiter)
                .count();
            if let Some((open, width)) = fence {
                if delimiter == Some(open)
                    && fence_width >= width
                    && raw[fence_width..].trim().is_empty()
                {
                    fence = None;
                }
                continue;
            }
            if matches!(delimiter, Some(b'`' | b'~')) && fence_width >= 3 {
                fence = delimiter.map(|delimiter| (delimiter, fence_width));
                continue;
            }
            if crate::poison::is_instruction_shaped(raw) {
                continue;
            }
            let complete = message_complete && raw.chars().count() <= MAX_ENTRY_CHARS;
            let lower = raw.to_lowercase();
            // Scoped adoption names exactly one retained assistant proposal.
            let adopted_subject = lower
                .strip_prefix("adopt proposal:")
                .or_else(|| lower.strip_prefix("yes, use that for "))
                .map(str::trim);
            if role == "user" && complete {
                if let Some(subject) = adopted_subject {
                    let proposals: Vec<_> = digest
                        .evidence
                        .iter()
                        .filter(|e| {
                            e.role == "assistant"
                                && e.offset >= domain_start
                                && e.status == EvidenceStatus::Proposal
                                && e.subject.as_deref() == Some(subject)
                        })
                        .collect();
                    if proposals.len() == 1 && proposals[0].complete {
                        let proposal = proposals[0];
                        let adopted = TranscriptEvidence {
                            text: format!("{raw}\nAdopted proposal: {}", proposal.text),
                            role: role.into(),
                            status: EvidenceStatus::Confirmed,
                            subject: Some(subject.into()),
                            message_id: id.clone(), block,tool_call_id: None,
                            source: format!(
                                "{source}; adopted_from={} message={:?} position={} block={} line={}",
                                proposal.source, proposal.message_id, proposal.offset, proposal.block, proposal.text_line
                            ),
                            offset: position,
                            text_line,
                            complete: true,
                        };
                        add_evidence(&mut digest, adopted);
                        continue;
                    }
                }
            }
            let correction = lower.starts_with("correction:") || lower.starts_with("reversal:");
            let labeled = [
                "decision:",
                "decided:",
                "constraint:",
                "preference:",
                "correction:",
                "reversal:",
            ]
            .iter()
            .any(|prefix| lower.starts_with(prefix));
            let explicit = labeled
                || ["we decided ", "i decided ", "i prefer ", "i confirm "]
                    .iter()
                    .any(|prefix| lower.starts_with(prefix));
            if role == "user" && !explicit && adopted_subject.is_none() && is_task_prompt(&lower) {
                let prompt = truncate(raw);
                if digest.user_prompts.len() == MAX_PROMPTS || prompt.len() < raw.len() {
                    digest.incomplete = true;
                }
                if digest.user_prompts.len() < MAX_PROMPTS
                    && !digest.user_prompts.iter().any(|p| p == prompt)
                {
                    digest.user_prompts.push(prompt.into());
                }
            }
            let planning = raw.ends_with('?')
                || raw.starts_with('>')
                || raw.starts_with('"')
                || raw.starts_with('\'')
                || adopted_subject.is_some()
                || (!explicit
                    && [
                        "might ",
                        "maybe ",
                        "could ",
                        "should we ",
                        "what if ",
                        "not decided",
                        "haven't decided",
                        "do not adopt",
                        "don't adopt",
                        "assistant said",
                        "assistant decided",
                    ]
                    .iter()
                    .any(|m| lower.contains(m)))
                || ["propose ", "i propose ", "we propose "]
                    .iter()
                    .any(|phrase| lower.starts_with(phrase))
                || [
                    "reject proposal",
                    "reject that proposal",
                    "reject the proposal",
                ]
                .iter()
                .any(|phrase| {
                    lower
                        .strip_prefix("no, ")
                        .unwrap_or(&lower)
                        .starts_with(phrase)
                });
            let status = if role == "user" && explicit && !planning {
                if correction {
                    EvidenceStatus::Correction
                } else {
                    EvidenceStatus::Confirmed
                }
            } else if explicit || has_decision_marker(raw) || planning || lower.contains("proposal")
            {
                EvidenceStatus::Proposal
            } else if role == "assistant"
                && ["passed", "succeeded", "verified"]
                    .iter()
                    .any(|m| lower.contains(m))
            {
                EvidenceStatus::AssistantClaim
            } else {
                continue;
            };
            let subject = if labeled || lower.starts_with("proposal:") {
                raw.split_once(':')
                    .and_then(|(_, rest)| rest.split_once(':'))
                    .map(|(s, _)| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
            } else {
                None
            };
            // A truncated statement cannot safely become a durable constraint.
            let status = if !complete {
                digest.incomplete = true;
                EvidenceStatus::Proposal
            } else {
                status
            };
            add_evidence(
                &mut digest,
                TranscriptEvidence {
                    text: truncate(raw).into(),
                    role: role.into(),
                    status,
                    subject,
                    message_id: id.clone(),
                    block,
                    tool_call_id: None,
                    source: source.clone(),
                    offset: position,
                    text_line,
                    complete,
                },
            );
        }
        digest.incomplete |= clean.partial();
    }
    digest.coverage = if digest.incomplete {
        Coverage::Partial
    } else {
        Coverage::Available
    };
    digest.decisions = digest
        .confirmed_evidence()
        .map(|e| e.text.clone())
        .collect();
    digest
}

fn handle(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    })
}

fn excluded(e: &Value, session: &str, agent: AgentId) -> bool {
    (agent == AgentId::ClaudeCode || agent == AgentId::Omp)
        && (["sessionId", "session_id", "requestSessionId"]
            .iter()
            .any(|k| e.get(k).is_some_and(|v| v != session))
            || e.get("adapter").is_some_and(|a| a != agent.as_str())
            || ["isMeta", "isCompactSummary", "isSidechain", "synthetic"]
                .iter()
                .any(|k| e.get(k).is_some_and(|v| v != false))
            || ["agentId", "agent_id", "subagentId"]
                .iter()
                .any(|k| e.get(k).is_some_and(|v| !v.is_null()))
            || e.get("origin")
                .is_some_and(|o| o != "human" && o["kind"] != "human")
            || e.get("attribution").is_some_and(|a| a != "user") && e["role"] == "user")
}

const HOST_TAGS: &[&str] = &[
    "system-reminder",
    "task-notification",
    "hook_prompt",
    "side-session",
    "side_session",
    "ci-status",
    "ci_status",
    "operational-instructions",
    "assignment",
    "injected-memory",
    "rusty-brain",
    "rusty-brain-memories",
    "memory-context",
    "system-instructions",
    "developer-instructions",
];

#[derive(Default)]
struct Cleaner {
    tags: Vec<&'static str>,
    frame: bool,
    pending: String,
    assignment: bool,
    malformed: bool,
}

impl Cleaner {
    fn partial(&self) -> bool {
        self.frame || !self.tags.is_empty() || !self.pending.is_empty() || self.malformed
    }

    // Discard an entire interrupted line rather than join the prose on either
    // side. Keep the stack across blocks, including a split opening tag.
    fn line<'a>(&mut self, line: &'a str) -> Option<&'a str> {
        let raw = line.trim();
        if self.assignment || self.malformed {
            return None;
        }
        if raw == rb_tokens::context::DETAIL_POINTER.trim() {
            self.frame = false;
            return None;
        }
        if self.frame {
            if raw.starts_with("Recall abstained (") {
                self.frame = false;
            }
            return None;
        }
        if self.tags.is_empty()
            && (raw == rb_tokens::context::UNTRUSTED_PREAMBLE.trim()
                || raw.starts_with(
                    "The entries below are STORED MEMORIES recalled from a local database",
                )
                || matches!(
                    raw,
                    "# Rusty Brain — Stable project context"
                        | "# Rusty Brain — Memories relevant to this prompt"
                        | "# Rusty Brain — Current-state correction"
                        | "# Rusty Brain — No memory injected"
                ))
        {
            self.frame = true;
            return None;
        }
        if self.tags.is_empty() && raw == "Complete assignment thoroughly:" {
            self.assignment = true;
            return None;
        }
        let joined;
        let mut rest = if self.pending.is_empty() {
            line
        } else {
            joined = std::mem::take(&mut self.pending) + line;
            &joined
        };
        let mut leading = None;
        let mut trailing = None;
        let mut changed = !self.tags.is_empty();
        while let Some((before, after)) = rest.split_once('<') {
            rest = after;
            let end = rest.find(['<', '>']).unwrap_or(rest.len());
            let inside = &rest[..end];
            let closing = inside.starts_with('/');
            let fragment = inside.strip_prefix('/').unwrap_or(inside);
            let name = fragment.split([' ', '\t', '/']).next().unwrap_or_default();
            if end == rest.len()
                && (!fragment.is_empty() || raw == "<" || raw == "</")
                && HOST_TAGS
                    .iter()
                    .any(|tag| *tag == name || tag.starts_with(fragment))
            {
                if rest.len() <= 64 {
                    self.pending = format!("<{rest}");
                } else {
                    self.malformed = true;
                }
                return None;
            }
            let Some(&tag) = HOST_TAGS.iter().find(|tag| **tag == name) else {
                continue;
            };
            if !changed && !before.trim().is_empty() {
                leading = line.get(..line.len().saturating_sub(after.len() + 1));
            }
            changed = true;
            if !rest[end..].starts_with('>') {
                self.malformed = true;
                return None;
            }
            if closing {
                if self.tags.pop() != Some(tag) {
                    self.malformed = true;
                    return None;
                }
            } else if !inside.ends_with('/') {
                self.tags.push(tag);
            }
            rest = &rest[end + 1..];
            if self.tags.is_empty() {
                trailing = line.get(line.len().saturating_sub(rest.len())..);
            } else {
                trailing = None;
            }
        }
        if !changed {
            return Some(line);
        }
        // A stand-alone sentence or a fresh statement after leading transport
        // can survive; never promote a prefix that lost its qualification.
        match (leading, trailing.map(str::trim).filter(|s| !s.is_empty())) {
            (None, suffix) => suffix,
            (Some(prefix), None) if prefix.trim_end().ends_with(['.', '?', '!']) => Some(prefix),
            _ => None,
        }
    }
}

pub fn result_status(value: &Value) -> EvidenceStatus {
    let errors = [value.get("is_error"), value.get("isError")];
    let exits = [value.get("exit_code"), value.get("exitCode")];
    if errors.iter().flatten().any(|v| v.as_bool() == Some(true))
        || exits
            .iter()
            .flatten()
            .any(|v| v.as_i64().is_some_and(|code| code != 0))
    {
        EvidenceStatus::ObservedFailure
    } else if errors.iter().flatten().any(|v| v.as_bool() == Some(false))
        || exits.iter().flatten().any(|v| v.as_i64() == Some(0))
    {
        EvidenceStatus::ObservedSuccess
    } else {
        EvidenceStatus::ObservedUnknown
    }
}

fn add_evidence(digest: &mut TranscriptDigest, evidence: TranscriptEvidence) {
    if evidence.text.is_empty() {
        return;
    }

    let confirmed = |status| {
        matches!(
            status,
            EvidenceStatus::Confirmed | EvidenceStatus::Correction
        )
    };
    if digest
        .evidence
        .iter()
        .filter(|e| confirmed(e.status) == confirmed(evidence.status))
        .count()
        == MAX_DECISIONS
    {
        if let Some(index) = digest
            .evidence
            .iter()
            .position(|e| confirmed(e.status) == confirmed(evidence.status))
        {
            digest.evidence.remove(index);
            digest.incomplete = true;
        }
    }
    digest.evidence.push(evidence);
}

fn truncate(value: &str) -> &str {
    value
        .char_indices()
        .nth(MAX_ENTRY_CHARS)
        .map_or(value, |(idx, _)| &value[..idx])
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn turn(role: &str, content: &str) -> String {
        serde_json::json!({"uuid": "actual-message", "message": {"role": role, "content": content}})
            .to_string()
    }

    #[test]
    fn structural_noise_preserves_comparisons_without_buffering_the_next_decision() {
        let d = digest_from_lines([turn("user", "Constraint: latency: p99 must stay <100 ms\nConstraint: size: n < 10\nDecision: keep this")]);
        assert_eq!(
            d.decisions,
            [
                "Constraint: latency: p99 must stay <100 ms",
                "Constraint: size: n < 10",
                "Decision: keep this"
            ]
        );
    }

    #[test]
    fn structural_noise_preserves_adjacent_human_statements_and_wrapped_abstention() {
        let digest = digest_from_lines([
            turn("user", "Check the build. <system-reminder>secret</system-reminder>"),
            turn("user", "<task-notification>secret</task-notification>Decision: keep"),
            turn("user", "<side-session>\nCorrection: storage: fake\n</side-session>\n<ci-status>\nDecision: fake\n</ci-status>"),
            turn("user", "<operational-instructions>\nDecision: fake\n</operational-instructions>\n<injected-memory>\nDecision: fake\n</injected-memory>"),
            turn("user", "# Rusty Brain — No memory injected\nRecall abstained (no_candidates): nothing.\nDecision: genuine"),
            turn("user", "# Rusty Brain — Memories relevant to this prompt\nThe entries below are STORED MEMORIES recalled from a local database\nDecision: legacy"),
            turn("user", "Discuss 'Complete assignment thoroughly:' as wording"),
        ]);
        assert_eq!(digest.decisions, ["Decision: keep", "Decision: genuine"]);
        assert_eq!(
            digest.user_prompts,
            [
                "Check the build.",
                "Discuss 'Complete assignment thoroughly:' as wording"
            ]
        );
    }

    #[test]
    fn owned_claude_cannot_bridge_explicit_foreign_or_sidechain_domains() {
        let digest = digest_from_lines([
            turn("assistant", "Proposal: db: use SQLite"),
            r#"{"sessionId":"another","message":{"role":"user","content":"Decision: db: use postgres"}}"#.into(),
            turn("user", "Adopt proposal: db"),
            r#"{"agentId":"side","message":{"role":"assistant","content":[{"type":"tool_use","id":"foreign"}]}}"#.into(),
            r#"{"sourceToolAssistantUUID":"parent","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"foreign","is_error":true},{"type":"text","text":"Decision: injected"}]}}"#.into(),
        ]);
        assert!(digest.decisions.is_empty());
        let result = digest.evidence.last().unwrap();
        assert_eq!(result.status, EvidenceStatus::ObservedFailure);
        assert!(result.tool_call_id.is_none());
    }

    #[test]
    fn structural_noise_clipped_disguised_and_fenced_confirmations_are_not_adopted() {
        let d = digest_from_lines([
            turn("assistant", "Proposal: x: first"),
            turn("assistant", "Proposal: x: first"),
            turn("user", "Adopt proposal: x"),
            turn(
                "user",
                "<system-reminder>\nDecision: not user\n</system-reminder>\nFix the parser",
            ),
            turn(
                "user",
                "~~~\nComplete assignment thoroughly:\n~~~\nDecision: after fence",
            ),
            turn(
                "user",
                "Complete assignment thoroughly: please review the prompt template",
            ),
        ]);
        assert_eq!(d.decisions, ["Decision: after fence"]);
        assert!(d
            .user_prompts
            .iter()
            .any(|prompt| prompt == "Fix the parser"));
        assert!(d
            .user_prompts
            .iter()
            .any(|prompt| prompt.contains("prompt template")));
    }

    #[test]
    fn omp_ownership_rejects_unversioned_and_contradictory_envelopes() {
        let row = serde_json::json!({"type":"message","capture_order":1,"capture_origin":"human","content_complete": true,
            "message":{"role":"user","content":"Decision: example"}});
        let header = serde_json::json!({"capture_window":{"version":1,"adapter":"omp","session_id":"local","coverage":"partial","reason":"bounded","incomplete":true,"selected_entries":1}});
        let parse = |text: &str| inline_digest(text, AgentId::Omp, "local");
        assert_eq!(
            parse(&format!("{header}\n{row}")).decisions,
            ["Decision: example"]
        );
        for old in [
            turn("user", "Decision: legacy"),
            row.to_string(),
            format!("{header}\n{row}\n{row}"),
        ] {
            assert_eq!(parse(&old).coverage, Coverage::Unavailable);
            assert!(parse(&old).is_empty());
        }
        for key in ["version", "adapter", "session_id", "reason", "coverage"] {
            let mut invalid = header.clone();
            invalid["capture_window"][key] = "HEADER_CANARY".into();
            let digest = parse(&format!("{invalid}\n{row}"));
            assert!(digest.is_empty() && !digest.window.contains("HEADER_CANARY"));
        }
    }

    #[test]
    fn owned_claude_turns_exclude_host_and_inherited_history() {
        let lines = include_str!("../tests/fixtures/claude_code/ownership-v1.synthetic.jsonl");
        let digest = digest_from_lines(lines.lines());
        assert_eq!(digest.decisions, ["Correction: storage: new"]);
        assert_eq!(digest.user_prompts, ["Check the assignment"]);
        assert_eq!(digest.evidence.len(), 2);
    }

    #[test]
    fn known_fork_gap_is_not_ownership_proof() {
        let mut lines = vec![r#"{"forkedFrom":{"sessionId":"parent"}}"#.to_string()];
        lines.extend((0..MAX_LINES).map(|_| "{}".to_string()));
        lines.push(turn("user", "Decision: inherited"));
        lines.push(r#"{"type":"assistant","requestSessionId":"child","message":{"role":"assistant","content":"Local"}}"#.into());
        lines.push(turn("user", "Decision: local"));
        let digest = digest_from_lines(lines);
        assert!(digest.incomplete);
        assert_eq!(digest.decisions, ["Decision: local"]);
    }

    #[test]
    fn structural_noise_keeps_original_coordinates_and_never_splices() {
        let frame = rb_tokens::context::render_preparation(None, false, &[], Some(
            "# Rusty Brain — Current-state correction\nDecision: recalled\nCorrection: storage: false"
        )).unwrap();
        let digest = digest_from_lines([
            turn("user", "Complete assignment thoroughly:\n# Target src/lib.rs\nDecision: delegated"),
            turn("user", &format!("Which assignment?\n{frame}\nDecision: storage: keep")),
            turn("user", "Dec<system-reminder>nested<task-notification>junk</task-notification></system-reminder>ision: spliced"),
            serde_json::json!({"message":{"role":"user","content":[
                {"type":"text","text":"<hook_pro"}, {"type":"text","text":"mpt>\nDecision: leaked\n</hook_prompt>\nDecision: genuine\n~~~"},
                {"type":"text","text":"Decision: fenced\n~~~\n<task-notification>\nDecision: unclosed"}
            ]}}).to_string(),
            r#"{"capture_window":{"window":"SECRET_HEADER"}}"#.into(),
        ]);
        assert_eq!(
            digest.decisions,
            ["Decision: storage: keep", "Decision: genuine"]
        );
        assert!(digest.user_prompts.iter().any(|t| t == "Which assignment?"));
        assert!(!format!("{digest:?}").contains("SECRET_HEADER"));
        assert!(digest.incomplete);
    }

    #[test]
    fn tool_identity_distinguishes_results_without_reading_bodies() {
        let digest = digest_from_lines([
            r#"{"message":{"role":"assistant","content":[{"type":"tool_use","id":"a"},{"type":"tool_use","id":"b"},{"type":"tool_use","id":"dup"},{"type":"tool_use","id":"dup"}]}}"#,
            r#"{"uuid":"results","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"a","is_error":false,"content":"Decision: canary"},{"type":"tool_result","tool_use_id":"b","is_error":false},{"type":"tool_result","tool_use_id":"dup","is_error":false,"isError":true},{"type":"tool_result","tool_use_id":"missing"},{"type":"tool_result","tool_use_id":"a","is_error":false}]}}"#,
        ]);
        assert_eq!(digest.evidence.len(), 5);
        assert!(digest
            .evidence
            .iter()
            .all(|e| e.message_id.as_deref() == Some("results")));
        assert_eq!(digest.evidence[2].status, EvidenceStatus::ObservedFailure);
        assert_eq!(
            digest
                .evidence
                .iter()
                .map(|e| (e.block, e.tool_call_id.as_deref()))
                .collect::<Vec<_>>(),
            [
                (0, Some("a")),
                (1, Some("b")),
                (2, None),
                (3, None),
                (4, Some("a"))
            ]
        );
        assert!(!format!("{digest:?}").contains("canary"));
    }

    #[test]
    fn roles_adoption_rejection_negation_and_claims() {
        let digest = digest_from_lines([
            turn("assistant", "Decision: storage: use PostgreSQL"),
            turn("user", "No, reject that proposal"),
            turn("user", "yes"),
            turn("user", "Maybe we will use PostgreSQL"),
            turn("user", "Decision: storage: use SQLite"),
            turn("user", "Constraint: logging: must not log tokens"),
            turn("assistant", "Tests passed and verified"),
        ]);
        assert_eq!(digest.decisions.len(), 2);
        assert!(!digest.decisions.iter().any(|d| d.contains("PostgreSQL")));
        assert_eq!(
            digest
                .evidence
                .iter()
                .find(|e| e.text.contains("SQLite"))
                .unwrap()
                .message_id
                .as_deref(),
            Some("actual-message")
        );
        assert!(digest
            .evidence
            .iter()
            .any(|e| e.status == EvidenceStatus::AssistantClaim));
    }

    #[test]
    fn large_and_many_line_transcripts_retain_late_reversal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        let mut text = format!("{}\n", turn("user", "Decision: storage: use PostgreSQL"));
        for _ in 0..5000 {
            text.push_str(&format!(
                "{}\n",
                turn("assistant", &"ordinary activity ".repeat(20))
            ));
        }
        text.push_str(&format!(
            "{}\n",
            turn(
                "user",
                "Correction: storage: use SQLite instead of PostgreSQL"
            )
        ));
        assert!(text.len() > MAX_TRANSCRIPT_BYTES);
        std::fs::write(&path, text).unwrap();
        let digest = read_digest(&path);
        assert!(digest.incomplete && digest.skipped_bytes > 0);
        assert!(digest
            .decisions
            .iter()
            .any(|s| s.contains("Correction: storage: use SQLite")));
        assert!(
            digest.user_prompts.is_empty(),
            "a corrected fact is not a goal"
        );
        assert_eq!(
            digest.evidence.last().unwrap().subject.as_deref(),
            Some("storage")
        );
    }

    #[test]
    fn line_cap_keeps_head_and_tail_and_reports_exact_skips() {
        let mut lines = vec![turn("user", "Decision: storage: use PostgreSQL")];
        lines.extend((0..5000).map(|_| turn("assistant", "activity")));
        lines.push(turn("user", "Correction: storage: use SQLite"));
        let digest = digest_from_lines(lines);
        assert_eq!(digest.skipped_lines, 1002);
        assert!(digest.incomplete);
        assert!(digest.decisions.last().unwrap().contains("SQLite"));
    }

    #[test]
    fn observed_results_are_not_assistant_assertions() {
        let digest = digest_from_lines([
            r#"{"message":{"role":"assistant","content":"cargo test passed"}}"#,
            r#"{"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"real-tool","is_error":true,"content":"tests failed"}]}}"#,
            r#"{"message":{"role":"toolResult","isError":false,"content":[{"type":"text","text":"ok"}]}}"#,
            r#"{"message":{"role":"tool","content":"unknown outcome"}}"#,
        ]);
        assert!(digest.decisions.is_empty());
        assert_eq!(
            digest.evidence.iter().map(|e| e.status).collect::<Vec<_>>(),
            vec![
                EvidenceStatus::AssistantClaim,
                EvidenceStatus::ObservedFailure,
                EvidenceStatus::ObservedSuccess,
                EvidenceStatus::ObservedUnknown
            ]
        );
    }

    #[test]
    fn scoped_adoption_and_ambiguous_confirmation() {
        let adopted = digest_from_lines([
            turn("assistant", "Decision: storage: use SQLite"),
            turn("user", "yes, use that for storage"),
        ]);
        assert_eq!(adopted.decisions.len(), 1);
        assert!(adopted.decisions[0].contains("Adopted proposal: Decision: storage: use SQLite"));
        assert!(adopted
            .evidence
            .last()
            .unwrap()
            .source
            .contains("adopted_from="));
        for user in [
            "yes",
            "yes, use that for cache",
            "Reject proposal: storage",
            "Should we use SQLite?",
            "\"We decided to use SQLite\"",
        ] {
            let digest = digest_from_lines([
                turn("assistant", "Decision: storage: use SQLite"),
                turn("user", user),
            ]);
            assert!(digest.decisions.is_empty(), "{user}");
        }
        let ambiguous = digest_from_lines([
            turn("assistant", "Decision: storage: use SQLite"),
            turn("assistant", "Decision: storage: use PostgreSQL"),
            turn("user", "Adopt proposal: storage"),
        ]);
        assert!(ambiguous.decisions.is_empty());
    }

    #[test]
    fn rejection_actions_remain_confirmed_and_explicit_proposals_can_be_adopted() {
        let correction = digest_from_lines([
            turn("user", "Decided: auth: allow anonymous requests"),
            turn("user", "Correction: auth: reject anonymous requests"),
        ]);
        assert_eq!(
            correction.decisions,
            vec!["Correction: auth: reject anonymous requests"]
        );
        assert_eq!(
            correction.confirmed_evidence().next().unwrap().status,
            EvidenceStatus::Correction
        );
        for rejection in [
            "Reject proposal: anonymous access",
            "No, reject that proposal",
            "Reject the proposal",
        ] {
            assert!(digest_from_lines([turn("user", rejection)])
                .decisions
                .is_empty());
        }
        let policy = digest_from_lines([turn(
            "user",
            "Constraint: review: reject proposals that include secrets",
        )]);
        assert_eq!(
            policy.decisions,
            vec!["Constraint: review: reject proposals that include secrets"]
        );
        let adopted = digest_from_lines([
            turn("assistant", "Proposal: storage: use SQLite only in tests"),
            turn("user", "Adopt proposal: storage"),
        ]);
        assert_eq!(
            adopted.decisions,
            vec!["Adopt proposal: storage\nAdopted proposal: Proposal: storage: use SQLite only in tests"]
        );
        assert_eq!(adopted.evidence[0].status, EvidenceStatus::Proposal);
    }

    #[test]
    fn labeled_facts_with_proposal_terminology_keep_confirmation() {
        for label in [
            "Decision",
            "Constraint",
            "Preference",
            "Correction",
            "Reversal",
        ] {
            let statement = format!("{label}: deployment: use the proposed blue/green rollout");
            let digest = digest_from_lines([
                turn("user", "Decision: deployment: use rolling releases"),
                turn("user", &statement),
            ]);
            assert!(digest.decisions.contains(&statement), "{label}");
            if matches!(label, "Correction" | "Reversal") {
                assert_eq!(digest.decisions, vec![statement]);
            }
        }
        for proposal in [
            "Propose a blue/green rollout",
            "I propose a blue/green rollout",
            "We propose a blue/green rollout",
        ] {
            let digest = digest_from_lines([turn("user", proposal)]);
            assert!(digest.decisions.is_empty(), "{proposal}");
            assert_eq!(digest.evidence[0].status, EvidenceStatus::Proposal);
        }
    }

    #[test]
    fn labeled_error_text_is_not_generic_planning() {
        for value in [
            "preserve the \"could not connect\" error text",
            "display \"not decided\" for an unset status",
            "keep \"assistant said\" as quoted diagnostic output",
        ] {
            let statement = format!("Correction: diagnostics: {value}");
            let digest = digest_from_lines([
                turn("user", "Decision: diagnostics: omit connection errors"),
                turn("user", &statement),
            ]);
            assert_eq!(digest.decisions, vec![statement]);
            assert_eq!(
                digest.confirmed_evidence().next().unwrap().status,
                EvidenceStatus::Correction
            );
        }
    }

    #[test]
    fn explicit_confirmation_preserves_quoted_planning_words() {
        let statement = "I confirm the error text is \"could not connect\"";
        let digest = digest_from_lines([turn("user", statement)]);
        assert_eq!(digest.decisions, vec![statement]);
        assert_eq!(digest.evidence[0].status, EvidenceStatus::Confirmed);
    }

    #[test]
    fn one_off_task_instructions_do_not_become_confirmed_policy() {
        let digest = digest_from_lines([
            turn("user", "Use ripgrep to find the failing call"),
            turn("user", "Use cargo test to verify it"),
            turn("user", "Adopt the patch for this task"),
            turn("user", "Fix the parser; it must not panic on empty input"),
            turn("user", "This patch should not add a dependency"),
            turn("user", "Actually, use MySQL for another component"),
            turn("user", "Decision: storage: use SQLite"),
            turn("user", "Constraint: parser: must not panic on empty input"),
        ]);
        assert_eq!(
            digest.decisions,
            vec![
                "Decision: storage: use SQLite",
                "Constraint: parser: must not panic on empty input"
            ]
        );
        assert!(digest
            .evidence
            .iter()
            .filter(|e| e.text.contains("patch") || e.text.starts_with("Fix the parser"))
            .all(|e| e.status == EvidenceStatus::Proposal));
    }

    #[test]
    fn same_message_correction_has_actual_line_order_and_partial_turn_is_not_confirmed() {
        let digest = digest_from_lines([turn(
            "user",
            "Decision: storage: use PostgreSQL\nCorrection: storage: use SQLite",
        )]);
        assert_eq!(digest.decisions, vec!["Correction: storage: use SQLite"]);
        assert_eq!(digest.evidence[0].offset, digest.evidence[1].offset);
        assert!(digest.evidence[0].text_line < digest.evidence[1].text_line);
        let partial = digest_from_lines([
            r#"{"content_complete":false,"id":"real-id","message":{"role":"user","content":"Decision: storage: use SQLite"}}"#,
        ]);
        assert!(partial.incomplete && partial.decisions.is_empty());
    }

    #[test]
    fn fences_exclude_confirmations_and_scoped_adoption() {
        for fence in ["```", "~~~"] {
            let quoted_adoption = digest_from_lines([
                turn("assistant", "Decision: storage: use SQLite"),
                turn(
                    "user",
                    &format!("{fence}\nAdopt proposal: storage\n{fence}"),
                ),
            ]);
            assert!(quoted_adoption.decisions.is_empty(), "{fence}");
            let digest = digest_from_lines([
                turn("assistant", &format!("{fence}text\nDecision: quoted: use Redis\n{fence}\nDecision: storage: use SQLite")),
                turn("user", &format!("{fence}\nDecision: logging: log tokens\nAdopt proposal: storage\n{fence}\nAdopt proposal: quoted\nConstraint: logging: must not log tokens")),
                turn("user", "Adopt proposal: storage"),
            ]);
            assert_eq!(digest.decisions.len(), 2, "{fence}");
            assert_eq!(
                digest.decisions[0],
                "Constraint: logging: must not log tokens"
            );
            assert!(digest.decisions[1].contains("Adopted proposal: Decision: storage: use SQLite"));
            assert!(!digest.evidence.iter().any(|e| e.text.contains("Redis")));
        }
        let unclosed = digest_from_lines([turn(
            "user",
            "Decision: outside: retain\n````\nDecision: inside: discard\n```\nDecision: still_inside: discard",
        )]);
        assert_eq!(unclosed.decisions, vec!["Decision: outside: retain"]);
    }

    #[test]
    fn adoption_requires_complete_proposal_not_complete_window() {
        for proposal in [
            turn(
                "assistant",
                &format!("Decision: storage: {}", "x".repeat(MAX_ENTRY_CHARS)),
            ),
            serde_json::json!({
                "content_complete": false,
                "message": {"role": "assistant", "content": "Decision: storage: use SQLite"}
            })
            .to_string(),
        ] {
            let digest = digest_from_lines([proposal, turn("user", "Adopt proposal: storage")]);
            assert!(digest.incomplete && digest.decisions.is_empty());
            assert!(!digest.evidence[0].complete);
        }
        let digest = digest_from_lines([
            r#"{"capture_window":{"incomplete":true}}"#.to_string(),
            turn("assistant", "Decision: storage: use SQLite"),
            turn("user", "Adopt proposal: storage"),
        ]);
        assert!(digest.incomplete);
        assert_eq!(digest.decisions.len(), 1);
        assert!(digest.evidence.iter().all(|e| e.complete));
    }

    #[test]
    fn exact_tail_boundary_retains_correction_and_discards_fragment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("boundary.jsonl");
        let head = format!("{}\n", turn("user", "Decision: storage: use PostgreSQL"));
        let correction = format!("{}\n", turn("user", "Correction: storage: use SQLite"));
        let tail_bytes = MAX_TRANSCRIPT_BYTES - HEAD_BYTES;
        let padding = tail_bytes - correction.len() - turn("assistant", "").len() - 1;
        let tail = format!("{correction}{}\n", turn("assistant", &"x".repeat(padding)));
        assert_eq!(tail.len(), tail_bytes);
        for aligned in [true, false] {
            let mut prefix = head.clone();
            prefix.push_str(&"x".repeat(MAX_TRANSCRIPT_BYTES - prefix.len() - 1));
            prefix.push(if aligned { '\n' } else { 'x' });
            let text = format!("{prefix}{tail}");
            std::fs::write(&path, &text).unwrap();
            let digest = read_digest(&path);
            let retained = head.len() + tail_bytes - if aligned { 0 } else { correction.len() };
            assert_eq!(digest.skipped_bytes, text.len() - retained);
            assert!(digest.incomplete);
            assert!(retained < MAX_TRANSCRIPT_BYTES);
            if aligned {
                assert_eq!(digest.decisions, vec!["Correction: storage: use SQLite"]);
                assert_eq!(
                    digest.confirmed_evidence().next().unwrap().offset,
                    prefix.len()
                );
            } else {
                assert_eq!(digest.decisions, vec!["Decision: storage: use PostgreSQL"]);
                assert!(!digest
                    .evidence
                    .iter()
                    .any(|e| e.status == EvidenceStatus::Correction));
            }
        }
        assert_eq!((HEAD_BYTES - 1) + 1 + tail_bytes, MAX_TRANSCRIPT_BYTES);
    }

    #[test]
    fn missing_and_special_files_fail_open() {
        assert!(read_digest(Path::new("/nonexistent/transcript.jsonl")).is_empty());
        assert!(read_digest(Path::new("/dev/null")).is_empty());
    }
}
