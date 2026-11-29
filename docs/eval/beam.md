# BEAM context export and offline scoring pipeline

This adds a BEAM 100K adapter to `rb-eval`. It exports four paired contexts,
prepares reader/judge jobs, imports recorded responses, and calculates complete
rubric results with paired bootstrap intervals. It does **not** invoke a hosted
model. `scripts/beam-live.py` adds the optional hosted execution step with a
shared durable reservation ledger. Recording a ceiling in an offline plan alone
does not enforce API spend; the live executor enforces it before dispatch.

The [proposal](2026-11-01-beam-eval-proposal.md) explains the study design.
The [manifest](../../crates/rb-eval/external/beam_manifest.json) pins upstream
Git revision `b2da22eac88bb0874c64665f13457eb99835774a`, conversations 6/1/13,
exact input bytes, and the upstream judge prompt. The pilot has 60 questions,
169 rubric criteria, 240 reader jobs, and **676 criterion-level judge jobs**.
The input files remain in the ignored local cache; no benchmark text is vendored.

The [2026-11-02 preparation evidence](artifacts/2026-11-02-beam-preparation.json)
records a completed real-MiniLM export of all 240 contexts in about 61 seconds,
with every conversation seed unchanged and no rejected input messages. It
contains hashes and aggregate diagnostics only. No reader answers or judge
scores exist for that run; external model API cost was $0. About 55 GiB remained
free after preparation. These are local preparation results, not answer quality.

The [completed live pilot](2026-11-02-beam-live-results.md) reports 71.5% native,
75.1% full context and 68.3% BM25, with 15.1x fewer provider input tokens than
full context. Paired intervals do not establish superiority or equivalence.

## What the native arm measures

The adapter stores one original message per document, preserving both roles,
order, real source handles, and explicit transcript time anchors. A carried
forward time anchor is labelled as preceding context, not a new event date.
Plans, profiles, relationship files, generated labels, gold source IDs, expected
answers, and rubrics do not enter ingestion or reader context.

The native arm calls `MemoryEngine::remember` / `recall_with_status` with CLI
provenance, heuristic enrichment, and default Linear fusion. It exports each
returned memory's **stored content**. This is an engine transcript-adapter
measurement: it bypasses daemon redaction/dedup and automatic hook capture.
It does not establish installed-agent capture fidelity or compact-preview/tool
behavior. The fixed indexing clock is neutral; transcript dates remain in text.

Each conversation is ingested once into a disposable database, checkpointed,
and closed. Every question opens a byte-identical fresh copy of that seed.
The seed checksum must remain unchanged. Databases disappear after export;
receipts, source mappings, selected/omitted bodies, and the seed hash remain.

Native retrieval selects up to 50 candidates. BM25 has no candidate cap: it
packs from every message with a positive score, in rank order, so its context
is almost always filled to the budget while a native context can be much
smaller. This asymmetry favours the BM25 baseline. Native and BM25 contexts use
greedy whole-message packing under an 8,000-token **o200k_base proxy** budget,
including provenance framing. An oversized candidate is omitted whole and
recorded, not prefix-truncated. Full context is always complete; no memory is
empty. Actual reader-provider token counts/billing are still required for a
live report. These are not the article's verified default adapter settings.

BM25 uses k1=1.5, b=0.75, positive Robertson IDF, Unicode alphanumeric terms,
lowercasing, no stopwords, unique query terms, and transcript-order tie breaks.
Its index is built once per conversation. Search, context rendering, seed reset,
and indexing/ingestion timings are recorded separately. Shared-machine debug
build timings are diagnostic, not production performance claims.

## Fetch and export

Run from the repository root. Downloads are public, pinned, and hash-verified.
Existing files with different bytes are rejected. Only the model cache passed
to this command is prepared; the installed runtime configuration is unchanged.

```bash
rtk proxy python3 scripts/beam-eval.py fetch \
  --data .cache/beam/data --embedding-cache .cache/beam/models
rtk proxy env RUSTC_WRAPPER= cargo build --offline --locked \
  -p rb-eval --features record-local --bin beam-bench
rtk proxy env HF_HOME="$PWD/.cache/beam/models" target/debug/beam-bench \
  --data .cache/beam/data \
  --manifest crates/rb-eval/external/beam_manifest.json \
  --out .cache/beam/native-NEW-RUN --embedding local \
  --top-k 50 --context-budget 8000
```

Use a new output directory for every export. `run.json` is written last and
hash-links the context, grading, conversation receipts, and judge prompt files.
Without it an interrupted export is inadmissible. `--embedding deterministic`
works without the `record-local` feature for synthetic plumbing checks only;
it must never produce a semantic-quality headline.

## Prepare and import model jobs

After choosing exact provider API model IDs and a total spending ceiling,
replace the placeholders below. The script freezes model IDs, temperature 0,
output limits (reader 2,048; judge 512 by default), input hashes, pipeline hash,
and the declared ceiling. It performs no model calls and no hidden retries.
This default configuration does not reproduce the article's xhigh effort setting.
Freeze any effort/provider-specific transport change before scoring.

```bash
rtk proxy python3 scripts/beam-eval.py plan \
  --export .cache/beam/native-NEW-RUN \
  --reader-model READER_API_ID --judge-model JUDGE_API_ID \
  --max-cost-usd USD_CEILING --out .cache/beam/plan-NEW-RUN
```

`reader-jobs.jsonl` contains exact request identities, settings, and system/user
prompts. A provider executor should send only `prompt.system` / `prompt.user`
with the frozen settings, enforce context/output/cost limits, preserve every
attempt and provider usage receipt, and leave incomplete calls explicit.
Do not send artifact metadata, case IDs, or arm names to the judge.

