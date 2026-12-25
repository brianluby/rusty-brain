# session-read-set Specification

## Purpose

Records which memories a session was shown or looked up, and links the session's captured summary to them, so a summary can be reviewed when a memory it was built on is later retired or marked wrong.

## Requirements

### Requirement: Hooks record the session read set
Hooks SHALL record each memory injected at session start or prompt submission and each result of rusty-brain recall, get or context reported by the harness. Local scratch SHALL retain up to 500 distinct ids, channels and surfacing order, preferring recalled over injected and then most recent. It SHALL NOT retain memory content in the read set. Only links to a stored summary may persist in the store.

#### Scenario: Injected memory joins the read set
- **WHEN** the prompt-submission hook injects memories M1 and M2
- **THEN** the session read set contains M1 and M2 marked as injected

#### Scenario: Recalled memory joins the read set
- **WHEN** the agent calls the recall tool and the harness reports a result containing M3
- **THEN** the session read set contains M3 marked as recalled

#### Scenario: Repeated surfacing is recorded once
- **WHEN** the same memory is injected on five prompts in one session
- **THEN** the read set contains that memory once

#### Scenario: No content is stored
- **WHEN** the read set is inspected on disk
- **THEN** it contains only memory ids, channels and surfacing order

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
- **WHEN** a session ends with nothing to fold into a summary and no new reads after the fold snapshot
- **THEN** no memory and no links are stored and the read set is discarded

### Requirement: Read-set tracking never blocks the session
Read-set recording and linking SHALL fail open. A failure to record a read, to read the scratch state, or to create a link SHALL NOT fail the hook, delay the agent beyond the hook's existing time budget, or prevent the summary from being stored.

#### Scenario: Unwritable scratch does not break injection
- **WHEN** the scratch state cannot be written during prompt submission
- **THEN** the injection is delivered as usual and the hook reports success

#### Scenario: Link failure keeps the summary
- **WHEN** storing the summary succeeds and creating its links fails
- **THEN** the summary remains stored and the hook reports a degraded but successful capture

### Requirement: Read set is discarded after session end
A successful session end SHALL discard reads included in the fold snapshot and retain reads recorded after that snapshot. Checkpoints and pre-compaction folds SHALL retain the read set for later summaries. When the summary write is degraded and the scratch is preserved for retry, the read set SHALL be preserved with it and used by the retry.

#### Scenario: Read set is cleared after a clean capture
- **WHEN** a session ends and its summary and links are stored with no concurrent new reads
- **THEN** no read-set data for that session remains on disk

#### Scenario: Read set survives a degraded write
- **WHEN** the summary write fails and the scratch is preserved
- **THEN** a later retry stores the summary with links to the original read set
