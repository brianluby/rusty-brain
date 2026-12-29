# Proposal

## Why

At `b5a63ac`, offline coding-memory replay completed but passed only four of six cases. A successful process is not proof that evidence was correct, and engine replay cannot prove that a backup, daemon configuration or hook preserved it.

## What Changes

- Make the supported recorded-vector assertions run offline by default. Keep the unanswered-region and unsupported two-hop failures visible as separate diagnostics with their original exact oracles. Keep existing precision and sealed semantic checks independent.
- Require evidence of the seven Milestone 1 contracts, 0.1–0.7, at their actual boundaries. Reuse each owning change's regressions; extend the existing real hook/daemon lifecycle journey only for missing cross-session evidence checks.
- Document a reproducible, fail-closed acceptance procedure with per-case outcomes, execution errors and limitations. A gate result is neither an agent success rate nor a semantic quality claim.
- No ranking, threshold tuning, new provider, live agent, external service, production data or separate evaluator.

## Capabilities

### New Capabilities
- `trustworthy-memory-evaluation`: offline acceptance of evidence integrity and qualification across retrieval, lifecycle and delivery, separating required behavior from diagnostic accuracy.

### Modified Capabilities

None. This verifies the existing evidence safeguards and sibling changes without changing their product contracts.

## Impact

`crates/rb-eval/{src,tests}/coding_memory.rs`, the assertion-precision integration test, `crates/rusty-brain/tests/evidence_lifecycle.rs` and evaluation guidance in `docs/eval/`. Reuse the committed recordings, Rust test harnesses and offline binaries. No storage migration, wire change, new dependency, live scorecard requirement or change to existing report schemas or CLI exit semantics.