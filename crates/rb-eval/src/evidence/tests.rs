use super::*;

#[test]
fn fixture_drift_is_rejected_without_disclosing_the_source() {
    for invalid in ["private path", "holdout", "foreign recording"] {
        let error = check_inputs(CODING, PRECISION, invalid).unwrap_err();
        assert!(!error.to_string().contains(invalid));
        assert!(check_inputs(invalid, PRECISION, VECTORS).is_err());
        assert!(check_inputs(CODING, invalid, VECTORS).is_err());
    }
}

#[tokio::test]
async fn absent_duplicate_substituted_and_incomplete_phases_cannot_pass() {
    let mut run = replay(TrialStrategy::Base(Strategy::InstrumentedLinear))
        .await
        .unwrap();
    run.validate().unwrap();
    let last = run.phases.pop().unwrap();
    assert!(run.validate().is_err());
    run.phases.push(last);
    run.phases.swap(0, 1);
    assert!(run.validate().is_err());
    run.phases.swap(0, 1);
    run.phases[1].observed.case = run.phases[0].observed.case.clone();
    assert!(run.validate().is_err());
    run.phases[1].observed.case = "indexed-decision-and-incident".into();
    run.validate().unwrap();
    let original = std::mem::take(&mut run.phases[0].observed.input_hash);
    assert!(run.validate().is_err());
    run.phases[0].observed.input_hash = original;
    let omitted = run.phases[0]
        .trace
        .as_mut()
        .unwrap()
        .candidates
        .pop()
        .unwrap();
    assert!(run.validate().is_err());
    run.phases[0]
        .trace
        .as_mut()
        .unwrap()
        .candidates
        .push(omitted);
    run.validate().unwrap();
    run.phases[0].observed.degraded = true;
    assert!(run.validate().is_err());
    run.phases[0].observed.degraded = false;
    run.phases[0].observed.operations.substitutions = 1;
    assert!(run.validate().is_err());
    run.phases[0].observed.operations.substitutions = 0;
    let low = run
        .phases
        .iter_mut()
        .find(|p| p.observed.case == "hard-negative-unknown")
        .unwrap();
    let trace = low.trace.as_mut().unwrap();
    let creditless = trace.candidates.iter_mut().find(|c| !c.credited).unwrap();
    let floor = creditless.floor.take();
    assert!(run.validate().is_err());
    let low = run
        .phases
        .iter_mut()
        .find(|p| p.observed.case == "hard-negative-unknown")
        .unwrap();
    low.trace
        .as_mut()
        .unwrap()
        .candidates
        .iter_mut()
        .find(|c| !c.credited)
        .unwrap()
        .floor = floor;
    run.validate().unwrap();
    run.phases[0].trace = None;
    assert!(run.validate().is_err());
}

#[tokio::test]
async fn an_empty_set_alone_cannot_certify_an_executed_refusal() {
    let mut run = replay(TrialStrategy::Base(Strategy::Linear)).await.unwrap();
    let observed = &mut run.phases[0].observed;
    observed.assertion = assert_exact_ids(&[], &[]);
    observed.hits.clear();
    observed.operations.credits = 0;
    observed.renderer = Some(Frame::default());
    observed.hook = Some(Frame::default());
    assert!(run.validate().is_err());
    run.phases[0].observed.abstained = Some(AbstainReason::DegradedBackend);
    assert!(run.validate().is_err());
}

#[tokio::test]
async fn topology_alone_cannot_certify_the_recorded_resolution() {
    use rb_engine::GraphTrial;
    let baseline = replay(TrialStrategy::Base(Strategy::InstrumentedLinear))
        .await
        .unwrap();
    let case = |run: &Run| {
        run.phases
            .iter()
            .position(|p| p.observed.case == "controlled-two-hop-incident")
            .unwrap()
    };
    let i = case(&baseline);
    let before = &baseline.phases[i];
    let probe = before.observed.probe.as_ref().unwrap();
    assert!(probe.topology_passed && probe.authored_hops == Some(2));
    let ids = [6, 7, 8].map(|n| format!("12470000-0000-4000-8000-{n:012}"));
    assert_eq!(before.observed.assertion.expected_ids, ids);
    assert_eq!(before.observed.assertion.returned_ids, ids[..2]);
    assert!(!graph::incident_exact(before));

    let mut discovery = replay(TrialStrategy::Graph(GraphTrial::Discover))
        .await
        .unwrap();
    let phase = &discovery.phases[i];
    assert!(phase.observed.hits == before.observed.hits);
    assert_eq!(phase.observed.operations.credits, 2);
    assert_eq!(
        phase.observed.operations.backend,
        before.observed.operations.backend + 1
    );
    assert!(phase.not_retrieved.is_empty());
    let trace = phase.trace.as_ref().unwrap().expansion.as_ref().unwrap();
    assert_eq!(trace.candidates.len(), 1);
    let target = &trace.candidates[0];
    assert_eq!(target.id.to_string(), ids[2]);
    assert_eq!(target.graph_hops, 2);
    assert!(!target.served && !target.credited);
    assert!((target.score - 0.136).abs() < 1e-6 && (target.floor - 0.144).abs() < 1e-6);
    assert!(!graph::incident_exact(phase));
    let trace = discovery.phases[i]
        .trace
        .as_mut()
        .unwrap()
        .expansion
        .as_mut()
        .unwrap();
    trace.candidates[0].credited = true;
    assert!(discovery.validate().is_err());
}

#[tokio::test]
async fn nonbaseline_policy_never_runs_as_linear() {
    for unsupported in [
        TrialStrategy::Base(Strategy::Graph),
        TrialStrategy::Base(Strategy::Combined),
    ] {
        assert!(replay(unsupported).await.is_err());
    }
}

#[tokio::test]
async fn joint_support_corrects_each_target_without_losing_required_evidence() {
    let baseline = replay(TrialStrategy::Base(Strategy::InstrumentedLinear))
        .await
        .unwrap();
    let trial = replay(TrialStrategy::Qualification(
        rb_engine::Qualification::Joint,
    ))
    .await
    .unwrap();
    for (name, ordinal, expected) in [
        ("unanswered-deployment-region", 0, None),
        ("hard-negative-environment", 0, Some(1)),
        ("hard-negative-unknown", 0, None),
        ("session-topic-drift", 0, Some(23)),
        ("session-topic-drift", 1, Some(24)),
    ] {
        let matches = |p: &&Phase| p.observed.case == name && p.observed.ordinal == ordinal;
        let before = &baseline.phases.iter().find(matches).unwrap().observed;
        let after = &trial.phases.iter().find(matches).unwrap().observed;
        assert!(
            !before.assertion.passed && before.abstained.is_none(),
            "{name}/{ordinal}"
        );
        let ids: Vec<_> = expected
            .into_iter()
            .map(|n| format!("12180000-0000-4000-8000-{n:012}"))
            .collect();
        assert_eq!(after.assertion.returned_ids, ids, "{name}/{ordinal}");
        assert_eq!(
            after.abstained,
            expected.is_none().then_some(AbstainReason::BelowThreshold)
        );
        assert_eq!(after.operations.credits, ids.len());
    }
    for (base, candidate) in baseline.phases.iter().zip(&trial.phases) {
        if base.observed.assertion.passed || base.observed.case == "controlled-two-hop-incident" {
            assert!(
                base.observed == candidate.observed,
                "{}",
                base.observed.case
            );
        }
    }
}
