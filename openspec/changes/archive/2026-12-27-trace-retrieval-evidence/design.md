# Design

## Context

Discovery baseline: `ada14399df4ad8cea3a96fde631c96c7f405386c`, using the unchanged fixtures and offline commands below. Both development reports have six cases and seven phases; one recorded phase is explicit history, not recall. The five failing cases account for six ranked questions. The five-slot case described as failing in the historical baseline is **green now**. No model judge, live provider or user memory was used.

```sh
cargo run --offline --locked -q -p rb-eval --bin coding-memory
cargo run --offline --locked -q -p rb-eval --bin assertion-precision
cargo test --offline --locked -q -p rb-eval --test semantic_gate production_embedding_linear_gate_passes_goldens_and_untouched_holdout -- --exact --nocapture
```

Reviewed input SHA-256 values: `coding_memory.json` `42320615cbd5f781d0a7ffb531526b88813c89332a143928890414d910c7de80`, MiniLM recording `489511cb2abf0a3ee9d8107a805efb86209340b765be6e7ea40fedebc2f73e79`, `assertion_precision.json` `daf37ec3ca9aa76c350ed313655cc310add3ef54ef316e795ffd0e9343fe61e6`. See [replay contract](../../../../docs/eval/assertion-precision.md). The recorded suite passed 4/4 required, 0/2 diagnostic; deterministic passed 3/3 required, 0/3 diagnostic. Independent semantic replay (205 memories): golden 72 recall@5/MRR/nDCG 0.962963/0.983796/0.953734; holdout 20 **aggregate only** 0.975000/0.950000/0.949753; no degradation or query fallback in either. These are observations, not new cutoffs.

### Where the six queries diverge

IDs below append a 12-digit zero-padded suffix to `12470000-0000-4000-8000-` (R: recorded 384-D MiniLM) or `12180000-0000-4000-8000-` (D: deterministic 32-D hash, **not semantic**). Returned IDs, scores and channel flags are measured from this replay, as are R direct sets, graph topology and region refusal status. Intermediate ranks, distances, gates and discarded rows are **reconstructions** from fixture data and source, not an engine trace. D does not serialize reasons. A dash is absent; numbers rounded.

| Case | Expected | Returned in order | FTS order | Vector nearest first | First eligible keyword → graph | Merged / floor survivors / served |
|---|---|---|---|---|---|---|
| R region | empty + refusal | 1, no refusal | 1 | 1 | 1 → none | 1 / 1 / 1 |
| R incident | 6,7,8 | 6,7 | 6 | 6 | 6 → 7 | 2 / 2 / 2 |
| D production endpoint | 1 | 2,1 | 1,2 | 2,1 | 1 → none | 2 / 2 / 2 |
| D payroll | empty | 4 | — | 4,3 | none | 2 / 1 / 1 |
| D authentication | 23 | 23,24,25,26,27 | 23,25,24,27 | 25,26,23,27,24 | 23 → none | 5 / 5 / 5 |
| D storage | 24 | 24,23,27,26 | 24,23,27,26 | 27,25,23,24,26 | 24 → none | 5 / 4 / 4 |

Each case has a fresh SQLite backend; D authentication and storage share one. At limit five each direct channel requests 20. The engine takes the first eligible keyword seed, requests one hop, unions IDs and rechecks hydration, scope, filters, quarantine, confidence and optional contest status. None of these rows was removed by eligibility or slot truncation. The controlled bridge and target have no stored vectors by design; FTS remains available. No D case above has graph edges.

At the fixed 2026-01-01 clock all these notes have importance 7, age zero and confidence 1. Linear score before source factors is `0.12 + 0.30/(1+keyword_rank) + 0.45*clamp(1-distance,0,1) + 0.10/hops` (missing terms contribute zero). Multiply session rows 25–27 by 0.4, then every row by 0.8 for agent-attested trust. Each factor also scales the floor (0.18, or 0.15 for durable keyword hits) and best-survivor bar (0.22). All six tops are durable and exceed 0.176. The bar is not applied to the tail.

| Query / ID | Distance | FTS + vector + graph contributions | Raw | Adjusted | Floor | Outcome |
|---|---:|---|---:|---:|---:|---|
| R region 1 | .668217 | .300 + .149302 + 0 | .569302 | .455442 | .120 | forbidden |
| R incident 6 | .273853 | .300 + .326766 + 0 | .746766 | .597413 | .120 | seed |
| R incident 7 | — | 0 + 0 + .100 | .220 | .176 | .144 | bridge |
| R incident 8 | — | 0 + 0 + .050 | .170 | .136 | .144 | **counterfactual only**: not retrieved, would miss floor |
| D endpoint 2 | .562692 | .150 + .196789 + 0 | .466789 | .373431 | .120 | extra |
| D endpoint 1 | .941770 | .300 + .026203 + 0 | .446203 | .356963 | .120 | expected |
| D payroll 4 | .766029 | 0 + .105287 + 0 | .225287 | .180230 | .144 | extra |
| D payroll 3 | .996692 | 0 + .001489 + 0 | .121489 | .097191 | .144 | below floor |
| D auth 23 | .984309 | .300 + .007061 + 0 | .427061 | .341649 | .120 | expected |
| D auth 24 | 1.113711 | .100 + 0 + 0 | .220 | .176000 | .120 | extra |
| D auth 25 | .702799 | .150 + .133740 + 0 | .403740 | .129197 | .0576 | extra |
| D auth 26 | .819845 | 0 + .081070 + 0 | .201070 | .064342 | .0576 | extra |
| D auth 27 | 1.029141 | .075 + 0 + 0 | .195 | .062400 | .0576 | extra |
| D storage 24 | 1.046781 | .300 + 0 + 0 | .420 | .336000 | .120 | expected |
| D storage 23 | .929972 | .150 + .031513 + 0 | .301513 | .241210 | .120 | extra |
| D storage 27 | .741972 | .100 + .116113 + 0 | .336113 | .107556 | .0576 | extra |
| D storage 26 | 1.239754 | .075 + 0 + 0 | .195 | .062400 | .0576 | extra |
| D storage 25 | .911778 | 0 + .039700 + 0 | .159700 | .051104 | .0576 | below floor |

