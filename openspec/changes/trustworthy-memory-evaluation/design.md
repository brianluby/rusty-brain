# Design

## Context

`b5a63ac` is the comparison revision. The measured offline `coding-memory` replay passed 4/6. `unanswered-deployment-region` returned the `/ready` note at 0.455442 without abstention; `controlled-two-hop-incident` missed its last fact. A score above 0.22 is not fixed by restoring the daemon default. This is not evidence about generated answers. The earlier `docs/eval/2026-10-13-coding-memory-baseline.md` and its JSON document the same failure classes, not a fresh measurement of every other test.

`crates/rb-eval/src/coding_memory.rs` composes notes into an in-memory SQLite backend with a fixed clock, authored links and injected history. `run_replay` uses strict recorded input lookup; `run_with` also supports nonsemantic instrument checks. These paths do not execute hook writes, select a daemon configuration, authorize a restore or perform automatic duplicate mutations. `crates/rb-hooks/tests/integration.rs` drives a real binary but its stocked replies are mocked. `crates/rusty-brain/tests/evidence_lifecycle.rs` already joins the real binaries, Git fixture, temporary HOME, socket and store.

## Goals / Non-Goals

**Goals:** Catch loss of evidence and qualification at the first boundary where it is observable. Run inexpensive checks as each change lands; require all seven owners' evidence on the integrated revision. Keep result interpretation reproducible without human or model grading of prose.

**Non-goals:** No new test framework, CI service, scorecard arm, paid or live agents, recording, semantic model installation, ranking change, two-hop implementation or tuning. No claims about answer correctness, generalization from six cases, automatic decision extraction, cross-clone identity, or post-deletion forensic erasure.

## Decisions

### 1. Extend existing Rust checks rather than create an aggregate evaluator

A single new Rust runner would need to own process startup, checkpoints, Git and fault injection already tested elsewhere. A report-only checklist would miss regressions in the ignored recorded replay. Instead make replay a normal Rust integration test and use the existing product tests as independent required gates. Maintain a short owner-to-test index in `docs/eval/` with exact invocations and outcomes; no subprocess orchestrator, shadow database, duplicate scenario implementations or pass-by-average.

Hindsight's `../hindsight/hindsight-system-evals/evals/coding_agents/test_coding_agents.py` (lines 87–180, 199–211 and 246–282) pairs a prior decision with a later conflicting request, checks the plugin was offered, moves to fresh state and grades both a trap and positive criteria against reply and diff. Adopt the fresh consumer, precondition and two-sided oracle, not the credential-dependent skip, live Claude sessions or model verdict. A search count is not evidence delivered. Use a new session in the *same* project namespace; a new clone would additionally test identity resolution outside M1.

### 2. Keep the raw evidence format and gate on named cases

Use `CodingReport → CaseReport → QueryReport` and `assert_exact_ids` in `crates/rb-eval/src/assertion_precision.rs`. Preserve ranked observations, raw candidates, unrounded scores, channels, expected/observed/missing/extra/duplicate/forbidden IDs, reason, history flags and per-query failures. Bind the reviewed inputs by the two SHA-256 values in the October baseline and require model `all-MiniLM-L6-v2`, dimension 384. Keep the existing six-case fixture, seven queries and 19 recorded inputs immutable; do not modify the recording to repair a miss.

Replace the ignored replay test's blanket forbidden-ID assertion and negative two-hop pin with an explicit partition. Check exact case identities, categories, query counts and expected surfaces, not just `len == 6` or `passed_cases >= 4`. Require a completed observation for each case, including diagnostics. Distinguish **instrument validity** (mandatory for all) from **quality** (mandatory only for required rows). Missing inputs, degraded calls, graph leakage or inconsistent channel/topology evidence invalidate the run. Leave `record_coding_memory_local_vectors` opt-in. Keep deterministic topology tests for instrument correctness; replace any expectation that a miss must persist with a conditional check that a missing target cannot receive credit.

IDs below abbreviate `12470000-0000-4000-8000-` plus twelve decimal digits. Compare full IDs at runtime, unordered but exactly once. All active positives require no abstention, correct contested set (empty unless stated), and no extra hits. Assert on recorded **observations** as well as the verdict: e.g. direct availability requires each ID in keyword or vector candidates and at least one corresponding direct hit flag, not just two rows in output.

