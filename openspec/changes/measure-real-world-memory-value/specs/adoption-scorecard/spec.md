# Spec Delta

## Purpose

Help operators decide whether to expand memory use from ordinary engineering work without collecting its contents or mistaking recall exposure for benefit.

## ADDED Requirements

### Requirement: Authorization precedes observation
A pilot SHALL require explicit revocable consent for each repository and host, a frozen scope and operator-reviewed evidence of safety, project identity, agent readiness and recovery before observation. Namespaces MUST NOT substitute for separate database and daemon profiles across security domains. No automatic cross-project sharing is permitted.

#### Scenario: Readiness is not authorization
- **WHEN** approval, applicable safety or resource evidence, verified project isolation, supported lifecycle evidence or a verified recoverable backup for existing data is absent
- **THEN** the scorecard reports blocked admission with the missing categories and cannot accept pilot observations as authorized
- **AND** preparation alone never opts in, enables capture, opens stores or initiates work

#### Scenario: A required measure is unavailable before enrollment
- **WHEN** the intended host cannot distinguish prepared context from prompt results or cannot expose the required timing or capture confirmation without new instrumentation
- **THEN** admission is blocked for that cohort rather than assuming an outcome or collecting private traces
- **AND** a synthetic rehearsal may test the worksheet but cannot count toward the sample

#### Scenario: Withdrawal or safety incident
- **WHEN** consent is withdrawn, or a suspected leak, unsafe capture, missing required qualification, isolation breach or memory-induced error is observed even outside the scored sample
- **THEN** observation and expansion stop immediately regardless of the other metrics
- **AND** withdrawal ends retention of the affected pilot data; any restart requires fresh authorization and a new window

### Requirement: A bounded, staged cohort
The initial cohort SHALL cover `rusty-brain`, `armorer`, `armorer-workflows`, a distinct operator-selected TypeScript project and a distinct dormant project with Claude Code and OMP for 14 consecutive days. Each repository-host cell SHALL count the first five eligible ordinary sessions at most, including failures. The report MUST retain empty cells and identify unsupported or unavailable hosts.

#### Scenario: Sparse return to a dormant project
- **WHEN** no eligible work occurs in the dormant repository before the exclusive end
- **THEN** both dormant cells report no observations and the cohort lacks sufficient evidence
- **AND** no synthetic tasks, late substitutions, extended window or dropped cells can fill the gap

#### Scenario: Later hosts
- **WHEN** Codex or OpenCode lacks verified installation, capture through fold, prompt recall or same-project handoff evidence, or the initial cohort has not qualified
- **THEN** that host remains gated even if its MCP tools work
- **AND** a qualified later host requires separate consent and a new window against a reference host, never retroactive pooling

### Requirement: Local aggregate input only
The optional assessment SHALL accept only bounded, closed-schema, manually supplied aggregate data and produce aggregate results locally. It MUST NOT inspect databases, prompts, memory bodies, logs, scratch or profiles; write to stores; run agents or inference; send analytics; or install runtime instrumentation. Invalid input MUST fail without echoing submitted content or producing a partial recommendation.

#### Scenario: Unsafe or inconsistent observations
- **WHEN** input exceeds the limit, contains identifiers or free text outside fixed labels, repeats a cell or key, or reports more uses than exposures
- **THEN** the assessment rejects the submission with a bounded non-content error and no recommendation

#### Scenario: Absent runtime evidence
- **WHEN** the operator cannot see capture confirmation or a latency measurement
- **THEN** the scorecard records unavailable evidence without querying, replaying or mutating anything to fill it

### Requirement: Utility requires human adjudication
Each repository-host report SHALL show counts, denominators and missing evidence for capture success, retrieval precision, useful action, cross-agent reuse, decision reuse, stale exposure and influence, namespace leakage, duplicate guidance, user corrections, prompt overhead and recall latency. A user MUST verify relevance against current project evidence and use against an actual task outcome. Unsupported observations MUST NOT become zeros or successes.

#### Scenario: Exposure is not utility
- **WHEN** a user sees three assessable top results, two relevant, one of which changes the work, and only the unused relevant result came from another agent
- **THEN** precision is 2/3, useful results are 1/3 and cross-agent use is 0/1 known cross-agent exposures
- **AND** a prepared preview, read-set link, lookup, repeated exposure or agent claim alone earns no use credit

#### Scenario: Truncated evidence
- **WHEN** the correct ID was prepared but the visible preview lost the operative constraint
- **THEN** count a confirmed visibility loss separately, not a successful recall or a ranking miss
- **AND** if the actual preview cannot be judged, visibility remains unknown

#### Scenario: Misleading guidance
- **WHEN** the user rejects an obsolete decision and corrects the agent before it acts
- **THEN** the report counts stale exposure and user correction separately from stale influence and awards no successful decision reuse
- **AND** guidance from `armorer` appearing without authorization in `armorer-workflows` triggers a stop even if accurate

#### Scenario: Measured zero versus unavailable
- **WHEN** a completed prompt visibly adds nothing but the host exposes no retrieval timing
- **THEN** overhead includes a measured zero while latency remains unavailable with its own sample count; timeouts and failures are not fast successes

### Requirement: Independent, falsifiable decisions
The scorecard SHALL distinguish blocked or invalid input, immediate stop, interim observations, insufficient evidence, missed criteria and a bounded recommendation. No favorable average may erase a failed cell. Controlled live checks, frozen offline gates and actual use MUST remain separate; no verdict SHALL change their inputs, thresholds, issue state, release jobs or authorization.

#### Scenario: Coverage and thresholds
- **WHEN** the window closes with fewer than three eligible sessions in any cell or missing mandatory measurements
- **THEN** a positive recommendation is withheld with the missing denominators
- **AND** if fully measured work shows no useful recall, the outcome is a failed value criterion rather than an empty success

#### Scenario: Positive observations with unresolved independent checks
- **WHEN** all pilot criteria are met but an independent check lacks current passing evidence
- **THEN** the observed value result remains visible but broader readiness is withheld, with no claim of CI recovery, causal savings, parity or general release safety
