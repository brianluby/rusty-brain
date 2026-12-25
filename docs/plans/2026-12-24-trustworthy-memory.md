# Milestone 1 — Trustworthy memory

**State: implemented and checked in the isolated worktree; not committed, archived or released.** Work from `b5a63ac` in the isolated `trustworthy-memory` worktree. The original checkout at `2395274` had a pending evidence-review change, edited README/roadmap and untracked research plans. Do not transplant those edits, merge, commit, publish or run against production data. Reference: read-only Hindsight `fc7ea87f3`. `openspec list --json` at the chosen base had no active changes; five main specs cover anchor drift, choice keys, dependency review, idempotent writes and session read sets. `docs/ARCHITECTURE.md`, `docs/THREAT_MODEL.md` and `docs/AGENTS.md` define the safety boundaries. No separate ADR tree was found.

**Objective:** recover original evidence without promoting it, reject unsafe automatic changes, capture only attributable activity, and never label a mixed retrieval as reproducible. No new ranking, embedding provider, graph expansion, agent framework, generative synthesis or remote evaluation. The nonconflicting recovery rule was selected by the operator: insert absent state, reuse identical state, abort the entire snapshot on conflict. Do not replace a populated store.

## Traceability

Paths in the implementation column are relative to `crates/`; `API` means Hindsight `hindsight-api-slim/hindsight_api`, `Agents` means `hindsight-integrations/coding-agents/src`, `Eval` means `hindsight-system-evals`. The gap column describes the baseline revision, not today's code. Each linked change has a proposal, design, specifications and checked tasks. Test selectors are in the [evaluation guide](../eval/assertion-precision.md). Measurements and remaining limits follow below.

| Request / OpenSpec | Baseline implementation and gap | Reference lesson | Implementation and affected surfaces | Acceptance and evidence | Status |
|---|---|---|---|---|---|
| [0.1 Backup](../../openspec/changes/consistent-memory-backups/design.md) | `rusty-brain/src/export.rs:23-109,236-315`, `rb-daemon/src/server.rs:32,2349`: warning at 100k is unreachable at 1k; rotation shares a directory. | API `admin/cli.py:379-445`: stream in one repeatable read, inventory sections; avoid multi-point transfer. | `rb-store` read-only scoped cut; CLI complete portable exports, private validated recovery JSON, scoped publication/rotation. Ordinary list and wire unchanged. | Real SQLite + CLI: 1,501 IDs, oversized row, late filter, concurrent replacement, interruption, zero retention, independent stores/namespaces. | Passed focused controls |
| [0.2 Recovery](../../openspec/changes/transactional-memory-recovery/design.md) | `rusty-brain/src/export.rs:324-391`, `import.rs:433-539`: fresh writes lose authority, time, relationships, history and some restrictions. | API `admin/cli.py:450-514`, `engine/transfer/importer.py`: preflight and transaction, not truncate-and-skip or regenerated IDs. | Trusted explicit offline restore under `rb-daemon` admission, `rb-store` transaction; preserve v1 interchange separately. Verify CLI, daemon, MCP views after restart. | Empty, populated, repeat, corruption, conflicts, rollback, same-second history, replay expiry and quarantine. | Passed focused controls |
| [0.3 Abstention](../../openspec/changes/daemon-abstention-defaults/design.md) | `rb-config/src/lib.rs:589`, `rusty-brain/src/serve.rs:119`, `rb-daemon/src/server.rs:1186`, `http.rs:401`, `rb-engine/src/engine.rs:165,272`: omitted override disables the calibrated gate. | API `engine/memories/pg/recall.py:99-104`: distinguish absent and zero; don't copy score scales. | Preserve engine default on both transports. No retuning `rb-search`, no new knobs. | Real config → daemon → UDS, HTTP and client results: missing, zero, positive, invalid, strong/weak, degraded and RRF. | Passed UDS, HTTP and binary controls |
| [0.4 Duplicates](../../openspec/changes/safe-automatic-duplicates/design.md) | `rb-store/src/store/core.rs:405-448` checks exact fields; `review.rs:1040-1125` checks pending evidence and similarity but not equivalent content or a live contradiction. | API `engine/consolidation/consolidator.py:717-771`: revalidate sources after preparing work. | Reuse transactional guards across hook, job and policy paths; protect lineage, authored links, decisions, provenance and pending review. | Policy/daemon/store: overlapping or snoozed contradiction, late change, curated row, chain tip, safe control; assert unchanged history and events on refusal. | Passed writer, policy and replay controls |
| [0.5 Deletion](../../openspec/changes/retryable-purge-cleanup/design.md) | `rb-store/src/store/retention.rs:359-367` discards the checkpoint outcome and skips zero-change retry; `scrub.rs:155` reads it. Purge removes dependency edges. | API `engine/retain/fact_storage.py` and `engine/memories/pg/writes.py`: invalidate before deleting evidence, not surviving authored records. | Share checked WAL handling, expose committed vs incomplete cleanup through daemon/protocol/CLI, preserve content-free review evidence. | Pinned reader, release and retry, partial failure, no second deletion, surviving dependent and index checks. No physical media erasure claim. | Passed focused controls |
| [0.6 Capture](../../openspec/changes/trustworthy-session-capture/design.md) | `rb-hooks/src/transcript.rs:222-278` assumes role, `capture.rs:1565-1610` admits incomplete-only folds, `rb-install/assets/omp-extension.ts:384` drops successful lookup output. | Agents `core/transcript.ts:130-189`, `transcript-util.ts`, `retain-cursor.ts`: ownership, remove injections, skip unchanged projections. Pi is not proof of OMP's schema. | Normalize in adapters and shared fold before admission, preserve bounded scratch and UUID-only read set. Cover `rb-agents`, `rb-hooks`, `rb-install`, actual MCP shapes. | Sanitized Claude/OMP fixtures plus genuine human control, ambiguous origins, failed calls, repeated checkpoints, lost response, bounded prompt and `derived_from` links. | Passed focused controls |
| [0.7 Audit](../../openspec/changes/consistent-recall-audits/design.md) | `rb-engine/src/engine.rs:1067-1106` reads once before contested annotation. `rb-store/src/store/stats.rs:284` uses oplog; vector refresh and observations can change without it. | API `engine/audit.py`: request logging is not a coherent snapshot. Do not log bodies. | Bracket all ranked reads with a store-wide retrieval revision including shared FTS changes. Omit optional audit on uncertainty. Context remains namespace-scoped. Surface via existing daemon, protocol, MCP and eval paths. | Deterministic writer barriers, stable/changed/failed annotation, no duplicate embedding or access bumps. Compare generations only within the same operation, store lineage, revision scheme and namespace. | Passed focused controls |
| [Evaluation](../../openspec/changes/trustworthy-memory-evaluation/design.md) | `rb-eval/src/coding_memory.rs`, `tests/semantic_gate.rs` and exact-ID fixtures already exist. A successfully generated report is not a passing quality gate. | Eval `evals/coding_agents/test_coding_agents.py`: later-session tasks with positive criteria and explicit traps. Avoid judge-only outcomes or treating missing logs as success. | Extend `rb-eval` and native surface tests. Use disposable fixtures and stable IDs, keep recorded and deterministic vectors separate. | Baseline below; require supported cases, retain genuine misses separately. No model task-success claim. | Required controls passed; five diagnostics remain misses |

