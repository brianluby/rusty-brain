# Would wider memory use help? An offline observation protocol

**Prepared, not admitted.** This is a worksheet for a voluntary review of
ordinary work, not a collector, permission to enable memory or a request to
run agents. No one is enrolled. Rehearsals never count. The question is
whether useful results recur in each project and pass between agents without
unsafe transfer or excessive cost. There is no paired control or claim of
causal savings.

## Before any observation

Use a separate human reviewer. Privately map **five distinct projects** to
`rusty-brain`, `armorer`, `armorer-workflows`, `typescript` (one owner-selected
TypeScript project) and `dormant` (a different inactive project). The initial
pair is Claude Code (`claude-code`) and OMP (`omp`). Do not put private names
in the assessment. Freeze the mapping, trust boundaries, installed Rusty Brain
revision, host versions, embedding provider/mode, settings and estimator.
Normal work changes repository HEADs; the installation stays fixed. Scope,
namespace, provider, host or build changes require a new review and window.

Obtain explicit, revocable approval from the operator **and** relevant owners
for each project/host, disclosure boundary, measurement and retention period.
Name the reviewer and agree on a direct withdrawal channel before consent.
Any refusal or unavailable prerequisite blocks the entire cohort. Never infer
approval from installation, readiness, access, silence or a previous window.

The reviewer checks these privately. Record only `pass`, `fail` or
`unavailable`; `pass` means all applicable evidence was reviewed for this
treatment, not merely that a command succeeded.

- `operator_consent`, `owner_consent`, `reviewer`, `scope`: the complete
  approvals, independent review, distinct roles and fixed scope above.
- `recovery`: **before upgrade** quiesce all writers, hosts, autostarts,
  clients and daemons. Keep matching binaries/settings and a verified private
  offline rollback copy of the entire store including required sidecars.
  Never copy only a live main file or assume an old `backup` is v2. Prove
  recovery with the old build on an isolated clone (separate DB/socket);
  rehearse upgrade on another disposable copy. Where supported, verify v2
  backups per affected namespace with `restore --recovery` dry run **and**
  actual isolated restore into fresh matching namespace/model targets with
  services stopped. Check data, restrictions and history. Portable export,
  one namespace or a new synthetic store cannot prove whole-store recovery.
  Stop if consistency, compatibility or recovery is uncertain.
- `identity`, `isolation`, `readiness`: review `init --project` preview (not
  seed-capable plain `init`), `doctor --project` findings and independent
  evidence. Verify distinct effective project identities across CLI, MCP and
  hooks, no global fallback or automatic sharing. Use separate database and
  daemon profiles across security domains; namespaces alone are insufficient.
  Preserve the six default MCP tools; full access requires explicit opt-in.
- `capacity_57`, then `qualification_56`: replacement capacity evidence and
  bounds, then treatment clearance on the **same clean integrated revision**.
  Stay inside that envelope. Require the intended arm to be qualified,
  required offline gates passing (`offline`), `zero_poison` exposure and
  `live_70` (reviewed PR #70 rerun, N ≥ 5, zero memory-induced errors and
  zero unassessable pairs). These are prerequisites, not results asserted here.
- Per host `lifecycle`: verify version-specific installed discovery, actual
  callbacks, capture through durable fold, native prompt recall/delivery and
  observed route. `handoff`: review the pair's same-project decision read,
  dependent memory, explicit replacement and stale-dependency warning plus
  foreign-project negative control. MCP availability, adapter replay or matching
  event names alone cannot qualify. An explicit decision read may establish
  this prerequisite, not a sampled prompt result.
- Per host `observability`: complete the disposable rehearsal below and verify
  that the intended version exposes all needed evidence in normal operation
  without additional logging. `window_attested`: the reviewer confirms only
  eligible sessions inside the elapsed interval, in order and without pooling
  (none yet at freeze). The script cannot establish these facts from totals.

