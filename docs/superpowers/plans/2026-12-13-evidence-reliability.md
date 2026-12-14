# Evidence reliability implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix evidence loss, unstable replay receipts and missed deadlines before the OpenSpec archive.

**Architecture:** Preserve a single SQLite writer and the existing request ledger. Keep hook state local and bound verification at the client. Use the renderer for admission, not a second token estimator.

**Tech Stack:** Rust, SQLite, Tokio, existing test harnesses.

**Spec:** `docs/superpowers/specs/2026-12-13-evidence-reliability-design.md` and `openspec/changes/add-evidence-linked-review/`.

## Global constraints

No new dependencies, migrations, wire changes, paid evaluations, CI changes or ranking changes. Preserve namespace isolation, curation, quarantine, choice-key safeguards, contract v5, 1 MiB frames, 500 reads, 50 links, 64 MiB range scan and default MCP schemas. Work only on the reliability branch, not the archive or Armorer worktree. For each regression, run the named command before editing production code, verify the expected assertion fails, then rerun it after the fix. Commit each green task by path.

## Review focus

- A merge becomes unsafe after preview; skip only that pair (1).
- A concurrent hook retry observes an intermediate memory ID (2).
- A resumed fold collides twice and still has unsaved observations (3).
- The next listing page or report stalls after useful work (4).
- An entry omitted by the renderer consumes verification time or leaks into a report (5).

### Task 1: Preserve outstanding evidence during automatic review

**Files:** `crates/rb-store/src/store/{core,review}.rs`, `crates/rb-daemon/tests/daemon_e2e.rs`. Keep `review_merge`'s explicit/automatic distinction.

- [ ] Add `automatic_merge_preserves_evidence` cases for changed/missing anchors and unresolved dependencies on either member, including snooze, safe neighbors and post-preview drift. Assert the unsafe pair is absent from policy preview, a raced apply returns `Err(Error::StalePlan(_))`, originals remain active and the next safe pair merges. Run `cargo test --locked -p rb-store -p rb-daemon automatic_merge_preserves_evidence`.
- [ ] Reuse the namespace-scoped evidence predicates in automatic pair selection before scan and KNN limits, and recheck inside `review_merge` before mutations. Do not rely on which items were listed. Retain explicit review semantics and key guards. Rerun the regressions and `cargo test --locked -p rb-store -p rb-daemon review`. Commit.

### Task 2: Publish only the final keyed hook survivor

**Files:** `crates/rb-store/src/store/{core,requests}.rs`, `crates/rb-daemon/src/{server,store_handle}.rs`, `crates/rb-daemon/tests/daemon_e2e.rs`, `crates/rb-engine/src/engine.rs`, `crates/rb-types/src/request.rs`. Reuse Task 1's duplicate eligibility where applicable; do not change generic supersession.

- [ ] Add `keyed_hook_survivor` tests with a protected older hook duplicate, identical concurrent requests and a forced ledger insert failure. Assert `first_id == replay_id`, the ID is the survivor, only one first-use response, no replay writes or events, and failure rolls back retirement, ledger and oplog together. Check changed arguments name the survivor. Run `cargo test --locked -p rb-store -p rb-daemon keyed_hook_survivor`.
- [ ] For request-ID hook writes, select and apply eligible duplicates inside `insert_memory_keyed`'s existing immediate transaction before inserting the final ledger ID. Extract the duplicate transaction body rather than nesting transactions. Preserve eligibility, threshold 0.97 and limit 8. Pass the actual first-use survivor through the internal `KeyedWrite` outcome, publish committed changes in sequence order and avoid generating links on a retired insert. Remove the now-redundant post-commit correction and its callers. Leave unkeyed hooks on their existing path. Rerun regressions, `cargo test --locked -p rb-daemon -p rb-store -p rb-engine request` and `cargo test --locked -p rb-daemon -p rb-store duplicate`. Commit.

### Task 3: Preserve fold identity and disclose failed links

**Files:** `crates/rb-hooks/src/{capture,scratch,dispatch}.rs`, `docs/AGENTS.md`. Consume the original ID returned by `RequestIdReused`; no wire additions.