Import one final response per requested job, preserving raw provider receipts
separately. The response JSONL contract is:

```json
{"job_id":"COPY_FROM_JOB","request_sha256":"COPY_FROM_JOB","model":"EXACT_REQUEST_MODEL_ID","status":"ok","text":"MODEL_RESPONSE_TEXT"}
```

Error/empty responses, duplicates, missing jobs, wrong models, or stale request
hashes prevent the next scoring stage. The importer does not independently
authenticate a model response or provider billing record. Imported `text` for
a judge job must be strict JSON with `score` equal to 0, 0.5, or 1 and a nonempty
`reason`; boolean scores, code fences, and repaired JSON are not accepted.

```bash
rtk proxy python3 scripts/beam-eval.py judges \
  --plan .cache/beam/plan-NEW-RUN \
  --responses .cache/beam/reader-responses.jsonl \
  --out .cache/beam/judges-NEW-RUN
rtk proxy python3 scripts/beam-eval.py report \
  --judges .cache/beam/judges-NEW-RUN \
  --responses .cache/beam/judge-responses.jsonl \
  --out .cache/beam/report-NEW-RUN.json
```

Jobs have stable IDs and can be executed/resumed individually; the importer
requires the entire expected roster before publishing a report. It never
overwrites an existing plan, grading stage, or report. Interrupted retrieval
exports require a new directory; they are not resumed in place.

## Scoring choices and validation

The judge uses the pinned upstream unified rubric prompt, with the probing
question appended explicitly. This repairs an ambiguity in the inspected
upstream substitutions and is a declared wrapper difference. Judge prompts
contain no arm name. Every ability, including event ordering, uses the rubric
mean; the upstream report's alternate `tau_norm` event-order statistic is not
mixed into this result.

Average criteria within each question, then average questions. Report each
ability/conversation and paired native-minus-control differences. The bootstrap
uses seed 0 and 10,000 samples for both fixed questions and conversation
clusters. Three clusters make the pilot exploratory; overlapping intervals do
not establish equivalence to full context. Non-semantic exports require explicit
diagnostic opt-in and remain labelled `nonsemantic_plumbing_only` in reports.

```bash
rtk proxy env RUSTC_WRAPPER= cargo test --offline --locked -p rb-eval --all-features
rtk proxy env RUSTC_WRAPPER= cargo clippy --offline --locked \
  -p rb-eval --all-targets --all-features -- -D warnings
rtk proxy env RUSTC_WRAPPER= cargo fmt --all -- --check
rtk proxy python3 -m unittest discover -s scripts/tests -p test_beam_eval.py -v
```

These exercise authored fixtures and existing regression gates. They are
instrument validation, not BEAM answer-quality evidence.

## Live pilot execution

The user authorized DeepSeek V4.1 Flash and delegated budget selection. The
[live preregistration](2026-11-02-beam-live-preregistration.md) records an overall
USD 25 ceiling: USD 24.90 for the pilot and USD 0.10 reserved for transport
checks. Anthropic lacked inference credits, so the active judge is DeepSeek
V4 Pro. Both use high thinking; output caps are 16,384 reader / 8,192 judge
tokens, with one uniformly declared doubled-cap retry after length termination.

`beam-live.py` is a dry-run unless `--execute` is supplied. It supports the
first-party endpoints only, sends just frozen prompts/settings, shares one
ledger across both stages, and resumes completed jobs without another paid
call. Uncertain calls retain their reservations and are not automatically
replayed. Receipts retain final text, usage, provider identity, finish reason,
and response hash while discarding private reasoning text. Costs are
conservative peak-price estimates, not verified invoices.

```bash
rtk proxy python3 .cache/beam/frozen-source-20261102/beam-live.py \
  --artifact .cache/beam/plan-deepseek-pilot-20261102 \
  --ledger .cache/beam/live-ledger-deepseek-20261102 \
  --workers 8 --start-interval 0.5 --execute
rtk proxy python3 scripts/beam-eval.py judges \
  --plan .cache/beam/plan-deepseek-pilot-20261102 \
  --responses .cache/beam/plan-deepseek-pilot-20261102/reader-responses.jsonl \
  --out .cache/beam/judges-deepseek-pilot-20261102
rtk proxy python3 .cache/beam/frozen-source-20261102/beam-live.py \
  --artifact .cache/beam/judges-deepseek-pilot-20261102 \
  --ledger .cache/beam/live-ledger-deepseek-20261102 \
  --workers 8 --start-interval 0.5 --execute
rtk proxy python3 scripts/beam-eval.py report \
  --judges .cache/beam/judges-deepseek-pilot-20261102 \
  --responses .cache/beam/judges-deepseek-pilot-20261102/judge-responses.jsonl \
  --out .cache/beam/deepseek-pilot-20261102.report.json
```

Do not change an executor or plan in place after execution starts: the ledger
binds their hashes. A transport correction requires explicit new provenance and
must carry prior usage/reservations into the remaining overall budget. The
same-vendor reader/judge and provider model aliases limit comparability with
the article. The native arm still measures the engine transcript adapter only.

The pilot is complete. Its frozen executor SHA-256 is
`9480cee0a2de362040d5d2c135697247b4c935ae3f25babde25afa0921a0d902`;
use the local frozen-source path above to replay/resume this existing ledger.
After completion, the repository executor's unused Anthropic branch was updated
for Opus 5.5's mandatory adaptive thinking and sampling-parameter restrictions.
No scored pilot call used that branch, and no DeepSeek payload or result changed.
That Anthropic branch has unit coverage but remains unverified by live inference
because of the account's credit shortage. Fresh runs use the repository executor
and new frozen plans/ledgers.
