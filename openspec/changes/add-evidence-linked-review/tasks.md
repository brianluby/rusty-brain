# Tasks

## 1. Idempotent writes

- [x] 1.1 Add the request-id ledger migration (namespace, request id, memory id, argument digest, created time) and verify a fresh database builds from committed SQL in CI
- [x] 1.2 Add the optional `request_id` field to the remember request, its validation rule, and a daemon capability flag; verify an old-shape frame is byte-identical and `rb-contract-guard` snapshots pass after regeneration
- [x] 1.3 Write the ledger row in the same transaction as the memory, and return the original result marked as a replay on an identical repeat; verify with tests for plain replay, replayed supersede (archives once) and replay after archive
- [x] 1.4 Reject a reused id with different arguments as `request_id_reused` and leave a failed first attempt unrecorded; verify with tests for changed content, changed tags and retry-after-validation-failure
- [x] 1.5 Prune ledger rows older than 30 days in an existing maintenance job; verify a test with a fixed clock keeps a 10-day row, drops a 31-day row and leaves the memory readable
- [x] 1.6 Send a deterministic request id from the SessionEnd hook, treat `request_id_reused` as already captured, and add `--request-id` to the CLI; verify a double-run hook test stores one summary and a no-capability daemon receives no id
- [x] 1.7 Document request ids in the CLI reference and verify the documented command runs as written

## 2. Anchor hashes and verification

- [x] 2.1 Add anchor hash columns (file hash, range hash) and an anchor-observation table (status, current hash, head commit, clean flag, observed time); verify the fresh-database CI build and that existing anchors load as unhashed
- [x] 2.2 Add optional hash fields to the anchor type with validation that rejects a hash on commit and symbol anchors, plus a capability flag; verify unit tests and unchanged wire bytes for a hash-less anchor
- [x] 2.3 Add a shared client-side hashing helper (SHA-256 of bytes, 5 MB cap, range-text hash) and use it in the SessionEnd auto-anchor path and CLI `--file` capture; verify tests for a hashed capture, an oversized file stored unhashed and no hash sent to a daemon without the capability
- [x] 2.4 Implement the client verification pass with the verbatim-range check and the observation-report request; verify tests for changed, range-text-survives, and missing
- [x] 2.5 Add `rusty-brain anchors verify` with a 10-second self-limit, longest-unverified-first ordering over a paged work list and a per-namespace lock; verify tests for partial reporting at the limit and for a second pass refusing to start
- [x] 2.7 Verify the anchors of memories about to be injected in the session-start and prompt-submission hooks, label stale entries in the injected text, and report observations without awaiting the reply; verify tests for a labelled changed file, no label on unchanged files, and on-time fallback when verification overruns
- [ ] 2.8 Spawn the detached background pass from the session-start hook; verify the hook returns without waiting and that drift on a non-injected memory reaches the review queue
- [x] 2.9 Time injection-point verification on this repository with a realistic injection set and verify the 100 ms cap holds at the 95th percentile, or record the measured value and update the cap
- [x] 2.6 Document anchor hashing and `anchors verify` and verify the documented commands run as written

## 3. Drift staleness and review

- [ ] 3.1 Extend staleness evaluation to use observations taken at the current HEAD with a clean worktree and fall back to the commit rule otherwise, with a staleness reason on recall results; verify tests for unrelated-commit-not-stale, changed-file-stale and outdated-observation-fallback
- [ ] 3.2 Add the `anchor_changed` review reason, the extended-reasons request flag, and the new queue priority order; verify a legacy request returns no new reasons and batch policies leave drift items untouched
- [ ] 3.3 Extend `keep` to carry observations, re-stamp hashes and record the reviewer in one transaction, and refuse with `cannot_reaffirm` when an observation is absent or missing; verify tests for re-stamp, refusal without observation, refusal on a missing file and re-flag after a later change
- [ ] 3.4 Render `anchor_changed` items and the reaffirm flow in `rusty-brain review`, requesting extended reasons by default, with the CLI computing the fresh observation; verify with a CLI test against a temp repo that the new reason appears without any flag
- [ ] 3.5 Run the golden and held-out recall replays and verify recall@5 and MRR are unchanged from the committed baseline

## 4. Dependency review

