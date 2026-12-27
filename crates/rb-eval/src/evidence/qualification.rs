//! Separate diagnostics: a successful replay is not a successful qualification gate.
use super::*;
use crate::strategy::QUALIFICATION_ARMS;
use rb_engine::{Qualification, Support};

#[derive(Default, Serialize)]
struct Facet {
    supported: usize,
    unsupported: usize,
    uncertain: usize,
    uncertain_positives_lost: usize,
}

impl Facet {
    fn observe(&mut self, support: Support, lost: bool) {
        match support {
            Support::Supported => self.supported += 1,
            Support::Unsupported => self.unsupported += 1,
            Support::Uncertain => {
                self.uncertain += 1;
                self.uncertain_positives_lost += usize::from(lost);
            }
            Support::NotApplicable => (),
        }
    }
}

#[derive(Default, Serialize)]
struct Verdict {
    targets_exact: usize,
    healthy_refusals: usize,
    recorded_required: usize,
    deterministic_required: usize,
    graph_preserved: bool,
    prepared_all: bool,
    baseline_positives: usize,
    retained_positives: usize,
    extra_ids: usize,
    missing_ids: usize,
    duplicate_ids: usize,
    forbidden_ids: usize,
    qualifier: Facet,
    property: Facet,
    vector: Facet,
}

impl Verdict {
    fn passed(&self) -> bool {
        self.targets_exact == 5
            && self.healthy_refusals == 2
            && self.recorded_required == 4
            && self.deterministic_required == 3
            && self.graph_preserved
            && self.prepared_all
            && self.retained_positives == self.baseline_positives
            && self.missing_ids == 1
            && self.extra_ids == 0
            && self.duplicate_ids == 0
            && self.forbidden_ids == 0
    }
}

pub(crate) fn compare_pool(before: &RecallTrace, after: &RecallTrace) -> Result<()> {
    ensure!(
        before.graph_seed == after.graph_seed
            && before.requested_depth == after.requested_depth
            && before.excluded_count == after.excluded_count
            && before.candidates.len() == after.candidates.len(),
        "qualification changed discovery"
    );
    for (a, b) in before.candidates.iter().zip(&after.candidates) {
        ensure!(
            a.id == b.id
                && a.keyword_rank == b.keyword_rank
                && a.vector_rank == b.vector_rank
                && a.vector_distance == b.vector_distance
                && a.graph_hops == b.graph_hops
                && a.score == b.score
                && a.adjusted == b.adjusted
                && a.rank == b.rank
                && a.raw_rank == b.raw_rank
                && a.session_multiplier == b.session_multiplier
                && a.trust_multiplier == b.trust_multiplier
                && (a.rank.is_some() || a.disposition == b.disposition),
            "qualification changed eligibility or scoring"
        );
    }
    Ok(())
}

fn compare(base: &Run, trial: &Run, recorded: usize, deterministic: usize) -> Result<Verdict> {
    let mut result = Verdict {
        recorded_required: recorded,
        deterministic_required: deterministic,
        prepared_all: true,
        ..Default::default()
    };
    ensure!(
        base.phases.len() == trial.phases.len(),
        "incomplete comparison"
    );
    for (reference, phase) in base.phases.iter().zip(&trial.phases) {
        let (before, after) = (&reference.observed, &phase.observed);
        ensure!(
            before.case == after.case
                && before.ordinal == after.ordinal
                && before.suite == after.suite
                && before.operations.embeddings == after.operations.embeddings
                && before.operations.backend >= after.operations.backend
                && before.probe_operations == after.probe_operations
                && before.probe == after.probe
                && before.snapshot_available == after.snapshot_available,
            "unmatched phase, extra calls or audit drift"
        );
        if before.surface == "history" {
            ensure!(before == after, "qualification changed explicit history");
            continue;
        }
        let (Some(original), Some(observed)) = (&reference.trace, &phase.trace) else {
            anyhow::bail!("missing development trace");
        };
        compare_pool(original, observed)?;
        let ids = &after.assertion;
        let refusal = after.abstained == Some(AbstainReason::BelowThreshold);
        if matches!(
            after.case.as_str(),
            "unanswered-deployment-region"
                | "hard-negative-environment"
                | "hard-negative-unknown"
                | "session-topic-drift"
        ) {
            result.targets_exact +=
                usize::from(ids.passed && ids.expected_ids.is_empty() == refusal);
            result.healthy_refusals += usize::from(ids.expected_ids.is_empty() && refusal);
        }
        if after.case == "controlled-two-hop-incident" {
            // Discovery is unchanged in M2.2. Preserve the baseline miss, don't call it a hit.
            result.graph_preserved = before == after;
        }
        result.prepared_all &= after
            .hook
            .as_ref()
            .is_some_and(|f| f.ids.iter().eq(after.hits.iter().map(|hit| &hit.id)));
        result.extra_ids += ids.extra_ids.len();
        result.missing_ids += ids.missing_ids.len();
        result.duplicate_ids += ids.duplicate_ids.len();
        result.forbidden_ids += after.forbidden_returned.len();
        for c in &observed.candidates {
            let Some(support) = c.assessment else {
                continue;
            };
            let id = c.id.to_string();
            let positive =
                ids.expected_ids.contains(&id) && before.assertion.returned_ids.contains(&id);
            let lost = positive && !ids.returned_ids.contains(&id);
            result.baseline_positives += usize::from(positive);
            result.retained_positives += usize::from(positive && !lost);
            result.qualifier.observe(support.qualifier, lost);
            result.property.observe(support.property, lost);
            result.vector.observe(support.vector, lost);
        }
    }
    Ok(result)
}

