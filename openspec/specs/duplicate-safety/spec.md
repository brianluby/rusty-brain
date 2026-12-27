# duplicate-safety Specification

## Purpose

Keeps disputes, decisions, supporting facts and their histories intact when automated maintenance encounters similar memories.

## Requirements

### Requirement: Similarity cannot authorize retirement
Hook suppression with or without a request ID, scheduled or requested consolidation, and automatic review SHALL require two distinct, current, recall-eligible memories in the same namespace with exactly equal content, summary, context, type, keywords, tags, related files, anchors and hashes, confidence, trust, and provenance including actual session identity. A similarity threshold alone SHALL NOT authorize a change.

#### Scenario: Same vector but different claim or evidence
- **WHEN** either order of a pair passes the similarity threshold but differs by negation, a number, punctuation, file range, anchor hash, scope, confidence or trust
- **THEN** neither side is automatically retired, combined or rewritten

#### Scenario: Equal text across origins
- **WHEN** two texts match but sessions, authors, hosts, agents, channels or sources differ, or either member is quarantined
- **THEN** no automatic collapse occurs and neither memory gains a different origin or recall eligibility

### Requirement: Decisions and histories stay independent
Automatic duplicate handling SHALL exclude architecture decisions, constraints, preferences, `confirmed-decision` captures, and either endpoint of a recorded supersession, including a live tip with an archived predecessor. Hooks and consolidation SHALL retain a sole protected survivor of an otherwise eligible pair under the choice and curation rules. Policy merge SHALL NOT retire any curated or keyed member.

#### Scenario: Multiple decision scopes
- **WHEN** identical text appears under two different choice keys or on two independent decision chains, or a keyed and a different curated member would each have to survive
- **THEN** both records, their current status, keys and their original histories remain intact

#### Scenario: A new predecessor changes the next pair
- **WHEN** an eligible first collapse gives the survivor an incoming predecessor before a second automatic retirement involving it
- **THEN** the second pair is not collapsed even within the same cluster or hook write

#### Scenario: Exactly one protected ordinary member
- **WHEN** a hook or consolidation encounters an otherwise eligible pair with one curated or keyed member in either input order
- **THEN** the protected member alone survives unchanged and no key is lost or transferred

### Requirement: Evidence overrides queue visibility
Every automatic path SHALL reject a pair if either member has any incident authored or uncertain link, active contradiction, changed or missing anchor observation or pending dependency review. Only proven automatic similarity references are exempt as links. A hidden, snoozed or unlisted dispute or warning SHALL retain its protection.

#### Scenario: A contradiction overlaps a near duplicate
- **WHEN** two identical rows contradict each other, or one contradicts a third row, in either edge direction, even if the contradiction is snoozed or outside the listing window
- **THEN** policy preview never plans that merge, apply never performs it and active endpoints remain contested in recall

#### Scenario: A reason is not an origin
- **WHEN** a user wrote a reference with reason `similar` or an older reference lacks an origin record
- **THEN** automatic processing preserves both endpoints, while an otherwise eligible pair with only system-generated similarity references remains eligible

#### Scenario: Evidence hidden from a policy
- **WHEN** either member has a snoozed drift or dependency item, including a pending warning for a deleted source
- **THEN** the evidence item is absent from policy output but no automatic duplicate action retires either member

### Requirement: Current evidence decides the write
Plans SHALL only propose eligible automatic pairs, without hiding uncertain noncontradictory candidates from ordinary human review. Each mutation SHALL check both current records, protections, lineage and evidence within the same transaction as the retirement. A prepared merge SHALL only commit if its inputs are still current. A stale item SHALL leave no per-item change and SHALL NOT stop an unrelated safe item.

#### Scenario: Concurrent edit or late evidence
- **WHEN** a member is edited, scrubbed, deleted, protected, disputed or given a predecessor after selection and the contemplated action is no longer safe or its composition is stale
- **THEN** no obsolete text, new row, link copy, archive, vector change, resolution, or change notification results from that item and a later independent eligible pair can still succeed

#### Scenario: Mislabelled direct merge
- **WHEN** a client calls a live contradictory pair a near duplicate and explicitly requests merge
- **THEN** the request is refused without mutation; intentional contradiction resolution and explicit supersession remain available through their own actions

#### Scenario: Intentional human merge
- **WHEN** a reviewer explicitly merges a live noncontradictory, nonquarantined, unkeyed near pair with different bodies, no outstanding purge warning and unchanged inputs
- **THEN** the ordinary manual merge retains both bodies and external relationships and records the reviewed resolution

### Requirement: Successful automatic work preserves authority and observability
A successful automatic merge SHALL preserve the original evidence, trust, confidence and provenance. Policy merge SHALL atomically record a new combined memory, both predecessor pointers and the resolution; hook and consolidation collapse SHALL report the actual survivor. Request-ID replay SHALL return the committed result without another collapse. Preview SHALL be read-only.

#### Scenario: Safe control alongside unsafe candidates
- **WHEN** policy preview and apply see an eligible ordinary pair alongside a closer but protected neighbor within the candidate budget
- **THEN** preview plans only the eligible merge and changes nothing; apply archives the two originals into one equally attributed memory, publishes one creation and two archives with distinct positions, and a repeat performs no additional merge

#### Scenario: Hook acknowledgement is lost
- **WHEN** a keyed hook stores an eligible duplicate, commits a collapse into an older protected survivor and retries with the same request ID and arguments
- **THEN** the replay returns the same survivor and appends no further memory or event