- [ ] Add `second_fold_collision_keeps_latest_predecessor`: lose two changed-fold replies, check the next request supersedes the second ID and retains the buffer. Add `aged_fold_identity_survives_pruning` using file times at 25 hours and beyond 30 days; assert a fresh ID, correct predecessor, no stale payload, and eventual expiry. Extend `link_failure_keeps_the_stored_summary_and_settles_the_fold` to verify an observable count-only diagnostic. Run `cargo test --locked -p rb-hooks`.
- [ ] Retain the latest known predecessor when retries run out, still guarding against late settlement. Under the scratch lock, compact aged settled state to generation and predecessor only, keeping its original expiration basis; do not prolong reads, commands, facts or delivery data, overwrite concurrent updates or mark old context current. Use the ledger retention constant. Report incomplete linking without content, IDs or a failed capture. Rerun the hook suite including existing unknown-predecessor and aged-resume cases. Commit.

### Task 4: Bound the complete anchor pass and guarantee useful partial work

**Files:** `crates/rusty-brain/src/{anchors,run}.rs`, `crates/rusty-brain/tests/end_to_end.rs`; use existing `rb-config` Git helpers and `rb-proto` client.

- [ ] Add `verification_deadline` regressions with short explicit limits and a controlled daemon: page one available, page two stalled; slow report; and multiple pages under normal latency. Assert nonzero recorded progress when the first page and report are serviceable, `partial` when interrupted, no gaps or repeats on a complete pass, and no five-second grace. Extend the missing-file refusal assertion to require archive, supersede and re-anchor. Run `cargo test --locked -p rusty-brain verification_deadline` and `cargo test --locked -p rusty-brain drift_is_observed_fresh`.
- [ ] Use one absolute deadline. Reserve time for comparisons and reporting; use a separate same-namespace connection for listing if timing out an in-flight page, never report on a partially read stream. Preserve order by finishing prefix collection before reporting. Clamp Git probes and report batches to remaining time. On timeout keep the lock until blocking work ceases; never claim unverified state. Include explicit re-anchor guidance. Rerun the regressions and `cargo test --locked -p rusty-brain anchor`. Commit.

### Task 5: Restrict injection checks and bound sends

**Files:** `crates/rb-hooks/src/{capture,drift}.rs`, `crates/rb-tokens/src/context.rs`, `crates/rb-agents/src/daemon.rs`. Preserve normal message budgets and fingerprints.

- [ ] Add `injection_admission` tests for constraints-only context, token overflow, abstention, suppressed previews and a stale label at the budget boundary. Assert excluded IDs are not fetched or reported. Add a stalled observation write to the existing timeout tests; assert successful delivery within the verification budget plus test scheduler tolerance, not the ordinary socket timeout. Run `cargo test --locked -p rb-hooks -p rb-agents injection_admission`.
- [ ] Use the actual renderer's admission decisions in `session_start_checked` and `prepare_prompt`, including correction text. Reconcile changed labels without admitting unchecked entries or suppressing currentness corrections. Bound fetch, comparison and best-effort send by the same 100 ms deadline. Discard a timed-out connection. Rerun the regressions and `cargo test --locked -p rb-hooks -p rb-agents -p rb-tokens`. Commit.

### Task 6: Reconcile docs, verify and review

- [ ] In `openspec/changes/add-evidence-linked-review/design.md` remove the contradictory D12 retry guidance. Align the anchor and read-set deltas with documented bounds, changed-only re-stamping and checkpoint lifecycle. Keep all Choice Keys requirements and scenarios intact. Run `openspec validate --all --strict` and compare the choice-keys delta to `origin/main` byte for byte.
- [ ] Run `cargo fmt --all -- --check`, `cargo test --workspace --locked`, `cargo clippy --workspace --locked --all-targets --all-features -- -D warnings`, `cargo run --locked -p rb-contract-guard -- check`, and `cargo test --locked -p rb-eval --test semantic_gate production_embedding_linear_gate_passes_goldens_and_untouched_holdout -- --nocapture`. Require no failures, contract 5/83/19, golden recall@5/MRR 0.962963/0.983796, held-out 0.975000/0.950000 and zero retrieval fallbacks.
- [ ] Review the committed branch independently and run `coderabbit review --committed --base main --fresh --agent`. Validate findings including outside-diff, fix real regressions test-first and rerun affected gates. Prepare the reliability PR without merging. Reverify the archive separately on the corrected base; do not promote unresolved discrepancies.
