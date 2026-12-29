# bounded-graph-evidence Specification

**Evaluation only.** These are acceptance criteria for the two-hop trial, not guarantees of production recall. [The trial failed promotion](../../../docs/eval/assertion-precision.md#milestone-23-bounded-graph-evidence). Production Linear still traverses one hop.

## Purpose

Recover an incident reached only through two trusted topical references without admitting arbitrary neighbors or revealing an excluded bridge.

## Requirements

### Requirement: Complete eligible paths only
For default active Linear recall, indirect expansion SHALL use at most two directed edges from the first eligible keyword seed. Each edge on the added path MUST be an eligible reference, excluding generated similarity hints and ambiguous historical similarity edges. The seed, bridge and target SHALL independently satisfy scope, active state, confidence, trust and request filters. Ineligible intermediates MUST NOT contribute reachability.

#### Scenario: A graph-only incident
- **WHEN** an eligible keyword seed points to a bridge which points to a resolution, and neither neighbor appears in a direct channel in the controlled incident case
- **THEN** discovery traces the graph-only resolution at distance two without serving it; only a later independently qualified trial may return exactly the seed, bridge and resolution
- **AND** removing either edge eliminates this route, and an independent one-hop probe cannot reach the resolution

#### Scenario: A disallowed bridge or edge
- **WHEN** either reference is reversed, replaced by a provenance link, generated hint or ambiguous similarity edge, or the bridge is foreign, archived, quarantined, below confidence or excluded by a requested filter
- **THEN** no target is discovered or credited by that route, even if the target is itself eligible
- **AND** a separate valid direct match remains independently available with no false two-hop attribution

### Requirement: Bound work before expansion
The additional search SHALL use a deterministic bounded edge budget, deduplicate candidates and retain minimum distance. It SHALL stop after two hops and respect the caller's result limit. It MUST NOT displace a qualifying direct or one-hop result, return the seed twice, or create access credit for merely traversed rows.

#### Scenario: Non-ranking edge invariance
- **WHEN** arbitrary `derived_from` links are inserted before, among or after eligible references
- **THEN** they consume no ranked-edge slots and leave ranked IDs, scores, order, attribution and truncation unchanged
- **AND** storage work is bounded independently of admitted edge count

#### Scenario: Cycles, diamonds and hubs
- **WHEN** paths overlap, cycle to the seed, include a shorter path, or exceed the declared per-bridge and total budgets
- **THEN** the same inputs yield the same bounded selection regardless of insertion order, each ID appears once at its shortest observed distance, and the trace identifies truncation without exposing excluded records

#### Scenario: No remaining slot
- **WHEN** ordinary qualified results fill the budget, or the request has no eligible keyword seed
- **THEN** no second-hop work is performed and existing results and scores are unchanged

### Requirement: Admit path evidence without relaxing unrelated gates
Only a complete, supported path with a selected seed and bridge SHALL qualify for separate second-hop admission. The extension MUST NOT rescue a refused query, relax direct or first-hop floors, manufacture a direct hit, change other fusion modes or bypass pending warnings. Added reads SHALL fall inside the existing ranked audit interval.

#### Scenario: Identical topology, different relevance
- **WHEN** a unique continuation leads to a relevant incident in one fixture and an unrelated scheduling note in another
- **THEN** initial discovery returns neither extra row and grants neither access credit
- **AND** a later admission trial MUST demonstrate independent query support and zero unrelated admissions; uniqueness and spare capacity cannot waive a floor

#### Scenario: Path support versus unrelated weak evidence
- **WHEN** the controlled resolution misses the ordinary floor but its path qualifies, and an unrelated weak candidate also misses its floor
- **THEN** only the supported resolution may fill a remaining slot with its actual score and qualifications, and neither candidate can override a top-result refusal

#### Scenario: Evidence changes during traversal
- **WHEN** a covered write intervenes between seed selection and final annotation
- **THEN** the read cannot claim a verified snapshot for different generations, and the extension never combines edges from incompatible reads into a new path
- **AND** a stable control returns verified results with the same dispute, staleness and dependency disclosures as ordinary recall