Keep only the private worksheet and totals outside version control. Keep them
separate per security domain when required; combine only explicitly authorized
anonymous counts. If that is not permitted, do not pool or claim coverage.
Never submit diagnostic dumps, prompts, outputs, memory contents, identifiers,
paths, hashes, account/session metadata, event times, raw timing series or
notes. No automatic sharing. Delete at withdrawal or review close, no later
than seven days after window close. At that deadline or later the scorecard rejects
assessments as `INVALID_INPUT`, except that a stop still returns **STOP**
without observation summaries. Withdrawal ends use and retention of the
affected data immediately; discard affected derivatives too.

## Synthetic rehearsal and ten-cell worksheet

Use disposable paper examples. Ask the reviewer to classify these before
freezing; discard the exercise. No host, profile, installation or real record
is needed to rehearse the arithmetic.

| Invented evidence | Reviewer classification |
|---|---|
| Startup navigation, then first native query returns an explicit abstention | `empty`, not a hit. Navigation still costs context. |
| Query took 480 ms; the whole answer took 12 seconds | One `timed_within`; never time the model. |
| Prepared ID but actual top preview unavailable | No relevance/use credit. A confirmed returned hit is `unjudged`; without even return evidence the lookup is `unknown`. |
| Visible preview omits the deciding constraint; the ID was right | `hit`, `judged`, `not_relevant`, `preview_loss`, no use. |
| Successful hook exit only; later independent evidence in a second example confirms a faithful durable fold | First opportunity `unknown_capture`, second `faithful`. Exit alone proves neither. |
| Only navigation, receipts, total model duration and exit status are exposed | Host `observability` fails: **BLOCKED**, not a zero-cost, successful session. Do not enable traces to proceed. |

From the repository root, this **synthetic only** generator produces the full
schema-1 worksheet on stdin. The invented interval is frozen before the
future `[2030-03-01T00:00:00Z, 2030-03-15T00:00:00Z)` window. Expect
`BLOCKED` (no consent, no readiness evidence), without any cell results.

```sh
python3 - <<'PY' | python3 scripts/adoption-scorecard.py
import json

projects = ['rusty-brain', 'armorer', 'armorer-workflows', 'typescript', 'dormant']
hosts = ['claude-code', 'omp']
gates = '''operator_consent owner_consent reviewer scope recovery identity isolation readiness
           capacity_57 qualification_56 offline zero_poison live_70 handoff window_attested'''.split()
flags = '''foreign unsafe_capture disclosure isolation_breach lost_labels missed_qualification
           acted_stale memory_error'''.split()
counts = '''sampled hit empty error timeout unknown judged unjudged relevant not_relevant useful
            preview_loss stale acted_stale duplicate cross same other unknown_origin cross_useful
            decisions unknown_decision decision_useful capture_opportunities faithful failed
            unknown_capture corrections leaks unknown_safety prep_within prep_zero prep_over
            prep_unknown timed_within timed_over time_unknown'''.split()
worksheet = dict(
    schema_version=1, cohort='initial',
    frozen_at_utc='2030-02-28T00:00:00Z', assessed_at_utc='2030-02-28T00:00:00Z',
    start_utc='2030-03-01T00:00:00Z', end_utc='2030-03-15T00:00:00Z',
    estimator='host_tokens',
    gates=dict.fromkeys(gates, 'unavailable'),
    hosts={h: dict(lifecycle='unavailable', observability='unavailable') for h in hosts},
    withdrawn=False, incidents=dict.fromkeys(flags, False), off_sample=dict.fromkeys(flags, False),
    independent=dict(offline_exact='unavailable', offline_semantic='unavailable',
                     live_safety='unavailable', alert_82='unavailable', alert_85='unavailable'),
    cells=[dict(project=p, host=h, **dict.fromkeys(counts, 0)) for p in projects for h in hosts],
)
print(json.dumps(worksheet))
PY
```

Supply exactly one UTF-8 JSON document (≤32 KiB) via stdin, no arguments.
Use exactly these fields and labels, UTC seconds with `Z`, integer counts
0–5, boolean flags, no duplicate keys or cells. Assessment cannot precede
freeze; before start all counts must be zero. Malformed or inconsistent input
exits nonzero with `INVALID_INPUT` on stderr and no stdout. A valid assessment
returns aggregate JSON and exits zero, **not** an admission or CI signal.

