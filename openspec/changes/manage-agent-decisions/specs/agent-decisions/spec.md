# Spec Delta

## Purpose

Let a coding agent inspect and deliberately replace a named engineering decision without guessing from similarity, losing the prior rationale or acquiring human authority.

## ADDED Requirements

### Requirement: Explicit access only
The CLI and full MCP toolset SHALL expose the same decision write, exact lookup and read-only impact operations. The new MCP operations SHALL require full-toolset opt-in for both discovery and invocation. The six default schemas, installer permissions and existing direct-call routes SHALL remain unchanged. These operations MUST NOT fall back to generic writes, ranked recall or a different namespace.

#### Scenario: Unadvertised is not authorization
- **WHEN** an MCP client lists tools and directly invokes each new decision operation without full-toolset opt-in
- **THEN** none is advertised or dispatched, no file is opened, and the existing default tools and direct history route still work
- **AND** enabling the full toolset exposes the new operations without adding installer auto-approvals

#### Scenario: Legacy daemon or reconnect
- **WHEN** a new client connects or reconnects to a daemon that lacks decision support
- **THEN** a decision request fails before sending, with upgrade guidance and no weaker retry; ordinary compatible requests still work

### Requirement: Authored claims and bounded evidence
A decision write SHALL require a valid choice key, request ID, nonblank claim and rationale, and one project-relative file anchor with optional lines. The client SHALL supply the file hash and, for a range, the range hash. Invalid evidence MUST reject the whole decision without consuming the request ID. The daemon SHALL validate the submitted evidence shape without opening project files.

#### Scenario: Implementation evidence survives inspection
- **WHEN** a client records `Database/Production` with the claim `Use PostgreSQL`, its rationale and `src/db.rs:2-4`
- **THEN** the holder is an architecture decision under `database/production` with the stored claim, rationale and hashes of that file and range, without copying file contents
- **AND** the hashes identify captured bytes, not proof of correctness or of present freshness

#### Scenario: No silent fallback to an unhashed decision
- **WHEN** the path is absolute, traverses a parent, escapes via a symlink, is missing, unreadable, not regular or over 5 MiB, or the requested lines are malformed, absent or unhashable
- **THEN** the decision fails without a stored row, retirement, event or receipt; correction and retry with the same ID are possible
- **AND** ordinary CLI and hook captures retain their existing best-effort hashing behavior

### Requirement: Decision intent does not grant trust
The daemon SHALL preserve the ordinary write gate, connection provenance and trust derivation. The decision interface MUST NOT accept caller assertions of trust, curation, measured evidence, identity or permission to retire protected state. Hook capture MUST NOT infer a keyed write or a replacement from text, similarity or a tool result.

#### Scenario: Explicit is not confirmed
- **WHEN** an MCP client records a valid decision and a later transcript repeats or contradicts it
- **THEN** the write is agent-attested, absent attribution remains unknown, and the automatic fold cannot take or retire the key

#### Scenario: Protected target or forged authority
- **WHEN** the caller supplies an override, attempts a decision write from an unsupported channel, violates namespace policy or tries to replace a curated, quarantined or confidence-exhausted holder
- **THEN** the write fails without mutation and no origin or trust upgrade is recorded

### Requirement: Compare the current holder at commit
Creation SHALL require a vacant normalized key. Replacement SHALL name both the key and the expected holder UUID. Only its current nonarchived, nonsuperseded holder in the connection namespace may be replaced. The system SHALL atomically archive that holder, link it to its successor, transfer the key and commit the receipt. A failed handoff MUST NOT create an independent note, change lineage or notify subscribers.

#### Scenario: Conflict and stale identity
- **WHEN** a second create names an occupied key, or a replacement names a missing, foreign, archived, cleared, re-keyed or superseded predecessor
- **THEN** creation returns `choice_key_conflict` naming only the local holder; replacement returns `stale_plan` without revealing a foreign record, even if the requested key is now vacant
- **AND** ordinary best-effort supersession of an already resolved session fold retains its previous behavior

#### Scenario: Invalid predecessor cannot mean create
- **WHEN** a client supplies a null or malformed predecessor instead of omitting it on a vacant key
- **THEN** validation rejects the request before any write and the key stays vacant

#### Scenario: Two competing replacements
- **WHEN** CLI and MCP race with distinct requests against the same holder A
- **THEN** exactly one commits B, A points only to B, only B holds the key, and the loser leaves no note, vector, receipt, log entry or notification

