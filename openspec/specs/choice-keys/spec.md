# choice-keys Specification

## Purpose

Lets a memory declare which choice it settles, so a namespace holds one current answer per choice, replacing it is always explicit, and diverging answers across namespaces can be listed.

## Requirements

### Requirement: Memories can carry a choice key
A memory SHALL accept an optional choice key naming the choice it settles, for example `http-client`. The key SHALL be normalized by trimming, lower-casing and replacing spaces and underscores with hyphens, and SHALL then be 1 to 64 characters from `a-z`, `0-9`, `-`, `.` and `/`. A key that fails this rule SHALL be rejected. Memories without a key SHALL behave as they do today.

#### Scenario: Key is normalized on write
- **WHEN** a client stores a memory with the choice key `HTTP Client`
- **THEN** the memory is stored with the choice key `http-client`

#### Scenario: Invalid key is rejected
- **WHEN** a client stores a memory with a 90-character choice key
- **THEN** the write is rejected with a validation error and nothing is stored

#### Scenario: Key is returned with the memory
- **WHEN** a memory with a choice key is returned by get, list, recall or context
- **THEN** the result includes the key

### Requirement: One active holder per key in a namespace
A namespace SHALL hold at most one active memory per choice key. A write that would give a second active memory the same key SHALL be rejected with a `choice_key_conflict` error that identifies the current holder, unless the write supersedes that holder. The rule SHALL apply equally to setting a key through an update.

#### Scenario: Second holder is rejected
- **WHEN** a namespace has an active memory with key `id-format` and a client stores another memory with the same key without superseding it
- **THEN** the write is rejected with `choice_key_conflict` naming the existing memory

#### Scenario: Same key in different namespaces is allowed
- **WHEN** the global namespace and a project namespace each store a memory with key `id-format`
- **THEN** both writes succeed

#### Scenario: Update cannot create a second holder
- **WHEN** a client updates an active memory to a key already held by another active memory in the namespace
- **THEN** the update is rejected with `choice_key_conflict`

### Requirement: Replacing a holder is an explicit supersede
A write that supersedes the current holder of a key SHALL archive the holder and make the new memory the holder. When the superseding write names no choice key, the new memory SHALL inherit the holder's key. Existing protections on superseding a human-curated memory SHALL continue to apply.

#### Scenario: Supersede transfers the key
- **WHEN** a client stores a memory with key `http-client` that supersedes the current holder
- **THEN** the old holder is archived, the new memory is the only active holder, and the old memory records what superseded it

#### Scenario: Key is inherited when omitted
- **WHEN** a client supersedes the holder of `http-client` with a memory that names no key
- **THEN** the new memory holds the key `http-client`

#### Scenario: Curated holder stays protected
- **WHEN** a client without curated-supersede authorization supersedes a human-curated holder
- **THEN** the write is rejected as it is today and the holder keeps the key

### Requirement: Supersession preserves the normalized choice
An explicit supersede SHALL compare normalized keys. A replacement that names a different key SHALL be rejected without changing either holder. If another active memory in the namespace holds the requested key, the error SHALL be `choice_key_conflict` naming that holder; otherwise it SHALL be `InvalidArgument` with guidance to supersede without a key to inherit, then update the key.

#### Scenario: Equivalent spelling transfers ownership
- **WHEN** a replacement for the holder of `http-client` names ` HTTP_Client `
- **THEN** the replacement becomes the sole active holder of `http-client`

#### Scenario: A different key is occupied
- **WHEN** a replacement for the holder of `http-client` names `DB Engine` and another active memory B holds `db-engine` in the same namespace
- **THEN** the write fails with `choice_key_conflict` naming B and both original holders remain active

#### Scenario: A different key is available
- **WHEN** a replacement for the holder of `http-client` names an unoccupied key `transport`
- **THEN** the write fails with `InvalidArgument` and the guidance “supersede without a key to inherit, then update the key”, and the original holder remains active

### Requirement: Guard against losing a choice during retirement
Generic supersede and review merge SHALL NOT retire a keyed holder in favor of a memory that would not hold the same key. A distinct `SupersedeGuard` outcome SHALL map to `InvalidArgument` for direct requests. Review-queue and consolidation planners SHALL exclude unsafe pairs before proposing work. If a key change after planning makes a planned retirement unsafe, the apply-time guard SHALL return `StalePlan` and the sweep SHALL skip that item and continue.