Reconstruction inputs under `crates/`: `rb-eval/src/{coding_memory.rs:326–496,assertion_precision.rs:133–266,replay.rs:104}`, `rb-embed/src/deterministic.rs:23–64`, `rb-store/src/store/core.rs:2001–2232`, `rb-search/src/{merge.rs:74–93,rank.rs:141–191,weights.rs:22–31}`, `rb-engine/src/engine.rs:697–1182`, `rb-types/src/trust_class.rs:146–166`. Reconstruct recorded cosines from the frozen little-endian vectors and deterministic cosines from the existing provider's composed inputs. Use FTS5 porter ranking over each isolated corpus. Verify the predictions against emitted decisions, not by pinning approximate floats as output contracts.

## Goals / Non-Goals

Observe failures without changing any strategy. Do not add a production debug endpoint, query logger, alternate ranker or second model call. Do not equate a recalled ID with delivery, comprehension or answer correctness.

## Decisions

- Add a development-only observer at the existing branch points in `recall_with_status` and the Linear score calculation, not a parallel scorer. Keep the disabled path allocation-free. Separate independent harness probes (including the depth-two topology check) from the actual query. Restrict collection to an explicit allowlist of development fixtures with fixed hashes. No row-level holdout output even on error. Use a versioned side report to keep current JSON consumers stable.
- Join on suite, case, query ordinal and fixture ID, never text. Record a terminal disposition for every seen candidate; mark missing expected IDs as not observed by any channel, not as failed eligibility. Keep unavailable stages explicit. Count only scoped fixture IDs; aggregate excluded foreign rows. Capture effective thresholds, tie order, limit, annotations and refusal reason, not raw memory or vector content.
- Separately exercise `rb-tokens/src/context.rs:179–243` with the same admitted results. Check prepared IDs, duplicate elimination, framing, whole-entry skips, trust and dispute warnings and the presence of discriminating fixture facts. Five dynamic slots do not imply delivery within 600 tokens. The shared path uses `ContextEntry::SUBJECT_CHARS` (80, `rb-types/src/query.rs:114`), not the 200 claimed by the current precision report. Correct that description when implementing. Do not use prose matches as the retrieval oracle.

- Measure final hook preparation through shared hook logic after stable delivery suppression, correction priority, notices and anchor verification. Record final IDs separately from the renderer-only preview, including coverage and staleness changes. Use offline controls for stable overlap followed by drift. Require zero discrepancies with the final prepared frame. No claim of host consumption.
- Request and verify strategy at execution in both replays and the frozen semantic gate. Compare baseline Linear and instrumented Linear now; reject qualification, graph and combined requests until implemented. An unavailable arm, a mismatch or a missing execution receipt invalidates comparison. Semantic splits emit aggregate identity and quality only, never per-row traces.
- Before policy trials register matched-build p50/p95/p99 budgets (maximum 10% increase each over paired baseline), zero added embedding calls and zero added backend calls for qualification, at most one bounded additional request for graph or combined. Reject promotion on any breach or incomplete evidence. Measure disabled tracing separately; no new production policy in this change.

### Reference decisions

Hindsight `fc7ea87f381ddba852e4038da6d8fb1539415ec7`, read-only source comparison. Under `hindsight-system-evals/hindsight_system_evals/`, adapt near-miss dates and dense decoys (`corpus.py:1–17,338–360`), environment and negation contrasts (`recall_capabilities.py:217–233,386–403`) and missing-versus-low-ranked attribution (`retrieval_metrics.py:59–93,214–236`). Retain exact memory IDs rather than word presence, judge scores or document-level deduplication. Under `hindsight-api-slim/`, adapt path budget tests (`tests/test_observation_expansion_scoring.py:180–189`) but reject forced first-item overshoot (`tests/test_fact_budget_selection.py:25–50,64–88`). These are test ideas, not evidence that Rusty Brain improves.

## Risks / Trade-offs

- Instrumentation may change ordering, cost or reads → compare traced and ordinary same-input runs, including call counts, and benchmark with collection off.
- Overfitting → freeze new contrast labels independently before policy trials; no IDs, fixture words, provider names or expected sets as policy inputs. Report positive retention, false admissions, empty-case accuracy and completeness separately by family, never one blended score.

## Migration Plan

Land measurement alone. Preserve the original reports and pass/fail boundaries; require all fourteen phases accounted for, zero unplanned degradation or substitutions and no divergence with tracing enabled. Compare policy branches separately and together against that reference. Disable collection or revert the instrumentation if parity fails; no persistent migration.

### Milestone 2 review order

Review measurement first, then [query support](../2026-12-27-qualify-query-evidence/proposal.md) and [graph evidence](../2026-12-27-bound-two-hop-recall/proposal.md) independently. Before promoting a combination, rerun the same checks on the combined strategy: both suites must satisfy all six cases each, including exact empty sets with healthy reasons, graph attribution and all previous qualifications. Preserve the separate milestone-one oracles rather than changing historical labels. The combined result must meet both proposals' safety, cost and quality gates on the same revision. Do not promote either policy merely because the combined aggregate improves.