### Requirement: Replay the write, not a new decision
Decision writes SHALL use the existing namespace-scoped 30-day request ledger. Identical canonical requests SHALL return the original UUID marked as replay before rechecking current ownership, without writing or extending expiry. Different operations or changed arguments under a live ID SHALL fail with `request_id_reused`. A receipt MUST NOT be presented as proof of current ownership.

#### Scenario: Lost reply after retirement
- **WHEN** the reply replacing A with B is lost and the identical request is retried after restart, even after B was retired or purged within the window
- **THEN** the response identifies B as the original result without a second retirement, resurrection, duplicate events or change to the current holder

#### Scenario: Changed evidence or operation
- **WHEN** the normalized key is unchanged but the client resubmits a changed rationale, predecessor, path, range or file hash, or reuses an ordinary remember ID
- **THEN** the conflicting request fails and the original receipt is intact
- **AND** an equivalent key spelling alone replays, while an expired ID undergoes all first-use checks again

### Requirement: Exact scoped current inspection
Lookup SHALL use only the normalized key and connection namespace, regardless of note type or ranking. It SHALL distinguish absent, restricted and available holders. Available results SHALL report ID, key, claim, rationale if recorded, confidence, provenance, trust, curation, anchors, dispute and pending dependency status from one consistent read. A failed required read MUST NOT look like absence or clean evidence. Lookup SHALL NOT record access or modify confidence.

#### Scenario: No best guess
- **WHEN** only development, archived, unkeyed or other-namespace notes match the requested production choice
- **THEN** lookup reports absent, with no ranked, global or historical substitute, even if embeddings are unavailable

#### Scenario: Ownership is not endorsement
- **WHEN** a holder is quarantined or below the existing recall confidence floor
- **THEN** lookup identifies a restricted slot without returning its body as guidance or permitting another create; explicit audit and human remediation remain separate

#### Scenario: Disputed or changing evidence
- **WHEN** an active contradiction involves the holder or a concurrent replacement changes the answer during inspection
- **THEN** the response describes one coherent holder and its warnings, or fails; no foreign link IDs are disclosed and contested claims are marked disputed rather than settled

### Requirement: Inspect prior rationale and disputes separately
Explicit UUID history SHALL expose the requested version's stored claim, context, provenance, confidence and available file and range hashes, bounded predecessor and successor IDs and active same-namespace contradiction evidence. It SHALL preserve cycle, truncation and unavailable-source indications. History MUST NOT infer a link from reuse of a key, invent missing evidence or treat a chain tip as proof of present key ownership.

#### Scenario: Follow a replacement
- **WHEN** B replaces A and the agent inspects B, then requests history for A by its predecessor ID
- **THEN** A is archived with its original rationale and stored anchors, B is its successor, and only a separate current-key lookup establishes which holder is active
- **AND** active contradictions on B are inspectable with direction and recorded reason; archived edges are not represented as live

#### Scenario: Disconnected histories and limits
- **WHEN** a released key is reused independently or the requested history exceeds a depth or byte bound
- **THEN** independent records are not stitched into a chain, omitted rows are signaled and an oversized target produces an explicit error rather than a clipped rationale

### Requirement: Inspect direct pending impact without resolution
An agent SHALL be able to inspect pending direct dependents by source UUID in the connection namespace, including after replacement. The bounded read SHALL expose dependent IDs and triggering events, distinguish snoozed from resolved warnings and signal continuation. It MUST NOT mutate review state, expose deleted source text, execute policy or grant resolution authority.

#### Scenario: Identify affected work
- **WHEN** a summary derives from A, another note implements A, a third merely references A and A is replaced by B
- **THEN** impact for A identifies the two active direct dependents and their supersession trigger, not references, indirect dependents or other namespaces
- **AND** the warning survives a snooze, disappears on acknowledgement of that event and returns on a new qualifying event

#### Scenario: Unrelated queue pressure and purge
- **WHEN** earlier unrelated review items fill a queue page, or a source is purged while its warnings remain
- **THEN** the scoped result can still enumerate its pending dependents with explicit page boundaries, and purge results contain no original source content
- **AND** on stable data, advancing past the last returned dependent UUID lists each dependent once, regardless of parallel edges; the final page has no continuation
