//! The topology probe, a discovered endpoint, and a served answer are three
//! different observations. Only a separately supported, credited hit can pass.
use super::*;
use rb_engine::{GraphTrial, Qualification};

const INCIDENT: &str = "controlled-two-hop-incident";

pub(super) fn validate_expansion(
    strategy: TrialStrategy,
    trace: &RecallTrace,
    observed: &Observed,
) -> Result<usize> {
    let Some(batch) = &trace.expansion else {
        return Ok(0);
    };
    let admission = matches!(
        strategy,
        TrialStrategy::Graph(GraphTrial::Admit) | TrialStrategy::Combined
    );
    ensure!(
        (admission || strategy == TrialStrategy::Graph(GraphTrial::Discover))
            && !batch.failed
            && !trace.withheld
            && observed.snapshot_available == Some(true)
            && batch.excluded_count == 0
            && batch.ambiguous == (batch.candidates.iter().filter(|c| c.supported).count() > 1)
            && batch.examined <= 32
            && batch.candidates.len() <= batch.examined,
        "invalid or unverified extension"
    );
    let mut added = 0;
    for (i, row) in batch.candidates.iter().enumerate() {
        ensure!(
            row.graph_hops == 2
                && row.score.is_finite()
                && row.floor.is_finite()
                && row.served == row.credited
                && !trace.candidates.iter().any(|c| c.id == row.id)
                && !batch.candidates[..i].iter().any(|c| c.id == row.id),
            "invalid distance, credit or duplicate path"
        );
        if row.served {
            ensure!(
                admission
                    && !batch.truncated
                    && !batch.ambiguous
                    && row.supported
                    && added == 0
                    && observed.hits.last().is_some_and(|h| h.id == row.id
                        && h.score == row.score
                        && graph_only(h, 2)),
                "unverified graph admission"
            );
            added += 1;
        }
    }
    let prefix = &observed.hits[..observed.hits.len() - added];
    ensure!(
        prefix.len() < observed.limit
            && trace
                .graph_seed
                .as_ref()
                .is_some_and(|id| prefix.iter().any(|hit| hit.id == *id))
            && prefix
                .iter()
                .any(|hit| hit.channels.graph && hit.signals.is_some_and(|s| s.graph == Some(1.0))),
        "missing served prefix or spare capacity"
    );
    Ok(added)
}

fn graph_only(hit: &Hit, hops: u8) -> bool {
    hit.channels.graph
        && !hit.channels.fts
        && !hit.channels.vector
        && hit.signals.is_some_and(|s| {
            s.fts.is_none() && s.vector.is_none() && s.graph == Some(1.0 / f32::from(hops))
        })
}

fn direct(hit: &Hit, probe: &CandidateEvidence) -> bool {
    (hit.channels.fts && probe.keyword_ids.contains(&hit.id))
        || (hit.channels.vector && probe.vector_ids.contains(&hit.id))
}

/// The exact set is derived from hash-locked labels, never from a trace.
pub(super) fn incident_exact(phase: &Phase) -> bool {
    let o = &phase.observed;
    let Some(probe) = &o.probe else { return false };
    let Some(expansion) = phase.trace.as_ref().and_then(|t| t.expansion.as_ref()) else {
        return false;
    };
    let [seed, bridge, target] = o.hits.as_slice() else {
        return false;
    };
    o.case == INCIDENT
        && o.assertion.passed
        && probe.topology_passed
        && probe.authored_hops == Some(2)
        && direct(seed, probe)
        && graph_only(bridge, 1)
        && graph_only(target, 2)
        && probe.graph_only_target.as_ref() == Some(&target.id)
        && expansion.candidates.iter().any(|c| {
            c.id == target.id && c.graph_hops == 2 && c.supported && c.served && c.credited
        })
}

#[derive(Serialize)]
struct Verdict {
    recorded_required: usize,
    deterministic_required: usize,
    direct_and_one_hop: bool,
    discovered: bool,
    incident_exact: bool,
    no_regressions: bool,
    cost_ok: bool,
    requests: usize,
    examined: usize,
    passed: bool,
}

