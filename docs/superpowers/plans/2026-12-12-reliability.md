# Reliability Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix four reproduced reliability issues without changing ranking or workflows.

**Architecture:** Three parallel isolated worktrees. Keep lock and read-set logic in Scratch, response sizing in the daemon, and tracked-file eligibility in rb-config.

**Tech Stack:** Rust, Tokio, serde_json, Git.

**Spec:** `docs/superpowers/specs/2026-12-12-reliability-design.md`

## Global Constraints

No new dependencies. Preserve 500 reads, 50 links and 1 MiB frames. No CI changes. Each worker checks callers and runs regression tests before and after each change.

## Review Focus

- Stalled lock owner: no unlocked overwrite or indefinite wait (A).
- Full read set: new recall outranks injection; all-recalled set resists injection (A).
- Byte cutoff: pages make progress without gaps (B).
- Filtered lookup: partial results never treated as complete (B).
- Ignored target changes while tracked link remains unchanged (C).

### A. Scratch — crates/rb-hooks/src/scratch.rs

- [ ] Hold the lock through an update. Assert it returns before an independent watchdog releases the lock and leaves scratch unchanged. Run `cargo test -p rb-hooks scratch` and verify failure.
- [ ] Bound acquisition via `File::try_lock` with short retries. Skip failed updates. Rerun scratch tests including overlapping writers.
- [ ] Fill 500 slots, add a recall, assert `data.link_targets()[0] == new_id`; verify failure. Cover full recalled, repeated and injected entries.
- [ ] Replace the least preferred entry only when outranked. Run `cargo test -p rb-hooks` and Clippy, then commit.

### B. Anchor pagination — crates/rb-daemon/src/server.rs and daemon tests

- [ ] Exercise 5,000 ranged anchors via the bounded codec; assert each response fits and concatenated pages match the ordered source exactly. Check filtered overflow and single oversized entry errors. Run `cargo test -p rb-daemon hashed_anchor` and verify failure.
- [ ] Reuse `history_frame_fits` to choose a fitting prefix for unfiltered requests. Return an explicit error for an unfit first entry or oversized filtered lookup, never silent truncation. Confirm callers handle errors and continue unfiltered pages by returned length.
- [ ] Run daemon and anchor client tests and Clippy, then commit.

### C. Snapshot eligibility — crates/rb-config/src/anchor_verify.rs

- [ ] Commit a symlink to an ignored target in a disposable repo. Assert `!tracked.contains("link")` and regular tracked files remain eligible. Run `cargo test -p rb-config anchor_verify` and verify failure.
- [ ] Exclude symlinks in shared `tracked_files` using Git index mode. Confirm both verification and reaffirmation use it. Preserve unknown-state fallback, hashing and missing-file reporting.
- [ ] Run rb-config and CLI anchor tests and Clippy, then commit.

### Integration

- [ ] Review each diff against its regression test; integrate into `fix/reliability-hardening` only.
- [ ] Run `cargo test --workspace --locked`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo run -p rb-contract-guard -- check` and `cargo test -p rb-eval --test semantic_gate production_embedding_linear_gate_passes_goldens_and_untouched_holdout -- --nocapture`. Compare to the baseline. No push or merge to main.