## Reproducible baseline

From the isolated worktree, use a private temporary output directory. No live provider, paid judge, external data or production store is required.

```sh
out=$(mktemp -d)
cargo run --offline --locked -q -p rb-eval --bin coding-memory -- --output "$out/coding.json"
cargo run --offline --locked -q -p rb-eval --bin assertion-precision > "$out/precision.json"
cargo test --offline --locked -q -p rb-eval --test assertion_precision --test semantic_safety --test coding_memory --test semantic_gate -- --nocapture
```

The recorded MiniLM development replay returned the same exact-ID assertions, reasons and failures on `2395274` and `b5a63ac`. Fixture SHA-256 `42320615cbd5f781d0a7ffb531526b88813c89332a143928890414d910c7de80`, recorded vectors `489511cb2abf0a3ee9d8107a805efb86209340b765be6e7ea40fedebc2f73e79`. **4/6 cases passed**: direct multi-fact, controlled one-hop, current/prior history and contested instructions. Unanswered deployment region returned forbidden `12470000-0000-4000-8000-000000000001` at 0.455442 with no abstention. Two-hop missed `12470000-0000-4000-8000-000000000008`. Neither warrants tuning the holdout, lowering an assertion or expanding scope. Restoring the 0.22 default is not a remedy for an above-threshold false positive.

On `b5a63ac`, 18 tests passed, 0 failed, 2 ignored (manual replay and scheduled fusion diagnostic). The frozen Linear gate ran with 205 memories, zero query fallbacks and zero external provider requests. Single debug run, offline recorded vectors; timings are descriptive, not daemon, model startup, hook or production performance. Holdout is aggregate-only.

| Set | Queries | Recall@5 | MRR | nDCG | Dedup precision | p50 µs | p99 µs |
|---|---:|---:|---:|---:|---:|---:|---:|
| Golden | 72 | 0.962963 | 0.983796 | 0.953734 | 0.947222 | 2093 | 2216 |
| Holdout | 20 | 0.975000 | 0.950000 | 0.949753 | 0.970000 | 2145 | 2418 |

