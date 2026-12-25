# Decision-grade capture rubric (W3.1)

- **Status:** Active (Phase 3, W3.1 capture inversion)
- **Date:** 2026-06-13
- **Gate clause (§6):** "≥80% of a 50-memory sample per release passes a written
  rubric, human-graded."

## What W3.1 changed

PostToolUse now writes **zero** memories — it appends a redacted observation
(file touched / command run / failure) to a per-session scratch file. **One**
summary memory is written per session at **SessionEnd** (folding the scratch +
transcript + working-tree diff); PreCompact writes at most one decision
snapshot. So the corpus this rubric grades is dominated by *session summaries*
and *decision snapshots*, not per-event noise.

## The bar

A captured memory is **decision-grade** iff a future session, reading only that
memory, could **act on it** — it states a **decision**, a **constraint**, or an
**outcome**, scoped enough to be actionable. It is *not* decision-grade if it is
a bare, contextless event log ("ran a command", "edited a file") that tells a
future session nothing it could not re-derive faster by looking at the repo.

## Grading procedure (per release)

1. Sample **50** memories from a dogfood corpus produced under W3.1 capture
   (prefer `origin_source = hook`, tags `session-summary` / `pre-compact`).
   Sample across sessions, not all from one.
2. Grade each **pass/fail** against the checklist below. One grader; record the
   grader and date alongside the score.
3. **Pass the gate** iff ≥ 40 / 50 (80%) are decision-grade. Record the number,
   the failure taxonomy (below), and a one-line note per failed item.

## Pass checklist (a memory passes if it satisfies ≥1)

- **States a decision:** "Chose cosine distance over L2 because thresholds
  recalibrate in distance units." / "Going with porter over unicode61."
- **States a constraint:** "Namespace is not an auth boundary." / "The engine
  rejects content updates — supersede instead."
- **States an outcome a future session would act on:** "Re-embed pass left 142
  rows stale; rerun until changed == 0." / "cargo test green after the WAL fix;
  the flaky `idle_*` test was a timeout, now injectable."
- **A scoped session summary** whose *Goal* + *Decisions* sections give a future
  session a head start (the bare *Files touched* / *Commands run* sections alone
  do **not** earn a pass — they are supporting detail, not the decision).

## Failure taxonomy (record which on each fail)

- **F-noise** — pure event log, no decision/constraint/outcome (e.g. a summary
  whose only content is a files/commands list).
- **F-stale** — was actionable when written but is now contradicted by the repo
  (acceptable in moderation; flags where supersede/dedup should have fired).
- **F-vague** — gestures at a decision without the specifics to act on it
  ("changed the approach" with no *what* or *why*).
- **F-redaction-scar** — a redaction marker swallowed the actionable token
  (over-redaction); the decision is unrecoverable.

## Offline capture regression checks (separate from human grading)

The v1 replay uses the ownership fixture in `rb-hooks/tests/fixtures/claude_code`,
transcript and lookup tests, `scripts/tests/omp-extension.test.ts` and the real
SQLite callback fixture in `crates/rb-install/tests/omp_capture.ts`. The OMP
19.8.14 producer checks and unsupported surfaces are described in
[AGENTS.md](../AGENTS.md). These are deterministic controls, not live session
statistics, delivery receipts, model efficacy, or a 50-memory grade.

| Case | Baseline capture | Candidate capture |
| --- | --- | --- |
| Claude copied prefix + marked machine traffic (synthetic) | 9 false confirmations; 1/1 local correction | 0 false; 1/1 local correction and 1/1 human queue goal |
| Claude fork gap (synthetic) | 1 false; 1/1 local | 0 false; 1/1 local |
| Wrappers, recall and dispatch (synthetic) | 5 false; 2/2 genuine | 0 false; 2/2 genuine |
| Tool-result blocks (synthetic) | 2/5 observations | 5/5; 3 unique-call matches, 2 left unattributed |
| Structured lookup with nested decoy (synthetic) | 1/2 returned IDs correct | 1/1 correct |
| OMP cancellation, child, navigation and resume (synthetic transitions) | 8 extra turns across 5 boundaries | 0 extra; 7/7 owned occurrences |
| OMP first goal (synthetic) | assignment selected | 1/1 genuine, 1/1 recent; no hidden text |
| OMP successful lookup callbacks (producer shape, synthetic content) | get body missing; query forwarded | 3/3 intended blocks, 0 query arguments |
| OMP diagnostic, injected-only and assistant-only shutdown (synthetic; hook binary) | 3/3 unexpected summaries | 0/3 unexpected summaries |
| OpenCode idle ×3 (recorded command + synthetic changed command; hook binary) | 3 summaries for 2 observations | 2 summaries; second names first as predecessor |
| Unrelated dirty file + one reported mutation (disposable Git fixture) | 2 summaries | 1 summary, 1/1 reported anchor, no unrelated path |
| Lost checkpoint reply then end (synthetic transport failure) | different request IDs | same ID twice, 1 stored summary |
| Lost fact reply then end (synthetic transport failure) | 3 writes for one fact + summary | 2 writes, original fact receipt retained |
| Interrupted linking then changed top 50 (synthetic transport failure) | 3 summary requests | 2 requests; 50/50 selected edges on each distinct summary |

The separate `fact_retry_checkpoint_adoption_and_correction_have_exact_sqlite_history`
fixture drove six synthetic Claude callbacks through the hook binary and a
private SQLite daemon (171/263 transcript bytes, 301 ms for callbacks and
history checks in one local run). All six continued. Two unchanged pre-compaction
and two end calls produced one fact and one summary, including archived rows.
After correction and a replay omitting it, the four rows comprised two live
and two superseded, with the adopted fact pointing at the correction. No stale
proposal reappeared. This is not a recorded Claude session or a timing bound.

Candidate-only: the recorded Claude recall and get retain 3/3 expected ID
occurrences. The native callback replay (5,005 branch entries, isolated daemon,
2.61 s wall time on macOS arm64) retained both qualified facts, no clipped
initial statement, 3/3 selected returned IDs in order and 3/3 matching
`derived_from` edges; no decoy link, no duplicate summary including archived
rows after the unchanged shutdown. Superseding one source raised dependency
review. The fixture also exercises real failed correction and retirement
writes; separate bridge controls check hook failures and the 256 KiB JSONL
and 64 KiB per-entry limits. Missing producer traces are not treated as
passing evidence. There is no paired historical SQLite fault run here.

## Notes

- This is **self-grading against a known rubric**, which overfits; §13 requires
  Phase-3 scorecards to also carry external evidence (the W3.5 memory-value
  scorecard, fresh-eyes installs). Treat the 80% bar as necessary, not sufficient.
- The heuristic summary builder (`rb-hooks/src/capture.rs::build_session_summary`)
  leads with **Goal** and **Decisions**; the daemon enricher (heuristic by
  default, LLM when configured) refines the stored `summary` field from that
  content. When the LLM enricher is configured, re-grade — the bar is the same.