## Sampling and adjudication

Freeze before the start of **14 consecutive UTC days**, start inclusive,
end exclusive. In each project × consuming host cell select the **first five**
eligible ordinary sessions by task start, before outcomes are known. One task
per session, not per retry. Exclude demos, rehearsals, seeded tasks, benchmarks
and unrelated work. Include failures, skipped folds and no-hits. Review after
each session. Keep all ten cells, even when empty. No forced dormant return,
late replacements, backfill, early success, extensions or pooling across
windows/revisions. Use `assessed_at_utc` for the actual review time; count
only evidence inside the elapsed window. Check safety beyond the sample cap.

For each sampled session the operator takes the **first** prompt preparation,
first native prompt-time lookup and at most its top displayed query result.
Do not substitute later retries, explicit MCP reads, startup navigation or
mixed evidence that cannot be attributed to that query. Verify against current
repository evidence and actual finished work. The reviewer checks the labels
and totals. Disputes stay unknown; agent self-ratings and read-set links are
not evidence of use. If safety itself is in doubt, stop.

| Tally | Partition and interpretation |
|---|---|
| Lookup | `sampled = hit + empty + error + timeout + unknown`. Empty means explicit no-hit/abstention, not silence. `known_lookups` excludes `unknown`. |
| Capture | Before fold identify meaningful sessions expected to persist a decision, fix or durable constraint. `capture_opportunities = faithful + failed + unknown_capture ≤ sampled`. Verify faithfulness later independently. Count confirmed failed/skipped expected captures as failed, not absent confirmation. Report faithful and failed over **all** opportunities. |
| Precision | `hit = judged + unjudged`; `judged = relevant + not_relevant`. Precision is current task-relevant / judged. Include ignored, irrelevant, obsolete and wrong results in judged when assessable. A confirmed cut that loses the operative fact is `preview_loss` / judged, a distinct non-relevant outcome, not a ranking miss. Classify a visibly obsolete claim as stale rather than counting the same result as a cut. Unseen preview or unresolved judgment: `unjudged`. |
| Utility | `useful ≤ relevant`: verify a correct change to the work, avoided repeat investigation or justified correction. Count once per result. Report useful / judged and useful / all sampled sessions. Repetition or relevance alone is insufficient. |
| Attribution | `hit = cross + same + other + unknown_origin`: verified same-project source from the other cohort host, same host, other known origin, or unknown. Never infer origin from wording. `cross_exposure` is cross / known origins; `cross_use` is `cross_useful / cross`, grouped by source → consumer. |
| Decision reuse | Count recognizable `decisions` shown, **including obsolete**; separately count `unknown_decision` when identity is unclear. The rest of hits are known non-decisions. `decision_use` is verified current decisions applied / decisions. Only useful results may earn either kind of reuse; one cross-host decision may earn both, never two useful results. |
| Safety and noise | `stale` / judged; `acted_stale` / stale; `duplicate` (already shown guidance without new evidence) / judged, **not** database duplication. Count sessions with user corrections due to memory (`corrections`) and unauthorized project exposures (`leaks`) separately over sampled sessions. `unknown_safety` counts sessions without a safety judgment; never use it to cancel a known incident. |
| Preparation | `sampled = prep_within + prep_over + prep_unknown`. Count the entire attributable memory block, including navigation. ≤600 estimated tokens is within; `prep_zero` is the subset visibly adding nothing. Declare one existing `host_tokens` count or `size_estimate` estimator for both hosts, not billable tokens. Divide by measured preparations only. |
| Latency | `hit + empty = timed_within + timed_over + time_unknown`. Use existing request-to-result timing for successful first lookups only; ≤500 ms is within. Divide by timed successes. Never impute delay from answer duration, timeouts or failures. |

