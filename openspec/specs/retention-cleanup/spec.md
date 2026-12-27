# retention-cleanup Specification

## Purpose

Makes it possible to tell a committed deletion from completed write-ahead log cleanup and retry only the unfinished cleanup.

## Requirements

### Requirement: Retention remains bounded and authorized
Retention SHALL default to read-only preview. Execution SHALL require an enabled policy. Hard execution additionally requires an explicit maximum age, an authorized admin peer and CLI confirmation or `--yes`. Each item SHALL still satisfy namespace, mode, age, author and effective importance floors, curation, protected tags and active contradiction exclusions inside its transaction. A skipped candidate SHALL NOT be replaced from beyond the selected batch.

#### Scenario: Protection changes after selection
- **WHEN** a candidate is moved, curated, made contested, protected by tag or raised to the floor after planning but before its archive or purge
- **THEN** it is skipped unchanged and produces no retirement event; the originally selected eligible neighbors may still commit

#### Scenario: Non-destructive paths
- **WHEN** a user previews, declines confirmation, has an empty interactive confirmation preview, or lacks authority to purge
- **THEN** no purge or cleanup is started; an empty interactive preview identifies the separate cleanup command

#### Scenario: Soft retirement differs from purge
- **WHEN** scheduled retention or `forget --apply` retires an eligible memory
- **THEN** the record, historical text, links and audit history remain, the active vector is removed, and no purge marker or hard-cleanup claim is made

### Requirement: Atomic logical purge
A hard purge SHALL remove each victim's row, full-text search entry, vector, links in either direction, anchors and observations, feedback and original per-memory log in one transaction, clearing pointers to the victim without splicing history. It SHALL retain one content-free purge marker, preserve request replay semantics and record the direct dependency warnings. Failure SHALL roll back that item without disowning earlier commits.

#### Scenario: A source with surviving dependents is removed
- **WHEN** a source is purged with an archived predecessor, surviving dependent, keyed receipt and indexed content
- **THEN** no lookup, current or historical listing, search or receipt replay restores the source; its predecessor stays archived with no successor; the dependent remains and carries a review warning
- **AND** replay of the identical request in its retention window still returns the original ID without storing a new memory

#### Scenario: Failure in a later item
- **WHEN** the second of three purges fails during evidence capture, sidecar removal or marker insertion
- **THEN** only the first disappearance commits and is reported once with its own position in both live and replayed changes, the second is intact with no partial warning and the third is not processed

### Requirement: Cleanup status is independent of committed work
Every executed hard sweep SHALL attempt checked WAL truncation after all item and run writes, even with zero deletions or a partial failure. The result SHALL separate committed counts and item failures from checkpoint completion. Busy, failed, missing or indeterminate cleanup SHALL NOT be described as success. Text and JSON SHALL expose the risk and safe retry; CLI exit SHALL be nonzero on incomplete work.

#### Scenario: A reader pins plaintext
- **WHEN** a reader holds a pre-delete snapshot and a hard purge commits while truncation reports busy
- **THEN** the victim is gone for fresh readers, the operator sees the committed count, busy status, frame counts, possible residual plaintext and cleanup-only retry guidance, and the command exits nonzero

#### Scenario: An error follows committed work
- **WHEN** an item or run recording failed after earlier commits and checkpoint execution also fails
- **THEN** both failures and the committed counts are reported without retrying any mutation or exposing memory text

#### Scenario: No candidates or legacy reply
- **WHEN** an authorized, confirmed hard sweep has no candidates
- **THEN** it still reports its checkpoint result; a client receiving a hard result without checkpoint data from an older daemon reports unverified cleanup, not completion

### Requirement: Retry performs only cleanup
`forget --retry-cleanup` SHALL request only a database-wide checkpoint from the admin-gated writer. It SHALL work after restart without retention policy or a surviving record and SHALL NOT run a sweep, scrub, prune, acknowledge evidence, append lifecycle events or change a user record. Unsupported peers SHALL fail without fallback. Conflicting execution and preview flags SHALL be rejected.

#### Scenario: Another batch is eligible during retry
- **WHEN** the operator releases the pinned reader, restarts and retries cleanup while another record qualifies for forgetting
- **THEN** truncation can finish without touching any candidates or changing sweep counts, review state, event positions or the last-forget time, even on repeated retries

#### Scenario: Retry cannot clean up
- **WHEN** a reader still blocks cleanup, the peer is not admin, or the daemon does not know the operation
- **THEN** the client reports a nonzero result and never falls back to destructive execution

### Requirement: Redaction and erasure have explicit boundaries
Scrub SHALL redact detected secrets in content, summary, context, keywords and tags on active and archived records, remove active vectors for changed embedding inputs in the same transaction and retain re-embedding work. Scrub SHALL retry checked truncation even without edits. Help SHALL distinguish logical removal and WAL cleanup from sanitizing other fields, copies, snapshots, free pages or storage media.

#### Scenario: An old vector is still being computed
- **WHEN** scrub changes embedding input while a re-embedding worker holds the prior text
- **THEN** old search terms and the obsolete vector are unavailable to fresh reads, the stale result cannot reinstall the old vector, and a fresh re-embed can restore the active vector without reviving archived rows

#### Scenario: Previously backed-up data
- **WHEN** a purge or scrub succeeds and the WAL is truncated
- **THEN** the result makes no promise of removing earlier backups, independent copies or all residual bytes, and operator guidance explains how older recovery artifacts can still contain the original text
