# query-evidence-qualification Specification

**Evaluation only.** These are acceptance criteria for the qualification trial, not guarantees of production Linear recall. [The candidate failed promotion](../../../docs/eval/assertion-precision.md#milestone-22-query-evidence-qualification).

## Purpose

Keep adjacent but unsupported facts out of ranked Linear recall while retaining complementary evidence, current decisions and visible disagreements.

## Requirements

### Requirement: Separate hypotheses and measure uncertainty
The development experiment SHALL assess qualifier compatibility, requested-property support and vector-only admission independently before combination. It MUST report supported, unsupported and uncertain classifications and quantify lost positives if uncertain evidence is rejected. The following acceptance scenarios govern the trial, not an automatic production switch.

#### Scenario: A missing qualifier is not an explicit contradiction
- **WHEN** evaluating comparison, reverse lookup, history, explanation and partial multi-fact evidence with incomplete qualifiers
- **THEN** the trial separates uncertainty from conflict and counts losses per facet under both retain and reject treatments
- **AND** unsupported hash-only generalizations cannot promote a semantic policy

### Requirement: Reject unsupported answers before selection
When the requested attribute is missing or an apparent match is unsupported, Linear recall SHALL withhold the unsupported candidate before assigning result slots. A healthy rejection of all otherwise eligible candidates SHALL return no IDs, no access credit, and `below_threshold`. The system MUST NOT infer a missing fact from a related topic.

#### Scenario: Same subject, different attribute
- **WHEN** the project has only a deployment health endpoint and a user asks which region hosts deployment
- **THEN** no endpoint is returned, the healthy refusal is explicit and the endpoint gains no access credit
- **AND** an answerable request for the endpoint still returns it; adding an explicit region fact permits that fact for the region question

#### Scenario: Unsupported nearest neighbor
- **WHEN** a payroll policy question retrieves unrelated office or garden notes only through weak vector matches
- **THEN** the result is a healthy refusal, not a nearest neighbor or a provider error
- **AND** a supported semantic paraphrase without literal overlap remains retrievable in an independent recorded control

### Requirement: Preserve compatible evidence, not merely first place
Linear recall SHALL exclude incompatible alternatives and incidental topical overlap while retaining all supported complementary facts within the requested limit. Rejection SHALL free the slot for later eligible candidates. A source multiplier or prior access alone MUST NOT establish support or invalidate relevant session evidence.

#### Scenario: Wrong qualifier scores highest
- **WHEN** production and development endpoints share most words and the development endpoint scores higher for a production request
- **THEN** only the production endpoint is served, even at limit one
- **AND** a request for the development endpoint returns it, and a comparison request can return both

#### Scenario: Independent topics in one session
- **WHEN** authentication and storage policy questions run alone, in sequence and in reverse order with overlapping session chatter
- **THEN** each returns only its own policy in every ordering, without changing the result based on the previous turn
- **AND** a relevant session-only answer remains eligible when it is the sole supporting evidence

#### Scenario: Multiple useful rows
- **WHEN** five complementary deployment requirements compete with chatter and the requested result limit is at least five
- **THEN** the result contains all five requirements without extras

#### Scenario: Disputed instructions
- **WHEN** two active opposing instructions match the same request and the requested result limit is at least two
- **THEN** the result contains both contested IDs with their warning and no obsolete predecessor

### Requirement: Preserve operational boundaries
Qualification SHALL preserve eligibility, filter semantics, pending evidence annotations, audit validity and reason precedence across supported transports. It MUST NOT add model calls, change the configured best-survivor threshold, use a second per-row score bar after that gate, or apply Linear rules to rank fusion.

#### Scenario: Threshold and degradation controls
- **WHEN** the bar is omitted, explicitly zero or positive, or embedding fails
- **THEN** zero disables only the existing top bar, equality still passes it and no unsupported row is restored by an override
- **AND** empty degraded recall reports `degraded_backend`, while a useful lexical fallback stays marked degraded without a refusal

#### Scenario: Absence, filtering and rank fusion
- **WHEN** there are no eligible candidates, a filter alone eliminates the available matches, or the caller selects reciprocal rank fusion
- **THEN** healthy empties retain `no_candidates` or `filter_excluded` respectively, and rank-fusion IDs and order match baseline
