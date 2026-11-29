//! Synthetic BEAM plumbing and isolation, never semantic-quality assertions.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use rb_embed::DeterministicProvider;
use rb_eval::external::beam::{self, Batch, Evidence, Probe, ABILITIES};
use std::collections::BTreeMap;
use std::sync::Arc;

fn chat() -> Vec<Batch> {
    serde_json::from_value(serde_json::json!([
        {"batch_number":1,"time_anchor":null,"turns":[[
            {"role":"user","id":42,"time_anchor":"March-15-2024","content":"Project juniper release is in June.","question_type":"DO_NOT_INGEST_LABEL"},
            {"role":"assistant","id":"a43","content":"We recorded the juniper release date."}
        ]]},
        {"batch_number":2,"turns":[[
            {"role":"user","id":44,"content":"The juniper release changed to September."}
        ]]}
    ])).unwrap()
}

fn probes(query: &str) -> BTreeMap<String, Vec<Probe>> {
    ABILITIES
        .into_iter()
        .map(|a| {
            (
                a.into(),
                (0..2)
                    .map(|_| Probe {
                        question: query.into(),
                        rubric: vec!["GOLD_SENTINEL_DO_NOT_INGEST".into()],
                    })
                    .collect(),
            )
        })
        .collect()
}

#[test]
fn documents_preserve_roles_order_anchors_and_real_source_handles() {
    let docs = beam::documents(&chat()).unwrap();
    assert_eq!(docs.len(), 3);
    assert_eq!(docs[0].source.message_id, 42);
    assert_eq!(docs[1].source.message_id, "a43");
    assert_eq!(docs[2].id, "b2/t0/m0");
    assert!(docs[0]
        .content
        .starts_with("[user; transcript time anchor: March-15-2024]"));
    assert!(docs[1]
        .content
        .starts_with("[assistant; preceding transcript time anchor:"));
    assert!(docs[2]
        .content
        .contains("preceding transcript time anchor: March-15-2024"));
    assert!(docs
        .iter()
        .all(|d| !d.content.contains("DO_NOT_INGEST_LABEL")));
}

#[test]
fn malformed_role_order_and_empty_messages_fail_closed() {
    let mut batches = chat();
    batches[0].turns[0][0].role = "system".into();
    assert!(beam::documents(&batches).is_err());
    let mut batches = chat();
    batches[1].batch_number = 1;
    assert!(beam::documents(&batches).is_err());
    let mut batches = chat();
    batches[0].turns[0][0].content = " ".into();
    assert!(beam::documents(&batches).is_err());
}

#[test]
fn bm25_uses_term_evidence_and_stable_ties_without_zero_score_fillers() {
    let mut docs = beam::documents(&chat()).unwrap();
    docs[0].content = "juniper september".into();
    docs[1].content = "juniper september".into();
    docs[2].content = "unrelated topic".into();
    let result = beam::bm25(&docs, "JUNIPER");
    assert_eq!(
        result.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        vec![0, 1]
    );
    assert_eq!(result[0].1, result[1].1);
    assert!(beam::bm25(&docs, "missing").is_empty());
}

#[test]
fn whole_memory_budget_includes_framing_and_reports_omitted_bodies() {
    let mut evidence = vec![
        Evidence {
            memory_id: None,
            source_ids: vec!["large".into()],
            content: "日本語 ".repeat(500),
            score: 1.0,
            selected: false,
        },
        Evidence {
            memory_id: None,
            source_ids: vec!["small".into()],
            content: "September".into(),
            score: 0.5,
            selected: false,
        },
    ];
    let context = beam::pack(&mut evidence, 20);
    assert!(rb_tokens::count_tokens(&context) <= 20);
    assert!(!evidence[0].selected && evidence[1].selected);
    assert!(context.ends_with("September"));
    assert!(!context.contains("日本語"));
    assert!(
        evidence[0].content.len() > 500,
        "omitted evidence retained for audit"
    );
}

#[tokio::test]
async fn native_probe_copies_preserve_seed_and_return_actual_stored_text() {
    let docs = beam::documents(&chat()).unwrap();
    let report = beam::run_conversation(
        Arc::new(DeterministicProvider::new(32)),
        "fixture",
        docs.clone(),
        &probes("juniper release September"),
        50,
        8000,
    )
    .await
    .unwrap();
    assert!(report.seed_unchanged);
    assert!(report.logical_db_bytes > 0);
    assert_eq!(report.receipts.len(), docs.len());
    assert_eq!(report.cases.len(), 80);
    let native: Vec<_> = report
        .cases
        .iter()
        .filter(|c| c.arm == "rusty_brain")
        .collect();
    assert!(!native[0].evidence.is_empty());
    for c in native {
        assert_eq!(
            c.context, report.cases[0].context,
            "same query sees identical seed state"
        );
        assert!(c.context_proxy_tokens <= 8000);
        for e in &c.evidence {
            let receipt = report
                .receipts
                .iter()
                .find(|r| r.memory_id == e.memory_id)
                .unwrap();
            let original = docs.iter().find(|d| d.id == receipt.source_id).unwrap();
            assert_eq!(e.content, original.content);
            assert!(!e.content.contains("GOLD_SENTINEL"));
        }
    }
    assert!(report
        .cases
        .iter()
        .filter(|c| c.arm == "no_memory")
        .all(|c| c.context.is_empty()));
    let full = report
        .cases
        .iter()
        .find(|c| c.arm == "full_context")
        .unwrap();
    assert!(full.context.contains("[assistant;"));
    assert!(full.context.find("June").unwrap() < full.context.find("September").unwrap());
}

#[test]
fn manifest_and_input_hashes_reject_drift_and_traversal() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("external/beam_manifest.json");
    let manifest = beam::load_manifest(&path).unwrap();
    assert_eq!(
        manifest
            .conversations
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        vec!["6", "1", "13"]
    );
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("6")).unwrap();
    std::fs::write(tmp.path().join("6/chat.json"), b"[]").unwrap();
    assert!(beam::load_conversation(tmp.path(), &manifest.conversations[0]).is_err());
    let pin = beam::ConversationPin {
        id: "../escape".into(),
        chat_sha256: String::new(),
        questions_sha256: String::new(),
    };
    assert!(beam::load_conversation(tmp.path(), &pin).is_err());
}
