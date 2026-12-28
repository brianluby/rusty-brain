//! Offline evidence commands accept no external inputs.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::process::Command;

#[test]
fn unapproved_sources_fail_before_output_without_echoing_arguments() {
    for source in ["holdout", "private/store.db", "unknown-recording.json"] {
        let graph = Command::new(env!("CARGO_BIN_EXE_bounded-graph"))
            .args(["--source", source])
            .output()
            .unwrap();
        assert_eq!(graph.status.code(), Some(2));
        assert!(graph.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&graph.stderr).contains(source));
        let rejected = Command::new(env!("CARGO_BIN_EXE_query-qualification"))
            .args(["--source", source])
            .output()
            .unwrap();
        assert_eq!(rejected.status.code(), Some(2));
        assert!(rejected.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&rejected.stderr).contains(source));
        let out = Command::new(env!("CARGO_BIN_EXE_retrieval-evidence"))
            .args(["--source", source])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(error.contains("development fixtures only"));
        assert!(!error.contains(source));
    }
}

#[test]
fn graph_report_separates_discovery_from_admission_and_preserves_the_oracle() {
    let output = Command::new(env!("CARGO_BIN_EXE_bounded-graph"))
        .output()
        .unwrap();
    let raw = String::from_utf8(output.stdout).unwrap();
    assert!(!raw.contains("Admissionlock") && !raw.contains("heap exhaustion"));
    let report: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let passed = report["passed"].as_bool().unwrap();
    assert_eq!(output.status.code(), Some(i32::from(!passed)));
    assert_eq!(report["production"], "linear");
    let trials = report["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 3);
    for (trial, strategy) in trials.iter().zip([
        serde_json::json!({"graph":"discover"}),
        serde_json::json!({"graph":"admit"}),
        serde_json::json!("combined"),
    ]) {
        assert_eq!(trial["requested"], strategy);
        let phases = trial["phases"].as_array().unwrap();
        assert_eq!(phases.len(), 14);
        let incident = phases
            .iter()
            .find(|p| p["case"] == "controlled-two-hop-incident")
            .unwrap();
        assert_eq!(incident["executed"], strategy);
        assert_eq!(
            incident["assertion"]["expected_ids"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(trial["verdict"]["recorded_required"], 4);
        assert_eq!(trial["verdict"]["deterministic_required"], 3);
        assert_eq!(trial["verdict"]["direct_and_one_hop"], true);
        if trial["verdict"]["incident_exact"] == true {
            assert_eq!(incident["assertion"]["passed"], true);
            assert_eq!(incident["hits"][2]["signals"]["graph"], 0.5);
        }
    }
    assert_eq!(trials[0]["verdict"]["incident_exact"], false);
    assert_eq!(trials[0]["verdict"]["discovered"], true);
    // Only development includes the 12 original topic-order probes. Neither
    // partition has graph edges, so the combined arm must retain Joint's positives.
    for (partition, turns, positives) in [
        ("combined_development", 46, 38),
        ("combined_confirmation", 34, 26),
    ] {
        let split = &report[partition];
        let totals = &split["totals"];
        for strategy in ["linear", "combined"] {
            assert_eq!(totals[strategy]["questions"], turns);
            assert_eq!(totals[strategy]["positives"], positives);
        }
        let combined = &totals["combined"];
        assert_eq!(combined["retained"], positives);
        assert_eq!(
            split["passed"],
            combined["exact"] == turns
                && combined["backend_overruns"] == 0
                && combined["vector_only_verified"] == combined["vector_only_controls"]
        );
    }
    assert_eq!(
        passed,
        [
            &report["development_passed"],
            &report["fanout"]["passed"],
            &report["semantic"]["passed"],
            &report["combined_development"]["passed"],
            &report["combined_confirmation"]["passed"],
        ]
        .iter()
        .all(|v| v.as_bool().unwrap())
    );
}

#[test]
fn completed_qualification_emits_a_verifiable_decision_even_on_rejection() {
    let out = Command::new(env!("CARGO_BIN_EXE_query-qualification"))
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let passed = report["passed"].as_bool().unwrap();
    assert_eq!(out.status.code(), Some(i32::from(!passed)));
    assert_eq!(report["production"], "linear");
    assert_eq!(report["selected"], "joint");
    let joint = serde_json::json!({"qualification": "joint"});
    for split in ["golden", "holdout"] {
        let pair = &report["semantic"][split];
        assert_eq!(pair["baseline"]["executed_strategy"], "linear");
        assert_eq!(pair["candidate"]["requested_strategy"], joint);
        assert_eq!(pair["candidate"]["executed_strategy"], joint);
    }
    let gates = [
        &report["original_gate_passed"],
        &report["development"]["passed"],
        &report["confirmation"]["passed"],
        &report["semantic"]["passed"],
    ];
    assert_eq!(
        passed,
        gates.map(|g| g.as_bool().unwrap()).into_iter().all(|g| g)
    );
}

#[test]
fn real_replay_separates_path_probes_history_and_preparation_without_body_data() {
    let out = Command::new(env!("CARGO_BIN_EXE_retrieval-evidence"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8(out.stdout).unwrap();
    for forbidden in [
        "port 8443",
        "payroll retention policy",
        "Admissionlock",
        "embedding_hex",
        "text_preview",
        "project:other",
        "12180000-0000-4000-8000-000000000020",
        "12180000-0000-4000-8000-000000000021",
        "12180000-0000-4000-8000-000000000022",
    ] {
        assert!(
            !raw.contains(forbidden),
            "leaked fixture field: {forbidden}"
        );
    }
    let report: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let phases = report["phases"].as_array().unwrap();
    assert_eq!(phases.len(), 14);
    let case = |name: &str, ordinal: usize| {
        phases
            .iter()
            .find(|p| p["case"] == name && p["ordinal"] == ordinal)
            .unwrap()
    };
    let two = case("controlled-two-hop-incident", 0);
    assert_eq!(two["probe"]["authored_hops"], 2);
    assert_eq!(two["trace"]["requested_depth"], 1);
    assert_eq!(
        two["not_retrieved"][0],
        "12470000-0000-4000-8000-000000000008"
    );
    assert_eq!(two["trace"]["candidates"].as_array().unwrap().len(), 2);
    assert_eq!(two["operations"]["embeddings"], 1);
    assert_eq!(two["operations"]["credits"], 2);
    assert_eq!(two["executed"], "instrumented_linear");
    assert_eq!(two["baseline_executed"], "linear");
    let history = case("current-and-prior-decision", 1);
    assert_eq!(history["surface"], "history");
    assert!(history["trace"].is_null() && history["hook"].is_null());
    assert_eq!(history["operations"]["embeddings"], 0);
    assert_eq!(history["operations"]["credits"], 0);
    let five = case("five-slot-budget", 0);
    for frame in ["renderer", "hook"] {
        assert_eq!(five[frame]["ids"], five["assertion"]["returned_ids"]);
        assert!(five[frame]["tokens"].as_u64().unwrap() <= 600);
        assert_eq!(five[frame]["visible_facts"], five[frame]["ids"]);
    }
    let contested = case("near-identical-conflicting-instructions", 0);
    for (phase, truncated_id) in [
        (
            case("indexed-decision-and-incident", 0),
            "12470000-0000-4000-8000-000000000003",
        ),
        (contested, "12470000-0000-4000-8000-000000000012"),
    ] {
        for frame in ["renderer", "hook"] {
            assert_eq!(
                phase[frame]["incomplete_previews"],
                serde_json::json!([truncated_id])
            );
            assert_eq!(phase[frame]["visible_facts"].as_array().unwrap().len(), 1);
        }
    }
    assert_eq!(
        contested["hook"]["contested_ids"],
        contested["assertion"]["returned_ids"]
    );
}
