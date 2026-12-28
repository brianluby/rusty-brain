#![allow(clippy::unwrap_used)]

use super::*;
use serde_json::json;

fn write() -> DecisionWrite {
    let mut write = DecisionWrite {
        choice_key: " DB_Primary ".to_owned(),
        content: "use sqlite".to_owned(),
        rationale: "local only".to_owned(),
        file: "./src/main.rs:1-2".to_owned(),
        request_id: "r1".to_owned(),
        supersedes: None,
    }
    .parse_file()
    .unwrap();
    write.file.file_hash = Some("a".repeat(64));
    write.file.range_hash = Some("b".repeat(64));
    write
}

#[test]
fn canonical_decision_receipt_binds_the_evidence_and_expected_owner() {
    let original = write();
    assert_eq!(original.choice_key, "db-primary");
    assert_eq!(original.file.value, "src/main.rs");
    let key = original.request_key().unwrap();
    let mut equivalent = original.clone();
    equivalent.choice_key = "DB Primary".into();
    let mut intent = Decision::Write(equivalent);
    intent.normalize().unwrap();
    let Decision::Write(mut equivalent) = intent else {
        unreachable!()
    };
    assert_eq!(equivalent.request_key().unwrap(), key);
    equivalent.request_id = "new-id".into();
    assert_eq!(
        equivalent.request_key().unwrap().args_digest,
        key.args_digest
    );
    let mutations: &[fn(&mut DecisionWrite)] = &[
        |w| w.choice_key = "other".into(),
        |w| w.content.push('!'),
        |w| w.rationale.push('!'),
        |w| w.file.value = "src/other.rs".into(),
        |w| w.file.end_line = Some(4),
        |w| w.file.file_hash = Some("c".repeat(64)),
        |w| w.file.range_hash = Some("d".repeat(64)),
        |w| w.supersedes = Some(MemoryId::new()),
    ];
    for change in mutations {
        let mut changed = original.clone();
        change(&mut changed);
        assert_ne!(changed.request_key().unwrap().args_digest, key.args_digest);
    }
}

#[test]
fn invalid_decision_writes_never_become_ordinary_notes() {
    let invalid: &[fn(&mut DecisionWrite)] = &[
        |w| w.content = " \n".into(),
        |w| w.rationale = "\t".into(),
        |w| w.request_id = "a b".into(),
        |w| w.choice_key.clear(),
        |w| w.file.file_hash = None,
        |w| w.file.range_hash = None,
        |w| w.file.file_hash = Some("x".repeat(64)),
        |w| w.file.value = "/outside".into(),
        |w| w.file.value = "src/../file".into(),
        |w| w.file.value = "C:\\path".into(),
        |w| w.file.start_line = Some(3),
        |w| w.file.end_line = None,
        |w| w.file.kind = AnchorKind::Symbol,
    ];
    for change in invalid {
        let mut changed = write();
        change(&mut changed);
        assert!(Decision::Write(changed).normalize().is_err());
    }
}

#[test]
fn impact_cursor_and_page_limits_are_not_silently_corrected() {
    let id = MemoryId::new();
    let mut page =
        serde_json::from_value::<Decision>(json!({"action":"impact", "source_id":id})).unwrap();
    page.normalize().unwrap();
    assert!(matches!(
        page,
        Decision::Impact {
            limit: 50,
            after: None,
            ..
        }
    ));
    for limit in [0, 1, 500, 501] {
        let mut page = Decision::Impact {
            source_id: id.clone(),
            after: None,
            limit,
        };
        assert_eq!(page.normalize().is_ok(), matches!(limit, 1 | 500));
    }
}
