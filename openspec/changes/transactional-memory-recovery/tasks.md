# Tasks

## 1. Portable boundary

- [x] 1.1 Extend `rusty-brain` v1 fixture and binary tests first: malformed UTF-8, limit plus sentinel for stdin and files, count mismatch, forged namespace, unknown version and damaged recovery input must produce no partial writes.
- [x] 1.2 Implement strict preflight and explicit per-item restriction handling. Verify HTTP channel and legacy source quarantine, historical null-origin vs explicit false, reduced confidence, lower trust, curated, archived, contested, pending-review and superseded rows after restart, including older envelopes without review coverage. Preserve valid cross-namespace portable import, key-conflict continuation and existing dedup tests.
- [x] 1.3 Update portable CLI help and README. Run documented v1 preview and import on a disposable store and verify rejected, duplicate and imported counts without claiming full recovery.

## 2. Recovery preflight and admission

- [x] 2.1 Build fresh and populated target fixtures using the `consistent-memory-backups` reader. Cover source 019 and every supported migration prefix including blank-stamped vectors and inert tombstoned review keys. Verify invalid scope, duplicate keys, malformed references, broken manifest, unsafe file, model/layout mismatch and corrupt snapshots are refused before target mutation.
- [x] 2.2 Add `restore --recovery FILE` and dry run before autostart. Verify dry run leaves a missing target absent and an existing target unchanged, rejects incompatible options, and does not load a model or call a provider.
- [x] 2.3 Share the existing database maintenance admission path with recovery. Verify a live daemon, alias and racing restoration cannot bypass exclusion; document the operator stop/restart and trusted-file boundary in README and threat model.

## 3. Atomic installation

- [x] 3.1 Implement staged logical identity comparison and transactional conflict revalidation. Test unrelated populated targets, matching subsets, differing IDs, occupied choices, changed restrictions, tombstones, changed links, target-only disputes and pending events, receipt collisions and a writer changing state after preview. Assert all-or-nothing outcomes.
- [x] 3.2 Restore typed rows, both link strengths and origins, successor chains, hashes, observations, feedback, translated event order and review cutoffs, purge evidence and request receipts. Verify same-second pre-link events, snoozes, pending reviews, expiry, namespaced purge markers and renamed history without resurrecting deleted sources or leaking change events into an old namespace.
- [x] 3.3 Rebuild FTS and compatible vectors, preserving absent vectors. Verify keyword and vector retrieval, eligibility, foreign-key integrity, unchanged target site and monotonic event positions after restart, without embedding calls.
- [x] 3.4 Inject a late failure, interrupt a subprocess before commit, reopen, retry and repeat. Verify no partial effects, duplicate links, new receipts, changed confidence or repeated recovery event on a no-op.
- [x] 3.5 Run a real backup→different database→restart CLI/daemon drill with over 1,000 rows, an oversized record, restricted rows and history while a synchronized writer changes the source during backup. Verify one committed source cut end-to-end. Compare exact detail, history, choices, contested status, recall/context including MCP visibility, review and retry outcomes. Record observed counts, resource use and limitations in the milestone report and check documented recovery commands.
