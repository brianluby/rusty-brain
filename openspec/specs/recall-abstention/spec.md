# recall-abstention Specification

## Purpose

Keep weak nearest matches out of a coding agent's prompt by default, while respecting deliberate operator control of the final recall gate.

## Requirements

### Requirement: Omission preserves the calibrated gate
Explicit and auto-started daemons SHALL use the engine's calibrated Linear top-result threshold when `[search] abstain_threshold` is absent. A healthy recall whose best surviving score is strictly below the applicable bar SHALL withhold all results and report `below_threshold`. The bar SHALL scale with the top result's session and trust priors.

#### Scenario: Missing file, section or key
- **WHEN** each omission is tested against a single eligible match above the candidate floor but below the calibrated bar
- **THEN** recall returns no results, `below_threshold`, no degradation and no access credit

#### Scenario: Strong match or equality
- **WHEN** the best eligible result meets or exceeds its scaled bar, including a session-scoped or lower-trust top
- **THEN** recall serves the ranked selection without a refusal reason or any additional per-result threshold

### Requirement: Explicit override or disable
A finite positive threshold through 1.0 inclusive SHALL replace the Linear top-result bar. Explicit numeric zero SHALL disable only that bar. Neither setting SHALL alter candidate scores, independent floors, access policy, eligibility, filtering, trust or evidence annotations. RRF SHALL remain exempt from Linear score gates.

#### Scenario: Overrides are effective in both directions
- **WHEN** a surviving weak match is above a configured lower bar, or a normally served strong match is below a configured higher bar
- **THEN** the first is served and the second is withheld with `below_threshold` on a healthy backend

#### Scenario: Explicit opt-out is narrow
- **WHEN** zero is configured and the query has one surviving weak hit and other below-floor, untrusted HTTP, legacy-unknown, confidence-exhausted, filtered or foreign candidates
- **THEN** only the surviving hit is returned and credited, with its dispute, staleness and dependency warnings intact where applicable

#### Scenario: Rank fusion uses its own scale
- **WHEN** the same eligible RRF query runs with omission, zero and 1.0
- **THEN** IDs and order are identical and the Linear gate never causes refusal

### Requirement: Invalid settings fail before admission
Malformed or wrong-typed file values, non-finite values and thresholds outside 0.0 through 1.0 SHALL fail startup with a configuration error, never a repaired default or silent opt-out. The same numeric rule SHALL apply to direct daemon construction, even for RRF and explicit model cutover.

#### Scenario: Bad configuration has no service side effects
- **WHEN** startup sees a string instead of a number, malformed configuration, NaN, infinity, a negative threshold or one above 1.0
- **THEN** it reports the invalid input without binding either listener, creating runtime or database state, or changing the recorded embedding space

### Requirement: Transports agree and preserve uncertainty
For the same namespace, eligible data and query, UDS, HTTP `/recall` and HTTP `/ops` SHALL agree on ranked IDs, abstention and degradation. An embedding outage SHALL preserve lexical and graph fallback and take precedence in every empty outcome. Clients SHALL NOT present a gated or degraded refusal as positive evidence.

#### Scenario: Degraded and withheld
- **WHEN** the embedding provider fails and the only surviving keyword hit is below the configured bar
- **THEN** all transports return no results, `degraded=true` and `degraded_backend`, and consumers that display a reason distinguish the outage from a healthy refusal

#### Scenario: Degraded but useful
- **WHEN** the provider fails but lexical evidence clears the bar
- **THEN** the hit is returned with degradation indicated and no abstention code

#### Scenario: Healthy absence is not a gate decision
- **WHEN** a healthy query has no eligible candidates, or its explicit filter alone excluded all eligible matches
- **THEN** the existing `no_candidates` or `filter_excluded` reason respectively is preserved; CLI, MCP and hook output do not inject a withheld hit