| Case | M1 quality | Exact oracle |
|---|---|---|
| `indexed-decision-and-incident` | required | `{2,3}` bounded queue and motivating outage, both direct, not multihop |
| `controlled-one-hop-incident` | required | `{4,5}`; 4 keyword seed, 5 absent from direct candidates, distance one, returned graph-only |
| `current-and-prior-decision` | required | active `{10}` forbids 9; history `{9,10}`, current `{10}`, archived `{9}`, no truncation |
| `near-identical-conflicting-instructions` | required | `{11,12}` both contested, 13 forbidden |
| `unanswered-deployment-region` | diagnostic | `{}` plus explicit reason; 1 forbidden. Report false injection even when the required gate is green |
| `controlled-two-hop-incident` | diagnostic | `{6,7,8}`; 6 keyword seed, 8 only at distance two and absent directly. Missing 8 is failure, not expected success |

Retain `src/bin/coding-memory.rs` schema 1: exit 0 means report produced, 2 means execution error. Keep its full raw JSON, with case names mapped to the table in the acceptance record. The required replay **test** is the gate; no new CLI switch. Keep fixture integrity checks and add the observed contested IDs as an additive query field in `src/coding_memory.rs` alongside the expected set. Check both against the fixture independently of the verdict, along with direct attribution and incompatible abstention/positive result. Do not derive a diagnostic success from the absence of exceptions. A genuine future improvement may pass without changing an oracle.

`crates/rb-eval/fixtures/assertion_precision.json` uses the same decimal convention with prefix `12180000-0000-4000-8000-`. Preserve schema 2, binary exit 0/1/2 for required pass/fail/error and required `{supersede-chain: 7, five-slot-budget: 8–12, namespace-selection: 19}`. Retain the separately scored environment `{1}` not 2, unknown `{}` and sequential auth `{23}` then storage `{24}` without 25–27. These are exact-set diagnostics, not reason-bearing daemon abstention tests. Replace the test pinning `all_cases_passed == false` with recomputation from observed query results. Changing the required roster would also affect `scripts/scorecard-controls.py` and `scripts/memory-scorecard.sh` and would impose M2 relevance work on M1. Leave both untouched.

Keep the thresholds and fixture manifest `semantic_gate.json` unchanged. Count degraded query outcomes in the existing runner and require zero alongside zero substitutions in `tests/semantic_gate.rs`; a missing embedding can otherwise look like a successful lexical result. Report only aggregate counts for the holdout: 205 memories, 72 golden queries, 20 aggregate-only holdout; existing recall@5, MRR, nDCG, dedup, channel and fallback gates apply independently. Never inspect individual holdout results to select cases. Compare before/after on identical inputs and budgets, not against Hindsight percentages. Track case outcomes and false/stale evidence per query; do not pool synthetic, real-vector or delivery denominators. Timing is observational, not an accuracy threshold.

### 3. Allocate lifecycle proof once, at its owner

For each row retain the named owner's actual passing Rust test selectors on the same revision, including negative paths. A missing target, ignored test, zero-match filter or earlier revision is not proof. The following specifies evidence to collect, not seven new test implementations in `rb-eval`.

