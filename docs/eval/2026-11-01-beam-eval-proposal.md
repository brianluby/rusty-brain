# BEAM 100K end-to-end evaluation proposal

Status: **proposal implemented; live pilot completed under its separate freeze**.
The implementation, dataset hashes, model identifiers, prompts, limits and
spending ceiling are recorded in the dated live preregistration. The
article supplied in the discussion is a reference, not reproduced evidence.

## Why this evaluation

The existing [external benchmark results](2026-09-26-external-bench-results.md)
measure retrieval on LongMemEval, LoCoMo, ConvoMem, and MemBench. They do not
measure whether a model answers correctly with those results. BEAM adds
rubric-graded answers across ten abilities, including contradiction resolution,
event ordering, and instruction following. That makes it a useful next eval.

The question is: **how much answer quality does Rusty-Brain preserve or improve
relative to full context, keyword retrieval, and no memory, at what context,
latency, and ingestion cost?** A target leaderboard percentage is not a gate.

## Scope and sequence

1. Validate the adapter and scorer with authored, synthetic cases, without API
   calls. Check real-data structure/counts without inspecting individual answers
   or using rubric fields to design retrieval.
2. Freeze the article subset: upstream conversation directories **6, 1, 13** in
   that order, 20 questions each, 60 total. Validate category counts before
   execution. Report this as the article-subset evaluation, not all of BEAM.
3. Run all four arms once under the same pinned reader and judge. Preserve
   failures and incomplete calls; never quietly remove them from denominators.
4. If the protocol remains unchanged, extend to the full **20-conversation,
   400-question** 100K split and report the subset separately. If pilot results
   inform changes, treat those three conversations as development data and
   reserve the other 17 for the new frozen evaluation. Do not call all 20 held
   out after tuning on three of them.

BEAM calls this split `100K`; the paper describes the shortest tier as 128K.
Measure actual token counts rather than assuming every conversation has an
identical length.

## Four paired arms

| Arm | Context available to the answer model |
| --- | --- |
| Rusty-Brain | Text actually returned by the frozen native ingestion/retrieval adapter, with provenance and any declared detail access |
| BM25 | Keyword retrieval over the same transcript documents, with an 8,000-token context budget |
| Full context | The entire transcript, preserving role and chronological order |
| No memory | The question and common answer instructions, with empty historical context |

All arms use identical answer instructions, reader model/settings, output
limits, and judge settings. Present arm identities anonymously to the judge.
Do not give a memory arm extra retries, query rewriting, or a stronger reader.
Record any retrieval-time model calls separately from answer generation.

The Rusty-Brain profile must be named precisely. A direct `engine.remember` /
`recall_with_status` transcript adapter measures the engine with that adapter;
it does not establish automatic hook-capture fidelity. Test shipped capture and
compact-preview/detail access separately if making claims about the installed
agent experience. Reconstructed original transcript text is not equivalent to
the redacted/deduplicated text the engine actually stored and returned.

Before freezing, choose the Rusty-Brain top-k and total reader-context limit,
including framing and detail reads. Use shipped defaults where applicable and
record them. If adding an equal-8K Rusty-Brain arm or another budget, declare it
before scoring and report it separately; do not select the best budget afterward.
An oversized full-context request is an explicit incompatibility, not permission
to truncate it and retain the full-context label.

## Data and ingestion boundaries

- Pin the Hugging Face dataset revision or a matching upstream Git snapshot,
  plus SHA-256 hashes of all transcript and probing-question inputs. Confirm
  that the article's numbers identify the same conversations, not zero-based
  row offsets or topic IDs. Directories 6 and 13 currently have the expected
  writing and recommendation topics; source file identity still needs freezing.
- Preserve both user and assistant messages, transcript order, and time anchors
  actually present in the transcript. Do not manufacture calendar dates for
  undated turns or substitute current wall-clock time for conversation time.
- Freeze a deterministic transcript document/chunk mapping before execution.
  Retain source spans for every document. Do not choose evidence windows using
  questions, expected answers, ability labels, or gold source IDs.
