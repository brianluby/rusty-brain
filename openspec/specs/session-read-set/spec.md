# session-read-set Specification

## Purpose

Records which memories a session was shown or looked up, and links the session's captured summary to them, so a summary can be reviewed when a memory it was built on is later retired or marked wrong.

## Requirements

### Requirement: Hooks record the session read set
Hooks SHALL record each memory admitted to a prepared startup or prompt injection and each validated returned memory ID from a successful Rusty Brain recall, get or context reported by the harness. Scratch SHALL retain up to 500 distinct IDs, channels and surfacing order, preferring recalled over injected and then most recent. It SHALL NOT retain memory content in the read set. Only links to a stored summary may persist in the store.

#### Scenario: Injected memory joins the read set
- **WHEN** the prompt-submission hook prepares an injection containing memories M1 and M2 but a fetched M3 does not fit
- **THEN** the session read set contains M1 and M2 marked as injected, not M3, without asserting host acknowledgement or causal use

#### Scenario: Recalled memory joins the read set
- **WHEN** the agent calls the recall tool and the harness reports a successful result containing M3
- **THEN** the session read set contains M3 marked as recalled

#### Scenario: Repeated surfacing is recorded once
- **WHEN** the same memory is injected on five prompts in one session
- **THEN** the read set contains that memory once

#### Scenario: No content is stored
- **WHEN** the read set is inspected on disk
- **THEN** it contains only memory IDs, channels and surfacing order

#### Scenario: OMP and Claude result parity
- **WHEN** the installed OMP bridge or Claude hook receives supported successful recall, get and context results containing actual memory IDs, unrelated nested IDs and quoted ID-shaped prose
- **THEN** only the returned record IDs are recorded, in return order, normalized and unique per response
- **AND** explicit recall of a previously injected ID upgrades it to recalled and subsequent injection does not downgrade it

#### Scenario: No guessed reads
- **WHEN** only arguments, shell text, a similar tool name, an error at any supported wrapper level, a null get, abstention, a malformed or truncated result, or unsupported output is available
- **THEN** no read is inferred from requested IDs, call IDs, links, anchors, metadata, record bodies or partial rows
- **AND** neither a successful unrelated tool's body nor a lookup's answer text is persisted by the capture hook

### Requirement: Session summaries link to their read set
When a session end, checkpoint or pre-compaction fold stores a summary, the hook SHALL select the first 50 read-set members or all members if fewer, ranking recalled before injected and most recent first within each channel. It SHALL attempt a `derived_from` link to each selected member, skipping archived or otherwise ineligible targets without selecting replacements. The read set SHALL NOT change the summary's content.

#### Scenario: Summary is linked to what the session read
- **WHEN** a session ends with three eligible read-set members M1, M2 and M3, its summary S is stored, and the daemon remains available throughout linking
- **THEN** S has `derived_from` links to M1, M2 and M3

#### Scenario: Cap is applied
- **WHEN** a session's read set has 80 members and linking completes without a timeout or transport failure
- **THEN** the summary has one `derived_from` link per eligible member among the first 50 in priority order: 50 links if all qualify, fewer if any are skipped
- **AND** if at most 50 members were recalled, every eligible recalled member is linked

#### Scenario: Unlinkable members are skipped
- **WHEN** a read-set member was archived before the session ended
- **THEN** the summary is stored without a link to that member and the capture succeeds

#### Scenario: Session with no summary stores no links
- **WHEN** a session genuinely ends with nothing to fold into a summary and no new reads after the fold snapshot
- **THEN** no memory and no links are stored and the read set is discarded

#### Scenario: A repeated projection does not hide link work
- **WHEN** a checkpoint's links were incomplete and the same substantive projection returns with the same selected targets
- **THEN** the next fold attempts the bounded links against the acknowledged summary without creating a duplicate summary or duplicate edges
- **AND** changed selected membership in a subsequent substantive fold is not skipped as an unchanged projection

#### Scenario: Selection changes after partial commit
- **WHEN** some links were committed before an interruption and the top 50 reads change before a retry of the same summary request
- **THEN** only the original selection may be linked to the first ID, and the new selection belongs to a superseding fold without accumulating more than 50 targets on either summary

### Requirement: Read-set tracking never blocks the session
Read-set recording and linking SHALL fail open. A failure to record a read, to read the scratch state, or to create a link SHALL NOT fail the hook, delay the agent beyond the hook's existing time budget, or prevent the summary from being stored.

#### Scenario: Unwritable scratch does not break injection
- **WHEN** the scratch state cannot be written during prompt submission
- **THEN** the injection is delivered as usual and the hook reports success

#### Scenario: Link failure keeps the summary
- **WHEN** storing the summary succeeds and creating its links fails
- **THEN** the summary remains stored and the hook reports a degraded but successful capture

### Requirement: Read set is discarded after session end
A successful session end, including reuse of an acknowledged projection, SHALL discard reads included in the fold snapshot and retain reads recorded after that snapshot. Checkpoints and pre-compaction folds SHALL retain the read set for later summaries. When summary delivery is degraded or the fold cannot distinguish missing evidence from an empty session, the read set SHALL be preserved with retryable scratch.

#### Scenario: Read set is cleared after a clean capture
- **WHEN** a session ends and its summary and links are stored with no concurrent new reads
- **THEN** no read-set data for that session remains on disk

#### Scenario: Read set survives a degraded write
- **WHEN** the summary write fails and the scratch is preserved
- **THEN** a later retry stores the summary with links to the original read set

#### Scenario: Unavailable is not empty
- **WHEN** an unavailable branch leaves no usable fold, followed by a retry with attributable work
- **THEN** the first boundary discards no pending reads and the retry selects them with the ordinary caps

#### Scenario: Concurrent surfacing during unchanged end
- **WHEN** an end reuses a checkpoint's stored projection and a read arrives after the fold snapshot
- **THEN** the new read survives, even if it refreshes an already selected ID