| Owner | Required checks and existing anchors |
|---|---|
| 0.1 `consistent-memory-backups` | CLI + store: compare an independently seeded set of >1,000 IDs spanning the wire limit against one committed generation; test interrupted publication, rejected zero retention, private output and no pruning of foreign/last good files. `crates/rusty-brain/tests/end_to_end.rs` portable round trips alone are insufficient. |
| 0.2 `transactional-memory-recovery` | Reuse that owner's large round trip and conflict/rollback tests. Compare per-ID timestamps, confidence, trust, curation, origin, restrictions, anchors/hashes, keys, links, lineage, review state, receipts and active visibility, not just counts. Empty, compatible populated, identical retry, mixed conflict, corruption and legacy import stay distinct. |
| 0.3 `daemon-abstention-defaults` | Require startup through actual config/config-less paths, socket and enabled HTTP (`crates/rb-daemon/tests/{daemon_e2e,http_e2e}.rs` plus CLI startup). Use a candidate above the independent admission floor but below the calibrated top-result threshold, plus an answerable control, omitted vs explicit positive vs disabled vs invalid. Prove the candidate reappears when disabled; outage is degraded, not correct silence. |
| 0.4 `safe-automatic-duplicates` | Require writer and transaction race tests, not the authored conflict case. Include distinct scopes, curated or contradictory pairs, both orientations, protected support and a safe control. Preserve `crates/rb-store/src/store/{review,core,choice_key_tests}.rs` protections: `pair_has_pending_evidence` checks either member even if snoozed or hidden. Include final survivor receipt replay. |
| 0.5 `retryable-purge-cleanup` | Store and wire probes distinguish archive, logical purge, index/derived visibility and physical completion. Block checkpoint with a held reader, observe pending state, restart and retry without resurrection. Do not infer erasure from a zero-hit query. |
| 0.6 `trustworthy-session-capture` | Adapter/normalizer and real hook tests cover Claude Code and OMP generated/inherited noise, host lookalikes, redaction, interrupted and repeated folds, stable final ID, changed-fold predecessor, no empty replacement and validated read links. Keep `crates/rb-eval/tests/session_replay.rs` sanitation separate from host behavior. Add only the fresh delivery leg below. |
| 0.7 `consistent-recall-audits` | Require a controlled write between read phases and a stable control at the reporting boundary. Compare IDs and generation/fingerprint to the observed state or require explicit non-reproducibility. A second post-hoc read of the latest corpus cannot certify an earlier result. |

### 4. Extend one real hook journey

Extend `session_summary_reaffirms_file_then_flags_superseded_source` in `crates/rusty-brain/tests/evidence_lifecycle.rs`. Keep its actual MCP-shaped read event, tracked `invoice.rs` write, `DerivedFrom` assertion, changed-anchor review, deliberate keep and explicit supersession. Before the relevant edit, verify that an unrelated tracked edit leaves the anchored file valid and produces no review for that ID. Use `--evidence-confirmed` on the synthetic replacement and retain its ID from CLI JSON. Verify independent expected classes at storage and delivery: `human_confirmed` for this explicit CLI fixture and `agent_attested` for the hook summary. Parameterize the existing hook closure with session ID and return its parsed reply. Send `UserPromptSubmit` from a fresh session without prior delivery state, querying invoice totals and `invoice.rs` without supplying the answer. Use the existing isolated process environment, no production socket, cache or credentials.

Check `/hookSpecificOutput/additionalContext`, not stdout success. Parse rendered memory lines by full leading handle using `crates/rb-tokens/src/context.rs`'s preview contract. Expect exactly the new decision and summary, once each, within the existing budget, after the untrusted-data frame. Match the new decimal rule, the summary's file evidence, expected origin/trust on each line, `[dependency-review]` on the summary only, no stale marker after reaffirmation, no prior handle or obsolete directive. Resolve IDs from the seeded CLI records, not from the prompt. No brittle whole-render snapshot. This tests an actual amendment and qualification; the owner tests check noise, OMP links, dispute markers and budget edges independently.

## Risks / Trade-offs

- **Silent false green** → Compare exact rosters and named queries, preserve failures separately from execution status, require positive controls. A scenario that did not execute cannot show absence.
- **Timing, generated IDs and scores drift** → Fixed clock for replay, correlate real generated IDs to receipts, synchronize on readiness/transactions rather than sleeps; compare verdicts and flags, not decimal score equality or wall-clock durations.
- **Fixture overfitting or leakage** → Frozen inputs and isolated synthetic repositories only. Record revision, input digests, command, per-case evidence, error and limits. No user transcript, database dump, live credential or per-query holdout report.

## Migration Plan

Land the offline checks first and record the two known diagnostic misses without changing labels. Add the delivery assertion with capture, then collect each owner's focused checks as it lands and repeat the required set on the integrated revision. Publish the interpretation alongside existing `docs/eval/` guidance without rewriting historical results. No persisted data, CLI or protocol migration. Reverting the test/document changes restores the prior manual workflow, not a passing M1 certification; preserve the last measured report and list any unverified rows.
