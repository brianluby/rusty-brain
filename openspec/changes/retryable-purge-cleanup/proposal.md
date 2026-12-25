# Proposal

## Why

A hard forget can commit a deletion yet report success while a reader pins old plaintext in the write-ahead log (WAL). Repeating the purge can delete a different batch, and deleting the original links and log entries can make surviving summaries look supported again.

## What Changes

- Recheck the retention policy where each archive or purge commits. Preserve per-item atomicity, committed counts, disappearance events and existing destructive-action gates.
- Inspect truncation after every executed hard sweep, including empty and partial runs, using scrub's checked checkpoint path. Expose physical cleanup separately from logical deletion in text and JSON; incomplete or unknown hard cleanup exits nonzero without disowning the deletion.
- Provide an admin-only `forget --retry-cleanup` that only retries the database checkpoint, even after restart, without selecting or deleting memories. Do not reinterpret an empty confirmation preview as execution.
- Preserve a content-free warning about a purged dependency until reviewed. Never infer a new successor or cascade-delete a surviving user memory. Ensure scrub drops obsolete vectors for changed embedding inputs immediately.
- Document what is removed, retained, retryable, or outside the guarantee, including pre-existing backups and independently authored copies. No claim of forensic erasure.

## Capabilities

### New Capabilities

- `retention-cleanup`: Logical retirement, verified WAL cleanup, safe retries and limits of deletion and scrub.

### Modified Capabilities

- `dependency-review`: A hard purge is a new one-hop retirement event that remains reviewable without the source, link or original history.

## Impact

`rb-store` adds a small dependency-event table and reuses the single writer and review sequence watermark. `rb-types`, `rb-proto`, `rb-daemon` and `rusty-brain` carry optional status and a distinct, non-destructive maintenance request. Namespace backup and recovery must include the new warning state. Existing recall/context markers reach consumers without ranking or tool changes. No new runtime dependency or scheduled destructive operation.