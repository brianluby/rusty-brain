# Spec Delta

## Purpose

Ties a memory to the exact content of the files it describes, so the memory is flagged for review when those files change and stays trusted when they do not, regardless of unrelated commits.

## ADDED Requirements

### Requirement: File anchors can carry a content hash
A file anchor SHALL accept an optional content hash: the SHA-256 of the anchored file's bytes at capture time. A file anchor with a line range SHALL also accept an optional hash of the text in that range. Anchors without a hash SHALL remain valid and behave as they do today. The system SHALL reject a hash on a commit or symbol anchor.

#### Scenario: Hashed file anchor is stored and returned
- **WHEN** a client stores a memory with a file anchor for `src/db.rs` that includes a content hash
- **THEN** reading the memory returns the anchor with the same path and hash

#### Scenario: Unhashed anchor still accepted
- **WHEN** a client stores a memory with a file anchor that has no hash
- **THEN** the memory is stored and the anchor is reported as unhashed

#### Scenario: Hash on a non-file anchor is rejected
- **WHEN** a client stores a memory with a commit anchor that includes a content hash
- **THEN** the write is rejected with a validation error and nothing is stored

### Requirement: Clients hash anchors at capture
The capture hooks and the CLI SHALL compute the content hash for each file anchor they attach when the file is readable inside the project and no larger than 5 MB. When hashing is not possible, the anchor SHALL be stored unhashed and the capture SHALL still succeed. The daemon SHALL NOT read project files to compute or check a hash.

#### Scenario: Session summary anchors are hashed
- **WHEN** a session that edited `src/db.rs` ends and the hook stores its summary
- **THEN** the summary's file anchor for `src/db.rs` carries the hash of that file's content at session end

#### Scenario: Oversized file is anchored without a hash
- **WHEN** a capture anchors a 20 MB file
- **THEN** the anchor is stored unhashed and the capture succeeds

#### Scenario: Old daemon does not receive hashes
- **WHEN** a client is connected to a daemon that does not advertise the anchor-hash capability
- **THEN** the client sends the anchor without a hash and the write succeeds

### Requirement: Clients verify hashed anchors and report observations
A client SHALL be able to verify the hashed file anchors of its namespace against the working tree and report one observation per anchor: `unchanged`, `changed` or `missing`, with the current content hash and the HEAD commit and worktree cleanliness at verification time. A ranged anchor SHALL be reported `unchanged` when the file hash matches or the anchored range text still appears verbatim in the file.

#### Scenario: Edited file is reported changed
- **WHEN** an anchored file's content differs from the stored hash and the anchor has no line range
- **THEN** verification reports the anchor as `changed` with the new hash

#### Scenario: Range text survives an edit elsewhere in the file
- **WHEN** a ranged anchor's file was edited but the anchored text still appears verbatim
- **THEN** verification reports the anchor as `unchanged`

#### Scenario: Deleted file is reported missing
- **WHEN** an anchored file no longer exists
- **THEN** verification reports the anchor as `missing`

### Requirement: Injected memories are verified at the moment of injection
Before the hooks inject memories at session start or prompt submission, they SHALL verify the hashed file anchors of those memories only, within 100 ms including any request that fetches those anchors from the daemon, and SHALL label a memory as stale in the injected text when an anchor is `changed` or `missing`. The observations SHALL be reported to the daemon without delaying the injection. On overrun or error the injection SHALL be delivered using the daemon's existing staleness verdict.

#### Scenario: Changed file is labelled in the injection
- **WHEN** a memory about to be injected has a hashed anchor whose file changed since capture
- **THEN** the injected entry for that memory is labelled stale and a `changed` observation is reported

#### Scenario: Unchanged files add no label
- **WHEN** every hashed anchor of an injected memory is unchanged
- **THEN** the entry is injected without a stale label even if HEAD moved since capture

#### Scenario: Overrun falls back without blocking
- **WHEN** verification of the injected memories exceeds 100 ms
- **THEN** the injection is delivered on time with the daemon's staleness verdict and the hook reports success

### Requirement: A background pass verifies the whole namespace
At session start in a project namespace the hooks SHALL launch a verification of all hashed file anchors in the namespace as a separate process and return without waiting for it. The pass SHALL stop itself after 10 seconds, report whatever it verified, and SHALL NOT run concurrently with another pass for the same namespace. Its failure SHALL NOT affect the session.

#### Scenario: Session start is not delayed
- **WHEN** a session starts in a namespace with thousands of hashed anchors
- **THEN** the session-start hook returns without waiting for the background pass

#### Scenario: Drift found in the background reaches the review queue
- **WHEN** the background pass finds a changed anchor on a memory that was not injected
- **THEN** the review queue lists that memory under `anchor_changed`

#### Scenario: Pass stops at its limit
- **WHEN** the background pass is still running after 10 seconds
- **THEN** it reports the observations made so far and exits

#### Scenario: Overlapping passes are prevented
- **WHEN** a second session starts while a pass for the same namespace is running
- **THEN** no second pass is started

