# trustworthy-memory-evaluation Specification

## Purpose

Give maintainers reproducible evidence that local engineering memory survives capture, storage, recovery and retrieval without losing its identity or qualifications. Distinguish known retrieval limitations from regressions and missing evidence.

## Requirements

### Requirement: Offline acceptance separates execution from capability
Milestone 1 acceptance SHALL require completed, isolated, offline runs of all named checks. It MUST show required verdicts separately from diagnostic observations and execution failures. No live agent, external judge, production data, model download, fallback embedding, or adjustment of ranking, labels or thresholds is permitted.

#### Scenario: Diagnostic misses do not mask a regression
- **WHEN** a diagnostic misses its target but all required checks pass
- **THEN** the diagnostic is reported as a miss with its observed evidence, not as success or an omitted case
- **AND** if any required check fails the milestone fails regardless of aggregate scores or process success

#### Scenario: Missing evidence is not a negative answer
- **WHEN** a case or expected phase is missing, skipped or duplicated, an input recording is invalid, or ordinary replay degrades or fails
- **THEN** acceptance is incomplete and cannot pass, even for an empty expected result or diagnostic case
- **AND** a deliberately induced failure counts only when its expected error and safety postconditions are observed

### Requirement: Exact retrieval and qualification oracles
Offline retrieval checks SHALL compare complete expected and observed ID sets, rejecting omissions, extras, forbidden rows and duplicate output. Required recorded cases MUST also enforce their channel, history and dispute qualifications. Synthetic, recorded development and independent held-out results MUST remain separate.

#### Scenario: Recorded supported capabilities
- **WHEN** the committed coding-memory recording is replayed
- **THEN** the indexed decision and incident must both be directly available and returned, and the controlled one-hop incident must be found only through its authored graph path
- **AND** active timeout recall must return only the tip while untruncated explicit history marks the prior archived and the tip current
- **AND** both active opposing instructions must be returned as contested without the obsolete instruction

#### Scenario: Unanswered region and unsupported distance
- **WHEN** the deployment-region and two-hop diagnostics run
- **THEN** the first succeeds only with empty results and an explicit abstention reason; deployment-adjacent evidence is forbidden
- **AND** the second still requires the seed, bridge and distance-two target for success; a missing target remains a miss and direct leakage invalidates the controlled experiment

#### Scenario: Independent controls
- **WHEN** the synthetic precision and frozen semantic evaluations are run
- **THEN** supersession, five-slot budget and namespace selection remain exact required checks; environment, unknown-topic and sequential topic-switch cases remain separately scored diagnostics
- **AND** the sealed semantic gate retains its independent thresholds, aggregate-only holdout and no-fallback requirements

### Requirement: Durability and lifecycle evidence
Acceptance SHALL require observed state transitions from the owning backup, recovery, automatic duplicate and deletion scenarios. Pre-authored engine state or record counts alone MUST NOT qualify as evidence of these transitions.

#### Scenario: Large snapshot and recovery (0.1 and 0.2)
- **WHEN** a namespace larger than 1,000 rows with oversized content, history and restricted evidence is backed up under concurrent writes and recovered
- **THEN** the completed snapshot must match a single eligible ID set and recovery must preserve identity, relationships, qualifications, restrictions and eligibility without authority gain
- **AND** interruption, invalid retention, foreign rotation, corruption, populated-target conflict, rollback and identical replay checks must demonstrate preservation of prior valid state

#### Scenario: Protected evidence and cleanup (0.4 and 0.5)
- **WHEN** automatic duplicate actions race a new dispute or encounter scoped, curated, linked or pending-review evidence
- **THEN** unsafe actions must leave protected IDs and lineage intact, including snoozed reviews, while an eligible control still exercises the mutation path
- **AND** separate deletion checks must distinguish archive from hard removal and demonstrate logical absence, explicit incomplete cleanup and safe retry after a blocked checkpoint and restart

### Requirement: Real boundary evidence
Acceptance SHALL exercise actual daemon, transport and hook behavior for configuration, attribution and audit consistency. A successful hook exit, mock reply, engine-only test or matching prose without the correct identity and qualification MUST NOT satisfy these checks.

#### Scenario: Default and audit consistency (0.3 and 0.7)
- **WHEN** daemon tests send positive and below-threshold controls with omitted, enabled, disabled and invalid settings through supported startup and request paths
- **THEN** the omitted setting must preserve the calibrated default, explicit settings must be honored and invalid settings rejected; degradation must not count as abstention
- **AND** a concurrent write during audited retrieval must yield a matching result and corpus fingerprint or an explicit non-reproducible outcome, with a stable control proving the audit path ran

#### Scenario: Provenance through a fresh prompt (0.6)
- **WHEN** Claude Code and OMP capture checks mix human evidence with generated, inherited, injected and diagnostic material across interruption and repeated checkpoints
- **THEN** they must show correct origin, no spurious replacement, promotion or recursive capture, idempotent final IDs and only validated explicit read links
- **AND** a real fresh-session prompt after a captured summary's source is superseded must deliver the current fact and dependent summary once each, with the correct trust labels and dependency warning on the summary, excluding the obsolete source