fn compare(
    stock: &Run,
    prefix: &Run,
    trial: &Run,
    recorded: usize,
    deterministic: usize,
) -> Result<Verdict> {
    let mut direct_pair = false;
    let mut one_hop = false;
    let mut discovered = false;
    let mut exact = false;
    let mut no_regressions = true;
    let mut all_exact = true;
    let mut cost_ok = true;
    let mut requests = 0;
    let mut examined = 0;
    let discovery = trial.strategy == Some(TrialStrategy::Graph(GraphTrial::Discover));
    for ((base, prior), phase) in stock.phases.iter().zip(&prefix.phases).zip(&trial.phases) {
        let (before, original, after) = (&base.observed, &prior.observed, &phase.observed);
        ensure!(
            before.probe == after.probe && before.probe_operations == after.probe_operations,
            "changed independent probe"
        );
        if after.surface == "history" {
            ensure!(before == after, "graph changed history");
            continue;
        }
        let (Some(initial), Some(trace)) = (&prior.trace, &phase.trace) else {
            anyhow::bail!("missing graph trace")
        };
        compare_pool(initial, trace)?;
        let extra = usize::from(trace.expansion.is_some());
        requests += extra;
        if let Some(batch) = &trace.expansion {
            examined += batch.examined;
        }
        cost_ok &= after.operations.embeddings == before.operations.embeddings
            && after.operations.backend == original.operations.backend + extra
            && after.operations.backend <= before.operations.backend + 1;
        let kept_prefix =
            after.hits.starts_with(&original.hits) && original.abstained == after.abstained;
        ensure!(
            kept_prefix && after.hits.len() <= original.hits.len() + usize::from(!discovery),
            "extension displaced or changed existing evidence"
        );
        all_exact &= after.assertion.passed
            && after.forbidden_returned.is_empty()
            && after.abstained
                == after
                    .assertion
                    .expected_ids
                    .is_empty()
                    .then_some(AbstainReason::BelowThreshold);
        no_regressions &= after.snapshot_available == Some(true)
            && after.contested.passed
            && after
                .hook
                .as_ref()
                .is_some_and(|frame| frame.ids.iter().eq(after.hits.iter().map(|h| &h.id)))
            && (!before.assertion.passed || after.assertion.passed)
            && after.assertion.duplicate_ids.is_empty()
            && after
                .assertion
                .extra_ids
                .iter()
                .all(|id| before.assertion.extra_ids.contains(id))
            && after
                .assertion
                .missing_ids
                .iter()
                .all(|id| before.assertion.missing_ids.contains(id))
            && after
                .forbidden_returned
                .iter()
                .all(|id| before.forbidden_returned.contains(id));
        let Some(probe) = &after.probe else { continue };
        match after.case.as_str() {
            "indexed-decision-and-incident" => {
                direct_pair =
                    after.assertion.passed && after.hits.iter().all(|hit| direct(hit, probe));
            }
            "controlled-one-hop-incident" => {
                one_hop = after.assertion.passed
                    && probe.topology_passed
                    && after.hits.iter().all(|hit| {
                        if Some(&hit.id) == probe.graph_only_target.as_ref() {
                            graph_only(hit, 1)
                        } else {
                            direct(hit, probe)
                        }
                    });
            }
            INCIDENT => {
                discovered = probe.topology_passed
                    && trace.expansion.as_ref().is_some_and(|e| {
                        e.candidates.iter().any(|c| {
                            Some(&c.id) == probe.graph_only_target.as_ref() && c.graph_hops == 2
                        })
                    });
                exact = incident_exact(phase);
            }
            _ => (),
        }
    }
    let direct_and_one_hop = direct_pair && one_hop;
    let passed = recorded == 4
        && deterministic == 3
        && direct_and_one_hop
        && discovered
        && (discovery || exact)
        && no_regressions
        && cost_ok
        && (trial.strategy != Some(TrialStrategy::Combined) || all_exact);
    Ok(Verdict {
        recorded_required: recorded,
        deterministic_required: deterministic,
        direct_and_one_hop,
        discovered,
        incident_exact: exact,
        no_regressions,
        cost_ok,
        requests,
        examined,
        passed,
    })
}

#[derive(Serialize)]
struct Trial {
    requested: TrialStrategy,
    verdict: Verdict,
    phases: Vec<Phase>,
}

/// Closed inputs, no runtime knobs. A completed negative experiment is a report,
/// not a failed replay or a change to the production strategy.
pub async fn graph_report() -> Result<(bool, impl Serialize)> {
    let stock = replay(TrialStrategy::Base(Strategy::InstrumentedLinear)).await?;
    let ordinary = replay(TrialStrategy::Base(Strategy::Linear)).await?;
    ensure!(
        stock
            .phases
            .iter()
            .map(|p| &p.observed)
            .eq(ordinary.phases.iter().map(|p| &p.observed)),
        "observation changed Linear replay"
    );
    let joint = replay(TrialStrategy::Qualification(Qualification::Joint)).await?;
    let mut trials = Vec::new();
    for requested in [
        TrialStrategy::Graph(GraphTrial::Discover),
        TrialStrategy::Graph(GraphTrial::Admit),
        TrialStrategy::Combined,
    ] {
        let (mut run, recorded, deterministic) = replay_with_verdicts(requested).await?;
        let prefix = if requested == TrialStrategy::Combined {
            &joint
        } else {
            &stock
        };
        let verdict = compare(&stock, prefix, &run, recorded, deterministic)?;
        for (base, phase) in stock.phases.iter().zip(&mut run.phases) {
            phase.baseline_executed = base.executed;
        }
        trials.push(Trial {
            requested,
            verdict,
            phases: run.phases,
        });
    }
    let development_passed = trials.iter().all(|trial| trial.verdict.passed);
    let development = crate::contrasts::combined(false).await?;
    let confirmation = crate::contrasts::combined(true).await?;
    let fanout = fanout::compare().await?;
    let semantic = crate::semantic_gate::graph_gate().await?;
    let gate = |v: &serde_json::Value| {
        v["passed"]
            .as_bool()
            .ok_or_else(|| anyhow::anyhow!("missing graph gate"))
    };
    let measured = [
        gate(&fanout)?,
        gate(&semantic)?,
        gate(&development)?,
        gate(&confirmation)?,
    ];
    let passed = development_passed && measured.into_iter().all(|ok| ok);
    let report = serde_json::json!({
        "schema_version": 1, "production": "linear", "passed": passed,
        "coding_sha256": CODING_HASH, "precision_sha256": PRECISION_HASH, "vectors_sha256": VECTOR_HASH,
        "clock": "2026-01-01T00:00:00Z", "baseline": stock.phases, "trials": trials,
        "development_passed": development_passed, "fanout": fanout, "semantic": semantic,
        "combined_development": development, "combined_confirmation": confirmation,
    });
    Ok((passed, report))
}