#### Scenario: Direct supersede cannot discard a key
- **WHEN** a direct generic supersede would retire `http-client` in favor of an unkeyed memory or a holder of another key
- **THEN** the operation returns `InvalidArgument` and neither memory changes

#### Scenario: Direct review merge cannot discard a key
- **WHEN** a direct merge request would retire a keyed memory without preserving its key
- **THEN** the operation returns `InvalidArgument` without committing a merge

#### Scenario: Unsafe pairs are not planned
- **WHEN** a review queue or consolidation pass considers a pair that cannot be combined without losing a key
- **THEN** neither planner schedules that pair and eligible pairs remain available

#### Scenario: A new key invalidates a plan
- **WHEN** a memory slated for retirement acquires a key after review or consolidation planning and the planned survivor would not hold that key
- **THEN** applying the item returns `StalePlan`, leaves the holder active, and the sweep continues to the next eligible item

### Requirement: Automatic duplicate handling preserves keyed decisions
When exactly one duplicate carries a key, automatic duplicate handling SHALL keep the keyed member regardless of input order, unless another protection would require retiring it. It SHALL skip pairs with different keys or conflicting survivor requirements. Unkeyed pairs SHALL retain the existing survivor policy.

#### Scenario: A single keyed duplicate survives
- **WHEN** automatic duplicate handling encounters one keyed and one unkeyed member in either order and both are otherwise eligible
- **THEN** the keyed member survives with its key and the unkeyed duplicate is retired

#### Scenario: Different decisions are not duplicates
- **WHEN** two otherwise identical memories hold different keys
- **THEN** automatic duplicate handling skips the pair and neither holder is retired

#### Scenario: Curation takes precedence over automatic retirement
- **WHEN** the keyed duplicate is not curated and the unkeyed duplicate must survive because it is human-curated
- **THEN** automatic duplicate handling leaves both memories active

### Requirement: Archiving releases the key
Archiving, forgetting or superseding a holder SHALL release its key so a later write can take it. Clearing the key through an update SHALL also release it. Restoring an exported memory as active when its key already has an active holder SHALL be rejected for that item with `choice_key_conflict`, and the rest of the restore SHALL proceed.

#### Scenario: Key is free after archive
- **WHEN** the holder of `test-runner` is archived and a client stores a new memory with that key
- **THEN** the write succeeds without a supersede

#### Scenario: Restore collides with a current holder
- **WHEN** an export containing an active memory keyed `test-runner` is restored into a namespace where another active memory holds that key
- **THEN** that item is reported as rejected with `choice_key_conflict` and the other items are restored

### Requirement: Listing choices
A client SHALL be able to list the choice keys in its namespace with each key's active holder, and to filter list and recall requests to a single key. The listing SHALL include only active holders unless archived history is requested, in which case it SHALL show the chain of superseded holders for the key in order.

#### Scenario: List shows one holder per key
- **WHEN** a client lists choices in a namespace with three keyed active memories
- **THEN** the response contains three entries, each with a key and its holder

#### Scenario: History shows the revision chain
- **WHEN** a client requests history for a key that has been superseded twice
- **THEN** the response lists the three holders from oldest to current

### Requirement: Listing conflicts between project and global choices
A client SHALL be able to list choice keys whose active holder in its project namespace and active holder in the global namespace have different content. Each entry SHALL show both holders. Keys held in only one of the two namespaces, and keys whose holders have identical content, SHALL NOT be listed. The listing SHALL NOT expose memories from other project namespaces.

#### Scenario: Diverging holders are listed
- **WHEN** the global holder of `id-format` says ULID and the project holder says UUIDv7
- **THEN** the conflict listing contains `id-format` with both memories

#### Scenario: Agreement is not a conflict
- **WHEN** the project and global holders of a key have identical content
- **THEN** the key does not appear in the conflict listing

#### Scenario: Other projects stay isolated
- **WHEN** another project namespace holds a different answer for the same key
- **THEN** the conflict listing for this project does not include or mention that memory
