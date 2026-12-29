use super::Hit;
use anyhow::{ensure, Result};
use rb_tokens::context::{DEPENDENCY_REVIEW_MARKER, DETAIL_POINTER, UNTRUSTED_PREAMBLE};
use rb_types::{AbstainReason, MemoryId};
use serde::Serialize;

/// Labels only for presentation. Never used by the ranker or the ID verdict.
fn distinguishing_fact(id: &MemoryId) -> Option<&'static str> {
    let key = id.to_string();
    let (prefix, suffix) = key.rsplit_once('-')?;
    let n = suffix.parse::<u32>().ok()?;
    Some(match prefix {
        "12470000-0000-4000-8000" => match n {
            1 => "/ready",
            2 => "backpressure",
            3 => "unbounded queue",
            4 | 6 => "bounded admission",
            5 | 8 => "heap exhaustion",
            7 => "root-cause incident",
            9 => "15 seconds",
            10 => "45 seconds",
            11 => "enable automatic retries for payment writes",
            12 => "do not enable automatic retries for payment writes",
            13 => "all writes",
            _ => return None,
        },
        "12180000-0000-4000-8000" => match n {
            1 => "8443 at path /ready",
            2 => "3000 at path /preview",
            3 => "timer every morning",
            4 => "medium setting",
            5 => "15 seconds",
            6 => "30 seconds",
            7 => "45 seconds",
            8 => "signed release artifact",
            9 => "two reviewer approvals",
            10 => "passing migration check",
            11 => "encrypted backup snapshot",
            12 => "rollback runbook",
            13 => "terminal window",
            14 => "dashboard panel",
            15 => "editor theme",
            16 => "scrolled through",
            17 => "browser tab",
            18 => "desk lamp",
            19 => "port 8443",
            23 => "HttpOnly session cookie",
            24 => "single writer and WAL",
            25 => "login screenshot",
            26 => "database dashboard",
            27 => "SQLite storage debugging",
            _ => return None,
        },
        _ => return None,
    })
}

#[test]
fn incomplete_previews_must_not_be_caused_by_missing_or_mistyped_labels() {
    for input in [super::CODING, super::PRECISION] {
        let fixture: serde_json::Value = serde_json::from_str(input).unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            for row in case["memories"].as_array().unwrap() {
                let id: MemoryId = serde_json::from_value(row["id"].clone()).unwrap();
                let fact = distinguishing_fact(&id);
                if row["namespace"] == case["namespace"] {
                    let label = fact.expect("each in-scope fixture needs a visibility label");
                    assert!(
                        !label.is_empty() && row["content"].as_str().unwrap().contains(label),
                        "incorrect visibility label for {id}"
                    );
                } else {
                    assert!(
                        fact.is_none(),
                        "foreign evidence must not have a visibility label"
                    );
                }
            }
        }
    }
}
#[derive(Default, PartialEq, Serialize)]
pub(super) struct Frame {
    pub(super) ids: Vec<MemoryId>,
    budget_excluded: Vec<MemoryId>,
    visible_facts: Vec<MemoryId>,
    incomplete_previews: Vec<MemoryId>,
    contested_ids: Vec<MemoryId>,
    notice: Option<AbstainReason>,
    tokens: usize,
}

impl Frame {
    pub(super) fn measure(
        text: Option<&str>,
        hits: &[Hit],
        notice: Option<AbstainReason>,
    ) -> Result<Self> {
        let text = text.unwrap_or_default();
        let mut frame = Self {
            tokens: rb_tokens::count_tokens(text),
            notice,
            ..Default::default()
        };
        ensure!(
            frame.tokens <= rb_tokens::INJECTION_BUDGET,
            "preparation exceeded budget"
        );
        ensure!(
            text.is_empty()
                || (text.starts_with(UNTRUSTED_PREAMBLE) && text.ends_with(DETAIL_POINTER)),
            "missing preparation framing"
        );
        if let Some(reason) = notice {
            ensure!(
                text.contains(&format!("Recall abstained ({reason}):")),
                "wrong refusal notice"
            );
        } else {
            ensure!(
                !text.contains("Recall abstained ("),
                "unexpected refusal notice"
            );
        }
        for line in text.lines().filter_map(|line| line.strip_prefix("- ")) {
            let (labels, subject) = line
                .split_once(" subject=\"")
                .ok_or_else(|| anyhow::anyhow!("invalid preview"))?;
            let id: MemoryId = labels
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid handle"))?;
            let hit = hits
                .iter()
                .find(|hit| hit.id == id)
                .ok_or_else(|| anyhow::anyhow!("unattributed preview"))?;
            ensure!(!frame.ids.contains(&id), "duplicate preparation");
            ensure!(
                labels.contains(&format!("trust={}]", hit.trust.as_str()))
                    && labels.contains("[contested]") == hit.contested
                    && labels.contains("[stale]") == hit.stale
                    && labels.contains(DEPENDENCY_REVIEW_MARKER) == hit.dependency_review,
                "lost preparation warning"
            );
            if hit.contested {
                frame.contested_ids.push(id.clone());
            }
            let fact =
                distinguishing_fact(&id).ok_or_else(|| anyhow::anyhow!("unreviewed fact label"))?;
            if subject.contains(fact) {
                frame.visible_facts.push(id.clone());
            } else {
                frame.incomplete_previews.push(id.clone());
            }
            frame.ids.push(id);
        }
        // Both frozen suites request at most five unique dynamic entries, no stable context.
        for hit in hits {
            if !frame.ids.contains(&hit.id) {
                frame.budget_excluded.push(hit.id.clone());
            }
        }
        Ok(frame)
    }
}