#[derive(Serialize)]
struct Trial {
    requested: TrialStrategy,
    verdict: Verdict,
    phases: Vec<Phase>,
}

/// Evaluate the preselected Joint arm only. Other arms are diagnostics, not
/// candidates to select from after seeing confirmation or aggregate holdout.
pub async fn qualification_report() -> Result<(bool, impl Serialize)> {
    let base = replay(TrialStrategy::Base(Strategy::InstrumentedLinear)).await?;
    let ordinary = replay(TrialStrategy::Base(Strategy::Linear)).await?;
    ensure!(
        ordinary
            .phases
            .iter()
            .map(|p| &p.observed)
            .eq(base.phases.iter().map(|p| &p.observed)),
        "observer changed baseline"
    );
    let mut trials = Vec::new();
    let mut joint_passed = false;
    for arm in QUALIFICATION_ARMS {
        let requested = TrialStrategy::Qualification(arm);
        let (mut run, recorded, deterministic) = replay_with_verdicts(requested).await?;
        let verdict = compare(&base, &run, recorded, deterministic)?;
        if arm == Qualification::Joint {
            joint_passed = verdict.passed();
        }
        for (reference, phase) in base.phases.iter().zip(&mut run.phases) {
            phase.baseline_executed = reference.executed;
        }
        trials.push(Trial {
            requested,
            verdict,
            phases: run.phases,
        });
    }
    let development = crate::contrasts::compare(false).await?;
    let confirmation = crate::contrasts::compare(true).await?;
    let semantic = serde_json::to_value(crate::semantic_gate::qualification_gate().await?)?;
    let semantic_passed = semantic["passed"]
        .as_bool()
        .ok_or_else(|| anyhow::anyhow!("missing quality gate"))?;
    let passed = joint_passed && development.passed && confirmation.passed && semantic_passed;
    let report = serde_json::json!({
        "schema_version":1, "selected":Qualification::Joint, "production":"linear", "passed":passed,
        "clock":"2026-01-01T00:00:00Z", "coding_sha256":CODING_HASH, "precision_sha256":PRECISION_HASH, "vectors_sha256":VECTOR_HASH,
        "baseline":base.phases, "trials":trials, "original_gate_passed":joint_passed,
        "development":development, "confirmation":confirmation, "semantic":semantic,
    });
    Ok((passed, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scoring_drift_or_missing_receipt_invalidates_a_comparison() {
        let base = replay(TrialStrategy::Base(Strategy::InstrumentedLinear))
            .await
            .unwrap();
        let (mut run, r, d) =
            replay_with_verdicts(TrialStrategy::Qualification(Qualification::Joint))
                .await
                .unwrap();
        let verdict = compare(&base, &run, r, d).unwrap();
        assert!(verdict.passed());
        assert_eq!(verdict.missing_ids, 1); // Known distance-two miss.
        run.phases[0].executed = Some(TrialStrategy::Base(Strategy::InstrumentedLinear));
        assert!(run.validate().is_err());
        run.phases[0].trace.as_mut().unwrap().candidates[0].adjusted = Some(0.0);
        assert!(compare(&base, &run, r, d).is_err());
    }
}
