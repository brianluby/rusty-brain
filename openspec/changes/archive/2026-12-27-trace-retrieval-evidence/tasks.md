# Tasks

## 1. Freeze the baseline before changing behavior

- [x] 1.1 Run the three offline commands in [design.md](design.md); verify the three development hashes, all six cases and seven phases per suite, 4/4 and 3/3 required passes, and independent semantic floors. Save raw development verdicts and aggregate-only semantic results separately.
- [x] 1.2 In `rb-eval`, write failing tests for absent, duplicated and degraded phases, substitutions and false-empty answers. Verify each invalidates evidence even if the process exits successfully; explicit fault controls must still prove their expected errors.
- [x] 1.3 Define the versioned trace and fixture allowlist. Test held-out, unknown and user-source requests fail before collection; verify no user text, foreign IDs, vector contents or holdout rows reach output, including error output.

- [x] 1.4 Share strategy selection and verify executed identity in both development runners and aggregate semantic replay. Reject unavailable arms, silent fallback and missing execution evidence; keep holdout rows sealed.

## 2. Observe real decisions

- [x] 2.1 Add failing `rb-engine` and `rb-search` tests distinguishing a zero-contribution hit, missing candidate, filtered candidate, failed floor, exhausted slot and top-gated result. Verify only the last case reports a set withheld by that bar.
- [x] 2.2 Observe existing recall and score paths directly with an allocation-free disabled path. Confirm the replay distinguishes the depth-two probe from the actual one-hop request, and reports the adjusted floor, bar, credit, modifiers and terminal disposition where applicable. Reconcile each numeric reconstruction in the design against a measured stage or document the discrepancy.
- [x] 2.3 Wire opt-in side reports into the two development runners. Compare fresh traced/untraced runs for all fourteen phases: identical applicable IDs, order, scores, warnings, reasons, snapshot availability, provider/backend calls and credit counts. Document and execute the invocation in `docs/eval/assertion-precision.md`.

## 3. Distinguish return from preparation

- [x] 3.1 Write `rb-tokens` preparation tests for overlapping stable/dynamic IDs, an oversized entry followed by one that fits, and evidence beyond the visible preview. Verify the prepared set, order, omission reason, warning survival and total charge including framing (at most 600 tokens).
- [x] 3.2 Run actual preparation for eligible development cases. Report retrieval IDs separately from prepared IDs and fact visibility. Correct the projection description in `rb-eval/src/assertion_precision.rs` and verify the report does not infer delivery or host use from recall alone.
- [x] 3.2a Capture final hook preparation separately from renderer admission. Test stable suppression, anchor drift correction priority and abstention notices offline against actual hook frames, with zero discrepancies. No host-use inference.
- [x] 3.3 Run the affected engine, search, token and `rb-eval` caller tests and frozen semantic gate. Publish per-suite error counts and paired disabled-path latency against the same build conditions; reject any changed verdict or evidence loss. Do not change production ranking here.