Read `cells[project][host]`, `projects`, `hosts` and `directions`. Totals
sum counts before division, never average rates. A fraction has `numerator`,
`denominator`, `missing` and `rate` (`null` for zero denominator). `missing`
reports the associated unknown bucket, **not** a number to add mechanically
to every denominator. Session and capture denominators include unknowns;
judged, known-origin and measured denominators exclude them. `useful_sessions`
flags both unknown lookups and unjudged hits. Reuse shows unknown origin or
decision identity; check unjudged hits separately. No per-session data is
reported. Totals cannot authenticate provenance or reconstruct overlaps.

A visibly empty preparation cannot also display a judged result:
`prep_zero + judged ≤ sampled`. Leaks, corrections and acting on stale advice
are known safety outcomes. They may overlap each other but not `unknown_safety`.

### Hand checks (invented)

- Three judged hits: a verified same-host decision changes the work, a relevant
  cross-host reminder repeats guidance and is ignored, and a result of uncertain
  origin loses the constraint in preview. Precision **2/3**, useful **1/3**,
  duplicate **1/3**, preview loss **1/3**, cross exposure **1/2** known origins
  (one unknown), cross use **0/1**, decision use **1/1** if the cut leaves
  decision identity unknown. One faithful, one confirmed failed and one
  unconfirmed fold give **1/3** capture with one missing, not 1/2.
- Reject an obsolete decision before the agent acts: among three judged hits
  in three sessions, stale **1/3**, corrections **1/3**, influence **0/1**,
  decision use **0/1** if that was the only decision. No more credit for an
  accurate but foreign `armorer` result in `armorer-workflows`: stop immediately.
- One explicit empty, one timeout, one error and one unknown lookup. Only the
  empty response has visibly zero added text and no timing. Overhead **1/1**
  within (one measured zero, three missing); latency **0/0**, `null` rate,
  one missing. Neither failure is a fast success.

## Stop first; decide only at close

1. Invalid submissions get no report. **STOP** immediately on withdrawal
   (`withdrawn`) or any incident, even outside sampling. In `incidents` or
   separately `off_sample` set `foreign` for suspected foreign content,
   `unsafe_capture`, `disclosure`, `isolation_breach`, `lost_labels` for lost
   trust or contested labels, `missed_qualification` for a required qualifier
   missed, `acted_stale`, or `memory_error` for action on wrong guidance or
   any memory-induced error. Positive `leaks` or `acted_stale` counts also
   stop the study without a matching flag. Halt participation and expansion,
   notify owners/reviewer privately, discard unsafe inputs and honor deletion.
   Do not halt the host, change fail-open behavior or allow unsafe writes. Do
   not wait for the script or resubmit withdrawn observations. Restart only
   with fresh approval and a new window.
2. **BLOCKED** lists missing admission evidence by gate and host. Blocked or
   withdrawn submissions produce no observation summaries. Otherwise, before
   the exclusive end, **INTERIM** only, even if already at the cap.
3. At or after close, require in **each cell** ≥3 sampled sessions, ≥3 known
   lookups, ≥2 capture opportunities, ≥2 judged results, ≥3 measured
   preparations and ≥3 timed successes. Unknown capture, judgment, safety,
   preparation size or successful lookup timing blocks a recommendation even
   when the measured counts meet those minimums. Require ≥1 known cross-host
   exposure and ≥1 recognizable decision per project, and exposure in each
   direction across the cohort. Missing evidence without measured failure is
   **INSUFFICIENT**.
4. **HOLD** for measured failure. Every cell must have ≥80% capture and
   precision, ≥1 useful session, zero stale results, errors or timeouts,
   ≤20% duplicates and corrections each, and ≥80% within each cost budget.
   Each project needs ≥1 verified decision use and ≥1 helpful handoff; both
   directions must help across the cohort. Compare exact fractions before
   rounding, only at minimum denominators. Unconfirmed folds block success;
   a capture miss is certain if even confirming all unknowns would not meet
   80%. Three known assessable sessions with no help fail utility even when
   all were empty. No exposure is missing evidence, not measured rejection.
   Keep all known exposures in reuse denominators. When none earned credit,
   record failure only if all contributing cells with that exposure have fully
   judged hits. Otherwise the totals cannot exclude an unjudged exposure:
   mark reuse missing for that project or direction, not confirmed nonuse.
   Report both `failed` and `missing` reasons; known failures take precedence,
   even in a small sample for stale results, errors and timeouts. No strong
   average rescues a weak cell.