The separate `assertion-precision` run used the nonsemantic 32-dimensional deterministic provider (fixture `daf37ec3ca9aa76c350ed313655cc310add3ef54ef316e795ffd0e9343fe61e6`). **3/3 required cases passed; 3/6 overall.** Environment selection returned one extra ID, unknown payroll policy returned one unrelated ID, and topic drift returned four and three extra IDs in its two queries. The synthetic result is an instrument baseline, not evidence about production semantics.

Four additional baseline controls each ran one test and passed (`cargo test --offline --locked -q -p <crate> --lib <selector>`). These narrow controls establish reusable behavior, **not** the proposed fixes:

- `rb-store`: `scrub_surfaces_busy_checkpoint_and_noop_retry_truncates_wal` and `hook_and_consolidation_preserve_pending_drift`. These do not test hard purge retries or the review policy's contradictory-pair path.
- `rb-engine`: `recall_abstains_when_the_only_candidate_is_a_weak_match` and `recall_outcome_carries_the_read_time_corpus_snapshot`. Neither exercises actual daemon configuration or a write between channels.

Three existing capture and CLI controls also passed, one test each. The first uses the hooks binary target; `rb-hooks` has no library target. The second proves a redacted portable round trip in the **same** namespace, not full restoration into a fresh database. The third proves a real temporary-repository summary, reaffirmation and dependency flag, not fresh-session delivery.

```sh
cargo test --offline --locked -q -p rb-hooks --bin rusty-brain-hooks session_checkpoint_with_nothing_to_fold_does_not_clear_prior_id
cargo test --offline --locked -q -p rusty-brain --test end_to_end export_then_restore_round_trips_and_redacts -- --exact
cargo test --offline --locked -q -p rusty-brain --test evidence_lifecycle session_summary_reaffirms_file_then_flags_superseded_source -- --exact
```

## Design review decisions

- Independent builder checks identified replay, rotation and warning-loss cases. Serialize each backup bucket before selecting its read view, distinguish database copies sharing a site ID, and reject target-only conflicts or unseen review events. A scoped tombstone validates historical references, never a live edge. Portable restore refuses known disputed or unrepresentable restrictions.
- Freeze selected dependency IDs before a pending fold. A changed set gets a new summary, not an unbounded union after replay. A curated predecessor blocks automatic correction; do not reissue it as independent policy. A purge warning must be resolved before manual merge.
- OMP 18.2.4/18.8.6 lifecycle evidence does not prove assignment ownership or native successful lookup callbacks. Require versioned sanitized traces or the real offline event producer on synthetic data. Unsupported cases block the relevant claim. No authenticated model runs are authorized.
- The existing gate counts substitutions, not every degraded response. Track both during implementation. Require observed disputed IDs and distinct stored/rendered trust classes. The large restart drill must use the actual snapshot captured under concurrent writes.

## Integrated evidence — uncommitted changes on b5a63ac

Use the exact focused commands in [assertion-precision](../eval/assertion-precision.md) and the two report commands above. Different selector groups overlap; their totals are not a count of unique tests. No required control was skipped. These are measurements on local fixtures, not a live-agent benchmark or a direct Hindsight comparison.

| Boundary | Observed result |
|---|---|
| Export and rotation | Pre-change CLI returned 1,000/1,501 and accepted retention zero, pruning two files. Candidate returned 1,501/1,501 exact IDs, including a 1,100,000-byte body. The filtered oldest match survived. Write, validation, sync, collision, pruning and overlapping publisher tests passed. Listing still found recovery artifacts with the database removed. |
| Recovery | Pinned reader captured 1,502 records including history before a second connection committed another record. A subsequent backup captured 1,503. Fresh recovery, repeat, preview, corrupt input, conflict and process-interruption checks passed. The reopened store retained the request receipt and both contested IDs. After restart, CLI review showed the pair, choices and history retained the original IDs and MCP context and recall excluded the retired and restricted records. A second recovery through a hard-link alias was refused while the first held admission. Recovery rejects skipped inserts and source-only review acknowledgements on shared records. A separate portable CLI drill imported one eligible v1 item as a duplicate and recovered one new v2 item to a fresh store. |
| Storage cost | A debug run of the 1,503-row backup took 179.67 ms, produced 1,655,084 bytes and did not grow the 4,190,072-byte source WAL. `/usr/bin/time -l` on the complete isolated drill reported 2.04 s and 76,644,352 bytes maximum RSS, not backup-only RSS. Rotation and verification need extra disk for staging. |
| Abstention | Weak admissions before/after: 3/3 → 0/3 transport paths, 6/6 → 0/6 omitted binary configurations; 3/3 strong controls kept. No restricted leakage. Degraded empty results now report `degraded_backend`. N=8 cold bind plus connection p50/p95 µs: 9027/9703 → 8734/8997. N=27 warm per route: UDS 347/445 → 337/474, HTTP recall 438/554 → 451/616, HTTP ops 427/515 → 442/584. Single synthetic runs, not performance guarantees. |
| Duplicate safety | Before fixes the policy admitted two pairs rather than one and merged unequal confidence; cross-session and chain-tip examples collapsed. The eligible control retained survivor/receipt identity. Injected failure in unkeyed suppression now rolls back the write. Late changes, contradictory orientations, protected references, curation and snoozed evidence stayed protected. |
| Purge | Reader-pinned drill committed one deletion but exited 1, 739/767 frames checkpointed, canary in WAL only. Two cleanup-only retries after restart exited 0 with 0/0 frames, same oplog position and untouched next candidate. Recovery preserved the warning, not the source. Scrub, Unicode-tag and stale resolution controls passed. This does not prove physical erasure. |
| Capture | 187 hook unit and 10 integration controls, 31 agent units, four cross-adapter cases, three installation cases, 27 Bun cases and real SQLite callback replay passed. [Fixture comparison](../eval/2026-06-13-decision-grade-capture-rubric.md) separates synthetic and recorded observations. OMP 19.8.14 offline producer evidence is not proof of human identity or delivery. Unknown attribution, shell-indirect reads and unmarked delegation remain unsupported. |
| Auditing | 32/32 stable reads certified; 0/7 forced races, 0/2 exhausted revisions and 0/6 missing-singleton responses certified. The paired audit probe rose from 0.824/1.003 to 0.941/1.396 ms p50/p95; see the evaluation guide for scope. Busy optional probes no longer inherit a five-second wait. |

