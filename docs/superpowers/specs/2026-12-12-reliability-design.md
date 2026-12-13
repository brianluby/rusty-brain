# Reliability fixes

## Approaches
Option A: three isolated workers for four reproduced issues. Keep both scratch changes together because they share a file. Unlike option B, this leaves CI credentials, evaluation workflows and feature work alone.

## Behavior
- Keep serialized scratch writes. Use a short bounded `try_lock` retry; skip a write rather than block the hook or write unlocked. At 500 distinct reads retain the strongest entries (recalled first, then most recent); link at most 50 as before.
- Keep the 1 MiB wire limit. Bound serialized hashed-anchor pages by bytes, not just count. Continue from the number actually returned. Never present incomplete filtered results as complete. Fail explicitly if no entry fits. Reuse existing frame checks and keep the wire shape if possible.
- Treat tracked symlinks as unbound observations for both verification and reaffirmation. Keep in-root hashing and drift reporting; don't use Git status to guarantee target contents.

## Acceptance
Regression tests must fail before fixes and pass afterwards, including contention, capacity, multi-page retrieval and ignored symlink targets. Retain existing concurrency and repository-bound behavior for ordinary files. No new dependencies or changes to ranking. Check the integrated workspace, contract and frozen replay before delivery.