- [ ] 4.1 Add the `derived_from` link type with a `memory_links` table-rebuild migration that checks row counts; verify the fresh-database CI build and a migration test over a populated database
- [ ] 4.2 Exclude `derived_from` from graph-proximity ranking and from the similarity linker; verify a ranking-invariance test that adds `derived_from` links and compares ranked results
- [ ] 4.3 Derive `dependency_changed` items in the review sweep from extends, implements and derived_from links against supersede, archive and wrong-feedback events newer than the dependent's last review; verify tests for each trigger, for helpful and stale feedback not triggering, for references links not counting and for archived dependents being skipped
- [ ] 4.4 Enforce one hop per trigger; verify a three-memory chain test where only the direct dependent is flagged until it is itself archived
- [ ] 4.5 Implement keep, archive, demote and snooze for the new reason and reject merge; verify keep clears the item for that event and a later event on another dependency re-flags
- [ ] 4.6 Mark memories with an unresolved dependency review in recall and context output without changing rank; verify a marker test, a rank-unchanged test and that the default MCP tool token-accounting test still passes
- [ ] 4.7 Document dependency review and the `derived_from` link type and verify the documented commands run as written

## 5. Session read set

- [ ] 5.1 Record injected memory ids in session scratch from the session-start and prompt-submission hooks, ids and channel only, deduplicated; verify tests for injection recording, repeat surfacing recorded once and no content on disk
- [ ] 5.2 Record ids from rusty-brain recall, get and context tool results in the post-tool-use hook when the harness supplies them; verify with a recorded Claude Code fixture and a harness fixture that supplies no results
- [ ] 5.3 Link the SessionEnd summary to the read set with `derived_from`, capped at 50 with recalled-first ordering, skipping unlinkable members; verify tests for the link set, the cap, an archived member and a session with no summary
- [ ] 5.4 Make recording and linking fail open and carry the read set through a degraded write and its retry; verify tests for unwritable scratch, link failure after a stored summary, and retry using the original read set
- [ ] 5.5 Document read-set tracking, including that only ids are kept, and verify the documentation matches the scratch file format in a test

## 6. Choice keys

- [ ] 6.1 Add the nullable `choice_key` column and a partial unique index over namespace and key for active rows; verify the fresh-database CI build and that existing rows load with no key
- [ ] 6.2 Add the optional key to remember and update with normalization, validation and a capability flag, and return it from get, list, recall and context; verify normalization, rejection and wire-compatibility tests
- [ ] 6.3 Map a uniqueness violation to `choice_key_conflict` naming the holder for remember, update and restore; verify tests for a second holder, the same key in two namespaces, an update collision and a per-item restore rejection
- [ ] 6.4 Make keyed supersede a single transaction with key inheritance while keeping the existing two-step path for unkeyed memories and the curated-supersede guard; verify tests for key transfer, inheritance, the curated guard and an injected mid-supersede failure leaving one active holder
- [ ] 6.5 Release the key on archive, forget and key-clearing update, and fail namespace rename closed when it would merge two holders; verify tests for each path
- [ ] 6.6 Add `rusty-brain choices` with key filtering and history, and `--choice-key` on remember; verify CLI tests for listing and for a twice-superseded revision chain
- [ ] 6.7 Add `rusty-brain choices --conflicts` using one project-bound and one global-bound connection; verify tests for diverging holders listed, identical holders omitted and no memory from another project namespace appearing
- [ ] 6.8 Document choice keys and conflict listing and verify the documented commands run as written

## 7. Integration checks

- [ ] 7.1 Run an end-to-end scenario on a temp repo: capture a session, edit an anchored file, verify, reaffirm, supersede a memory the summary derived from, and confirm the summary is flagged; verify the scripted scenario passes in CI
- [ ] 7.2 Run the full workspace test suite, clippy and fmt, plus the golden and held-out replays, and verify all pass with no ranking change
- [ ] 7.3 Connect a pre-change client to the new daemon and a new client to a pre-change daemon and verify remember, recall and review work in both directions

## Workflow follow-up

- Measure `anchor_changed` items per week on the dogfood store after release and tighten the verbatim-range check if the volume is high.
- Archive the change after implementation is reviewed and merged.