Final targeted storage checks: 39 store cases, five migration and two re-embedding guard cases, 13 export/publication cases, seven database admission checks and 15 CLI/integration cases passed. This includes an intervening WAL commit between overlapping publishers, backwards clock, legacy-file isolation, a short writer and rejection of an unknown table sharing the vector prefix. Write, sync and prune failpoints simulate operation failures, not a physical power loss. `cargo fmt --all -- --check`, scoped Clippy with `-D warnings`, and `rb-contract-guard check` passed. Cargo separately warned about the existing unused `rb-daemon` and `rb-mcp` entries in `rb-eval`.

### Final focused acceptance after review — 2026-12-25

Uncommitted worktree based on `b5a63ac`, same frozen inputs and commands as
[the evaluation guide](../eval/assertion-precision.md). All seven product
boundaries passed. The final selections ran 520 Rust product checks including
the audit probe, 37 Rust evaluation checks and 30 Bun extension tests. The
separate native callback replay used a disposable daemon, real hook processes
and SQLite. It covered a first tree checkpoint, repeated delivery and a
rewind, plus exclusion of inherited decisions on a divergent path. The host
events were synthetic, not an authenticated OMP session.

- Partial link delivery now persists unresolved IDs rather than replaying a
  settled prefix. Interrupted and changed-selection cases passed.
- With sqlite-vec 0.1.9, 20 zero vectors consumed all 20 candidate slots and
  hid a valid twin before the fix. The mixed-vector lookup and review cases
  now pass. Undefined distances can require a slower exact scan.
- The purge subscriber test queued seed notifications deliberately and matched
  the archive notification against durable replay. The stable audit probe
  verified 32/32 reads.
- Both seven-query development reports matched the original IDs, verdicts,
  reasons and failure sets. Required cases passed 4/4 and 3/3 respectively;
  the two and three diagnostic misses below remain. Golden and holdout
  aggregates were unchanged with zero substitutions or degraded queries.
  Three optional tests were ignored; no required checks were skipped.

### Retrieval regression and release limits

The integrated offline evaluation ran 35 integration tests plus two instrument tests; three optional diagnostics were ignored. The frozen semantic gate also ran separately. Golden and aggregate holdout recall, MRR, nDCG, returned IDs and evidence verdicts were unchanged. Golden p50/p99 was 2461/2861 µs and holdout 2457/2872 µs in the integrated debug run; no substitutions or degraded queries. Concurrent builds and test work make these timings descriptive only.

Recorded replay passed 4/4 supported cases and 0/2 diagnostics. Exact-ID precision passed 3/3 required cases and 0/3 diagnostics. Comparing every case to the baseline with the same hashes showed no change to IDs, reason codes or failure sets (one list changed order only). No threshold tuning, generated-answer grading, live model inference, or production database checks were performed. Do not represent those diagnostic failures as fixed.

Migration 020 protects authored links, 021 retains content-free purge review evidence, 022 tracks the target-local retrieval revision. Contract v5 remains additive with 83 tracked wire items and 22 migrations. Restart daemon and agents together, reinstall the OMP extension and use matching CLI/daemon versions before relying on cleanup receipts. No later milestone, archive, commit or publication is authorized by this document.