- Ingest **chat content only**. Generation plans, user profiles, relationship
  files, probing questions, rubrics, ideal answers, difficulty, question-type
  labels, and gold source IDs are evaluation metadata, not memory inputs.
  The query becomes visible only after ingestion finishes.
- Ingest chronologically into an isolated disposable store per conversation.
  Each question starts from the same post-ingestion state so access counts,
  feedback, generated answers, and earlier probes cannot alter later retrieval.
  Record one-time ingestion separately from snapshot/reset overhead.
- Record rejected, merged, superseded, truncated, or omitted inputs. Do not fix
  a weak category by bypassing the production safety or confidence filters.
- Keep downloaded data and per-question artifacts outside tracked source;
  commit only reviewed aggregate reports, hashes, and protocol metadata.
  Upstream distinguishes MIT code from CC BY-SA 4.0 benchmark data.

## Scoring and uncertainty

For the article-style rubric result, grade each criterion **0, 0.5, or 1**;
average criteria within a question, then average questions. Do not pool every
rubric item globally: questions contain different numbers of criteria.
Report all ten ability means and per-conversation means alongside the overall
mean, preserving the complete expected question roster.

There is an upstream scoring distinction to resolve explicitly: the evaluator
records a rubric mean for event ordering, while `report_results.py` selects
`tau_norm` for that category. An all-rubric result must select
`llm_judge_score` consistently and disclose that choice. Do not silently mix the
two. Pin the actual judge prompt and wrapper too: the inspected unified prompt
refers to question responsiveness but its substitutions supply only a criterion
and a response. Whether the question is additionally supplied changes the
protocol and must be recorded.

Use paired per-question differences against BM25 and full context. A
question-bootstrap interval can describe the fixed subset, but questions from
one conversation are correlated. For the expanded run, also bootstrap paired
conversation clusters and report conversation-level results. Three conversation
clusters and six questions per ability make the subset exploratory. Overlapping
95% intervals alone do not demonstrate equivalence or non-inferiority.

Record unsuccessful answer/judge calls as explicit execution failures and mark
the run incomplete until resolved under a predeclared retry policy. Never turn
missing judge outputs into successes or calculate a headline from only completed
items. Retain every attempt and distinguish rubric scores from failure counts.

## Required artifacts

- Immutable code/config identity, dirty-state flag, input hashes, document
  mapping, complete question roster, prompts and their hashes, model/provider
  identifiers, embedding identity, sampling/effort settings, retry policy, and
  budget/timeout limits.
- Actual retrieved memory IDs/text, source spans, final reader context and its
  hash, generated answer, raw judge outputs, validated criterion scores, and
  every failure. Gold material stays in the grading artifact, outside reader
  and ingestion inputs.
- Aggregate quality and paired deltas; retrieved-context tokens using the pinned
  reader tokenizer, framing/detail-access tokens, total provider usage, retrieval
  p50/p95/p99, one-time ingest wall time, memory/store footprint, and costs split
  between ingestion, retrieval, answering, and judging. Report unavailable
  usage/cost fields as unavailable. Do not call a byte estimate measured tokens.
- Preserve the old frozen benchmark artifacts. A new BEAM run writes a new
  directory, refuses overwrites, and does not retune existing semantic gates.

## Implementation and validation work

Reuse `crates/rb-eval/src/external/` for the disposable store, real embeddings,
native engine path, and metadata conventions. Add a BEAM normalizer and a
text-preserving retrieval path: the current shared `Retrieval` carries ranked
IDs/scores but discards stored text. Do not reconstruct reader evidence solely
by looking up original input documents, especially across deduplication.

Keep dataset preparation, retrieval, answer generation, judging, and aggregation
as separate resumable steps with validated artifact identities. Offline smoke
tests must not require model credentials or a downloaded semantic model;
deterministic vectors validate plumbing only, not semantic quality.