### Requirement: Repeated passes cover every hashed anchor
A verification pass SHALL take every hashed file anchor in the namespace as its work list, however many there are, and SHALL verify the anchors that have gone longest without verification first.

#### Scenario: Namespace larger than one listing page
- **WHEN** a pass runs in a namespace with more hashed anchors than the daemon returns in one reply
- **THEN** the pass verifies the anchors beyond the first reply as well

#### Scenario: Next pass continues after a pass that stopped early
- **WHEN** a pass stops at its limit having verified only some anchors, and another pass then runs
- **THEN** the second pass verifies the anchors the first did not reach before any the first verified

### Requirement: Staleness uses verified anchors when available
For a memory with at least one hashed file anchor, recall SHALL decide staleness from the anchor observations when every hashed anchor has an observation taken at the current HEAD with a clean worktree: stale if any is `changed` or `missing`, otherwise current. When such observations are not available, or the memory has no hashed anchor, the existing commit-anchor rule SHALL apply unchanged.

#### Scenario: Unrelated commit does not mark the memory stale
- **WHEN** HEAD has moved past a memory's commit anchor and all of its hashed file anchors are observed `unchanged` at the current HEAD
- **THEN** recall reports the memory as not stale

#### Scenario: Changed file marks the memory stale
- **WHEN** one of a memory's hashed file anchors is observed `changed` at the current HEAD
- **THEN** recall reports the memory as stale with the reason `anchor_changed`

#### Scenario: Outdated observation falls back to the commit rule
- **WHEN** a memory's only observations were taken at an earlier HEAD
- **THEN** recall decides staleness by the commit-anchor rule

### Requirement: Drifted anchors enter the review queue
The review queue SHALL list a memory under the reason `anchor_changed` when its latest observation for any hashed file anchor is `changed` or `missing`. The item SHALL name each drifted anchor and its observation. Batch review policies SHALL NOT resolve `anchor_changed` items automatically. The reason SHALL be returned only to clients that request extended review reasons.

#### Scenario: Changed anchor creates a review item
- **WHEN** a client reports a `changed` observation for a memory's anchor and then requests the review queue with extended reasons
- **THEN** the queue contains an `anchor_changed` item for that memory naming the anchor

#### Scenario: The review command shows drift items by default
- **WHEN** a user runs the review command with no extra options while an `anchor_changed` item exists
- **THEN** the item is shown

#### Scenario: Legacy client does not see the new reason
- **WHEN** a client requests the review queue without asking for extended reasons
- **THEN** the response contains no `anchor_changed` items

#### Scenario: Batch policy leaves drift items alone
- **WHEN** an auto-merge or auto-demote policy pass runs while `anchor_changed` items exist
- **THEN** those items remain in the queue unchanged

### Requirement: Policy review works on the legacy queue
A review request that names a batch policy SHALL list and act on the queue without extended reasons, even when the request asks for them, so that `anchor_changed` items never take the place of items the policy can act on and a policy preview lists exactly what the policy pass will consider.

#### Scenario: Policy preview omits drift items
- **WHEN** a client requests the review queue with extended reasons and names a policy while an `anchor_changed` item exists
- **THEN** the response contains no `anchor_changed` items

#### Scenario: Drift items do not crowd out policy work
- **WHEN** a policy pass runs with an item limit smaller than the number of `anchor_changed` items
- **THEN** the pass still acts on the items its policy covers

### Requirement: Keep on a drifted anchor is a reaffirmation
Resolving an `anchor_changed` item with `keep` SHALL require a fresh `unchanged` or `changed` observation for every drifted anchor and SHALL replace each stored hash with the observed one, recording who reaffirmed and when. The resolution SHALL be refused when an observation is absent or `missing`, leaving the item in the queue. Archive, demote, snooze and supersede SHALL remain available.

#### Scenario: Reaffirm re-stamps the hash
- **WHEN** a reviewer resolves an `anchor_changed` item with `keep` and supplies the current hash of the changed file
- **THEN** the anchor's stored hash becomes the supplied hash, the item leaves the queue, and recall no longer reports the memory as stale for that anchor

#### Scenario: Reaffirm at a known repository state is trusted at once
- **WHEN** a reviewer resolves an `anchor_changed` item with `keep` and the client supplies the repository state the file was read in
- **THEN** recall at that state reports the memory as not stale without waiting for a verification pass

#### Scenario: Keep without a fresh observation is refused
- **WHEN** a reviewer resolves an `anchor_changed` item with `keep` and supplies no observation
- **THEN** the resolution is refused with a `cannot_reaffirm` error and the memory is unchanged

#### Scenario: Keep on a missing file is refused
- **WHEN** a reviewer resolves with `keep` an item whose anchored file is missing
- **THEN** the resolution is refused and the response names archive, supersede and re-anchor as the available actions

#### Scenario: Later change flags the memory again
- **WHEN** a reaffirmed memory's anchored file changes again and a client reports it
- **THEN** a new `anchor_changed` item appears for that memory
