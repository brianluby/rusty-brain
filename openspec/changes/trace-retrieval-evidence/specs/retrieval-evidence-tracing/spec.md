# Spec Delta

## Purpose

Explain which retrieval or prompt preparation decision caused a development case to miss, without changing recall or disclosing real memories.

## ADDED Requirements

### Requirement: Attribute decisions to the executing query
An opt-in development replay SHALL identify the run, input hashes, provider, clock, fusion mode and limits. For each query it SHALL distinguish candidates actually seen by each channel, eligibility, path, signal contributions, adjusted score, applicable gates, slot selection and final outcome. An independent topology probe or a predicted score MUST NOT count as an observed decision.

#### Scenario: Missing at discovery versus rejected later
- **WHEN** an expected ID is absent from all candidate channels and another candidate falls below its floor
- **THEN** the first is reported as not retrieved without an invented score, and the second has its channel inputs, effective floor and rejection recorded
- **AND** a vector hit with zero contribution is distinguishable from an absent vector hit

#### Scenario: Qualified result withheld
- **WHEN** candidates clear their individual floors but the top result fails its effective bar
- **THEN** the report distinguishes the set withheld by the gate from filtered or limit-excluded rows, and records the final reason, degradation and zero served IDs

### Requirement: Trace without changing retrieval
A traced replay SHALL use the same retrieval operation as normal replay. Enabling it MUST NOT change provider calls, store operations, ranking, order, annotations, snapshot availability, refusal or access accounting under controlled identical conditions. Detailed traces SHALL be limited to explicit development fixtures; ordinary and held-out runs MUST NOT emit them.

#### Scenario: Differential replay
- **WHEN** traced and untraced development replays run from identical fresh stores
- **THEN** all fourteen query or history phases agree on applicable observable outputs and operation counts, including diagnostic misses, and non-ranked history phases are labelled separately

#### Scenario: Unsupported input
- **WHEN** a trace is requested for a holdout, user database or arbitrary recording
- **THEN** the request is refused before any row-level output, without logging queries, text, vectors, identifiers or source paths from that input

### Requirement: Distinguish delivery and incomplete evidence
Evaluation SHALL report exact missing, extra, forbidden and duplicate IDs, qualifications, refusals and execution failures separately. Prompt preparation SHALL be a separate measured phase, not inferred from ranked results or counted as evidence of agent use. Ordinary missing, duplicate, degraded, substituted or skipped phases MUST invalidate the run.

#### Scenario: Budget excludes evidence
- **WHEN** a dynamic memory does not fit with framing, a shorter one fits and a stable entry overlaps a returned memory
- **THEN** the report identifies the prepared IDs once each, the excluded entry and the charged token count within budget, independently of the recall verdict
- **AND** a prepared ID whose discriminating text was truncated is not counted as full evidence delivery

#### Scenario: An empty answer is not proof of execution
- **WHEN** a negative case has an absent query, a failed provider or incomplete trace
- **THEN** it cannot contribute a successful abstention, even if the remaining observed ID set is empty