| Validation | Type | Required outcome |
| --- | --- | --- |
| Nested batches/turns, roles, time anchors, stable source spans | Adapter fixtures | Complete ordered transcript or explicit rejection; no metadata leakage |
| Questions/rubrics varied while transcript stays fixed | Boundary regression | Identical ingestion documents and native state |
| Native remember/recall, merged/rejected inputs, stored text | Disposable-store integration | Reader gets actual returned evidence with correct provenance |
| Probe order and conversation isolation | Integration | Identical per-question starting state; no cross-conversation evidence |
| Different rubric lengths and event-order metric selection | Scorer unit fixtures | Correct question-macro mean and explicit metric identity |
| Missing/duplicate questions, invalid scores, stale hashes | Artifact validation | Reject incomplete or mismatched headline results |
| Context overflow, reader/judge errors, interrupted resume | Runner fixtures | Explicit failures and preserved attempts; no silent truncation or drops |
| Real semantic retrieval and rubric-graded answers | Frozen live run | Report measured results, costs, uncertainty, and limits without tuning |

## Readiness and unresolved choices

At inspection, local `main` is clean at
`1694a389f1383b6a031005f7f4a5137a279b3359`, five commits behind the locally
recorded `origin/main`. This is not a fresh remote-status claim. Select and
verify the intended current code revision before the freeze.

The dataset snapshot and initial adapter/budget choices are now pinned in the
[implementation guide](beam.md). Still needed for scored execution: reader/judge
provider model IDs and settings, a hosted model executor with cost enforcement,
and a live-run spending ceiling. These were supplied/implemented in the
[2026-11-02 live freeze](2026-11-02-beam-live-preregistration.md), and the pilot
completed; see the [results](2026-11-02-beam-live-results.md). The article's original link/artifacts are still
needed for exact reproduction. Its reported display names alone do not specify
the provider request configuration.
Until those are fixed, this is an executable-work proposal, not a comparable
score or a frozen protocol on its own. The [implementation guide](beam.md)
records the adapter, offline importer, and hosted execution commands; the
separate live freeze is authoritative for this pilot's settings and budget.

### Local preflight, 2026-11-01

- **Disk:** 62.6 GiB available on the shared repo/temporary-file volume after
  compile checks. Existing `target/` uses about 28 GiB and the external benchmark
  cache about 1.8 GiB. This is sufficient for a BEAM 100K run with hosted reader
  and judge models. Allowing another 10–15 GiB is a conservative planning reserve,
  not a measured maximum; recheck before executing. No cleanup is required now.
- **Compilation:** both `cargo check --offline --locked -p rb-eval --lib` and
  the `record-local` / `external-bench` target pass with `RUSTC_WRAPPER=`. The
  configured `sccache` wrapper is denied by this sandbox; bypassing the wrapper
  resolves that local check failure. These are compile checks, not runtime or
  answer-quality validation.
- **Model access:** `ANTHROPIC_API_KEY` is present in the environment. Its
  authentication, quota, permitted model IDs, and context limits have not been
  tested. No key values were printed and no paid calls were made.
- **Inputs:** BEAM is not present in the inspected benchmark caches. The cached
  MiniLM ONNX weights match the current source pin, but `tokenizer.json` and
  `tokenizer_config.json` do not. Fetch and verify the complete pinned snapshot;
  do not treat the existing cached model as a ready, equivalent provider.
- **Start readiness:** implementation and offline synthetic validation can start.
  Before scored execution, finish the runner, pin/download inputs and model
  assets, verify API access, and freeze the reader/judge choices and cost ceiling.
  The original article's harness is needed for exact reproduction, not for an
  independently specified BEAM evaluation.

## Sources inspected

- [BEAM upstream README and license distinction](https://github.com/mohammadtavakoli78/BEAM)
- [Official dataset card](https://huggingface.co/datasets/Mohammadta/BEAM/blob/main/README.md)
- [Upstream evaluator](https://github.com/mohammadtavakoli78/BEAM/blob/main/src/evaluation/compute_metrics.py)
- [Upstream report aggregation](https://github.com/mohammadtavakoli78/BEAM/blob/main/src/evaluation/report_results.py)
- [Upstream answer and judge prompts](https://github.com/mohammadtavakoli78/BEAM/blob/main/src/prompts.py)
- [Existing external preregistration](2026-09-26-external-bench-preregistration.md)
- [Shared retrieval implementation](../../crates/rb-eval/src/external/core.rs)
