# Tasks

## 1. Isolate the missing path

- [x] 1.1 With `trace-retrieval-evidence`, assert exact recorded `{6,7,8}` and graph-only 8 at distance two in a new development check. Observe baseline `{6,7}` despite the independent positive topology probe. Preserve the original case labels and recording hashes.
- [x] 1.2 Add negative store and engine controls for each removed or reversed edge, generated hints, ambiguous legacy similarity rows, `derived_from`, and a distinct valid direct target. Verify no invalid path attribution, including when the same target has a direct channel.
- [x] 1.3 Add a matrix for excluded seed, bridge and target (scope, state, trust, confidence, filters and contest status). Assert no expansion, ID disclosure or traversal credit through the excluded node. Include a same-namespace endpoint behind a foreign bridge.

## 2. Retrieve and admit separately

- [x] 2.1 Add a consistent path read shared by store, daemon and evaluation backends. Verify both edges and nodes against concurrent changes with a controlled writer; no torn path, no false snapshot and a stable verified control. Fail closed on uncertain origin or failed mandatory filters.
- [x] 2.2 Filter non-ranking edges before limiting four bridges to eight ordered ranking references each (32 total). Verify IDs, order, scores, attribution and truncation unchanged with arbitrary provenance inserts. Check query plans and measured storage work under high fanout separately. Exercise cap boundaries, full windows, diamonds, cycles, reordered inserts and minimum distance before hydration.
- [x] 2.3 First trace discovery without returning or crediting endpoints. Then require independent query qualification in a separate verified trial, at most one extra result. Contrast topology-matched relevant and irrelevant chains, withheld and ambiguous paths. Record true score and floor. Reject any unrelated admission, missing support, cost breach or lost warning.
- [x] 2.4 Verify no extra request for full slots, absent seed, archived-only searches or RRF; otherwise cap the addition at one backend request and zero extra embeddings. Test direct and first-hop precedence, annotation parity and one credit per served ID in daemon and engine callers.

## 3. Evaluate release eligibility

- [x] 3.1 Verify exact `{6,7,8}` with 8 graph-only at distance two, `{4,5}` with 4 direct and 5 graph-only at distance one, and `{2,3}` with each ID independently retrieved by a direct channel. Keep 4/4 recorded and 3/3 deterministic required cases and no new diagnostic failures. Update current capability reporting in `rb-eval/src/coding_memory.rs` only on demonstrated support; preserve historical reports.
- [x] 3.2 Compare normal, graph-only enhancement and combined qualification strategies when available. Require zero negative-control expansions and no missing warnings. Publish counts, request cost, examined rows and paired p50/p95/p99 for sparse and hub fixtures; reject any budget breach.
- [x] 3.3 Run affected store, engine, backend, daemon and evaluation tests plus the frozen semantic gate. Require the unchanged floors, no absolute recall@5/MRR/nDCG loss above 0.01 per split and zero substitutions/degradation. Record aggregate-only holdout and retain the baseline if evidence is incomplete or fails.

**Evaluation complete; promotion rejected.** [Measured results](../../../../docs/eval/assertion-precision.md#milestone-23-bounded-graph-evidence): 8 discovered, not independently supported or credited. The exact recorded gate, storage and latency budgets failed. Combined also failed the quality gates. Preserve depth-one production recall; do not treat this checklist as a capability pass.
