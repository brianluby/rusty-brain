# Tasks

Implement only the offline assessment and operator protocol in `specs/adoption-scorecard/spec.md` and `design.md`. Use synthetic aggregates exclusively. No actual enrollment, live sessions, production data, external requests or changes to frozen suites.

## 1. Private aggregate intake and admission

- [x] 1.0 Before enrolling anyone, use a disposable, synthetic walkthrough to check that a reviewer can distinguish prompt results from navigation, latency from model time, visible text from a prepared ID, and a successful fold from a hook exit. Include an unsupported observability case that blocks admission. Record the required evidence and its limits in the operator protocol; no new runtime logging or collection.

- [x] 1.1 In `scripts/tests/test_adoption_scorecard.py`, add failing stdin/exit/output cases for missing consent or verified recovery, unresolved identity, unknown resource/host evidence, extra private fields, duplicate keys/cells, oversize input, invalid UTC windows and over-cap counts. Run `python3 -m unittest discover -s scripts/tests -p test_adoption_scorecard.py -v`; verify failures correspond to the missing intake and no fixture needs local profiles.
- [x] 1.2 Implement bounded versioned input and safe error handling in `scripts/adoption-scorecard.py` using the field and count checks in the design. Rerun the focused command; verify invalid submissions fail nonzero without echoing canary data, unavailable approvals produce BLOCKED and unauthorized counts cannot produce results.
- [x] 1.3 Add `docs/eval/adoption-scorecard.md` with a synthetic ten-cell worksheet, frozen UTC interval, consent and withdrawal procedure, pre-upgrade recovery proof, security-domain rules, reviewer responsibilities, private retention and deletion. Verify the example through `python3 scripts/adoption-scorecard.py` on stdin in an isolated empty directory, expecting blocked admission without approval, no created files or network access.

## 2. Evidence accounting

- [x] 2.1 Extend `scripts/tests/test_adoption_scorecard.py` with a three-result case (2/3 precise, 1/3 useful, 0/1 useful cross-host), lost constraint despite a prepared ID, stale correction before action, duplicate guidance, faithful versus unconfirmed capture, explicit no-hit, absent timing and measured zero. Include impossible use/exposure partitions. Run the focused command and confirm failures on the missing metrics.
- [x] 2.2 Implement per-cell and count-weighted summaries in `scripts/adoption-scorecard.py` for every indicator in the design, including directions, decision use, unknowns, attribution, latency and overhead buckets. Rerun the focused tests; check that zero denominators serialize as null, timing excludes failures and no raw rows or identifiers appear.
- [x] 2.3 Add the first-session selection rule, first-result rubric, operator/reviewer adjudication examples, measurement units and limitations to `docs/eval/adoption-scorecard.md`. Verify the worked fractions by hand against the synthetic test cases, including an ignored but relevant result, uncertain origin and truncated preview.

## 3. Decisions and staged expansion

- [x] 3.1 Add failing cases in `scripts/tests/test_adoption_scorecard.py` for pre-close versus exclusive end, dormant cells, unavailable timing, zero useful outcomes, thresholds at and beyond each boundary, one weak cell masked by totals, and immediate stops including off-sample foreign exposure, unsafe capture, stale action and withdrawn consent. Verify the focused run fails on incorrect verdicts.
- [x] 3.2 Implement decision precedence and separate missing/failed reasons in `scripts/adoption-scorecard.py`. Rerun the focused tests; verify STOP overrides favorable metrics, incomplete observations cannot recommend and a fully observed no-hit cohort fails utility rather than reporting perfect precision.
- [x] 3.3 Add red cases for unsupported Codex/OpenCode lifecycle, disallowed pooling, unqualified initial cohort and positive observations with unresolved #82 or #85. Implement separate cohort and independent-check verdicts in `scripts/adoption-scorecard.py`; rerun the focused command to verify only qualified, freshly authorized cohorts can recommend review.
- [x] 3.4 Document the predeclared gates, example reports, stop procedure and differences from Phase 5, offline replay and live checks in `docs/eval/adoption-scorecard.md`; link from `docs/eval/scorecard-controls.md`. Verify synthetic blocked, stopped, insufficient, hold and qualified examples against the script. Confirm the runbook never treats rehearsals as ordinary use or proposes changing existing CI, ranking or holdout criteria.