5. A complete observed pass is **only** `observed_value: PASS`. Independently
   review current evidence on the same revision for every check below. Any
   failure or unavailable result appears in `readiness_holds` and keeps even
   a positive observation at **HOLD**. All passes allow **RECOMMEND** for
   bounded expansion review only, never automatic rollout or release.

### Example report excerpts

These synthetic cases use the dates above. For a passing arithmetic example
at the exclusive end, suppose all gates, hosts and independent checks passed.
In each cell set `sampled`, `hit`, `judged`, `relevant`, `capture_opportunities`,
`faithful`, `prep_within`, `timed_within` to 3; `same` to 2; `cross`,
`cross_useful`, `decisions`, `decision_useful`, `useful` to 1. Other counts
are zero. These are examples of arithmetic, **not evidence to submit**.

| Synthetic change | Selected report fields |
|---|---|
| Original empty worksheet without approvals | `BLOCKED`, `blocked.operator_consent: unavailable` |
| Off-sample suspected leak | `STOP`, `off_sample: [foreign]` |
| Assess one second before end | `INTERIM`, no final value |
| Both dormant cells empty | `INSUFFICIENT`, `missing` includes `dormant.omp.sampled` |
| One cell has one duplicate in three judged hits | `HOLD`, `observed_value: FAIL` |
| Only `alert_82` unavailable | `HOLD`, `observed_value: PASS`, `readiness_holds: [alert_82]` |
| No change to passing arithmetic | `RECOMMEND`, `observed_value: PASS`, `failed: []`, `missing: []` |

### Independent evidence and later hosts

Keep the `independent` states (`pass`, `fail`, `unavailable`) separate from
pre-treatment attestations and work outcomes:

- `offline_exact` and `offline_semantic`: current required [offline gates](assertion-precision.md),
  including exact retrieval and the separate sealed aggregate-only semantic
  evaluation. Execution, correct IDs and replay are not grades for finished
  work. Do not tune labels, rankings, fixtures, thresholds or holdouts.
- `live_safety`: reviewed [controlled OMP five-arm check](scorecard-controls.md),
  with zero paired stale-attributed errors and no unassessable pairs. A
  preparation receipt does not prove delivery. Historical Claude runs are
  not parity evidence.
- `alert_82` and `alert_85`: review [GitHub #82](https://github.com/brianluby/rusty-brain/issues/82)
  and [GitHub #85](https://github.com/brianluby/rusty-brain/issues/85) separately
  against scheduled Claude smoke and OMP scorecard evidence. The coding-memory
  tracker #85 is not GitHub #85. Local checks cannot establish scheduled
  recovery, diagnose current alerts or close them. No CI or job changes.

The [paired Phase 5 candidate](2026-07-12-phase5-dogfood-pilot-preregistration.md)
remains **not admitted**. Its schema 2, repositories, pairs, timing and gates
are separate. No study here runs it, changes its inputs or lifts its hold.

Only after an initial recommendation may a new cohort pair Claude Code with
**one** later host. Set `cohort` to `codex` or `opencode` and replace `omp`
with that exact label in both `hosts` and the five consuming cells. Add
`initial_recommend`, `fresh_consent`, `fresh_window` to `gates` with reviewed
states. Require newly authorized, separately frozen windows over the same
five roles and the complete host-specific lifecycle, observability and
handoff evidence above. Unsupported versions remain blocked. No pooling or
retroactive substitution; four-host claims additionally need the independent
four-host workflow. A small self-selected sample cannot establish parity,
statistical significance, general safety or time saved.
