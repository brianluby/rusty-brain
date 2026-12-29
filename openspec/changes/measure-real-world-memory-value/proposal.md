# Proposal

## Why

A successful lookup or prepared prompt does not show that an engineer used the right decision, avoided stale guidance or saved effort. Before expanding beyond Claude Code and OMP, operators need evidence from ordinary work that preserves failures, missing observations and repository boundaries.

## What Changes

- Define a voluntary, 14-day observation protocol for `rusty-brain`, `armorer`, `armorer-workflows`, one operator-selected TypeScript repository and one distinct dormant repository. Require explicit authorization, verified recovery and readiness evidence before use. Gate Codex and OpenCode separately after the initial cohort.
- Add an offline maintainer scorecard for bounded, manually adjudicated counts only. Report capture, precision, usefulness, cross-agent and decision reuse, stale guidance, leakage, duplication, corrections, context overhead and latency by repository and host. Distinguish missing instrumentation from measured zero.
- Predeclare sampling, stop conditions, minimum evidence and criteria for recommending or withholding wider adoption. Keep offline regression, controlled live checks and observational results separate. Preparing the scorecard neither admits nor runs a pilot.

## Capabilities

### New Capabilities

- `adoption-scorecard`: Privacy-preserving assessment of observed memory utility and safety for specific repository and agent cohorts.

### Modified Capabilities

None. The new scorecard does not change the established paired or offline gates.

## Impact

Add a local script and synthetic tests under `scripts/` plus an operator protocol under `docs/eval/`. Use reviewed readiness, identity and lifecycle evidence from the companion changes, not automatic probes. No product instrumentation, new dependencies, DB access, analytics, provider calls, credentials, installer changes, CI jobs or changes to frozen evaluations, the paired Phase 5 study or release automation.