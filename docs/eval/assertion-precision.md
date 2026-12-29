# Assertion-grade retrieval precision (task #1218)

**Required exact-ID gate met.** The gate has three fixed cases:
`supersede-chain`, `five-slot-budget`, and `namespace-selection`. All three pass
through the production retrieval path. The unchanged budget fixture is the sole
demonstrated baseline-red/post-fix-green case; supersede and namespace were
already green and remain regressions rather than manufactured baseline defects.

The broader capability score remains honestly **3/6** (`score = 0.5`):
hard-negative admission and topic-drift cases are still red, are emitted in the
same report, and set `all_cases_passed = false`. They are not averaged into the
required gate and are not silently called passing.

**No LLM or model judge is used.** No answer generation, prose/file substring
matching, remote API, model download, or external service participates in the
gate. Expected memory ID sets are fixed, locally authored labels, not inferred
from retrieval output. This is a bounded retrieval assertion, not semantic
quality or agent task-success evidence.

## Milestone 1: trustworthy memory

Use the [October development recording](2026-10-13-coding-memory-baseline.md)
([historical JSON](2026-10-13-coding-memory-results.json)) unchanged. The commands
below supersede its manual replay instructions. Never regenerate vectors or write
new results over historical reports. From the repository root, with dependencies
cached, run:

```sh
cargo test --offline --locked -p rb-eval --lib coding_memory
cargo test --offline --locked -p rb-eval --test coding_memory -- --nocapture
cargo run --offline --locked -q -p rb-eval --bin coding-memory
cargo test --offline --locked -p rb-eval --test assertion_precision --test assertion_precision_baseline
cargo run --offline --locked -q -p rb-eval --bin assertion-precision
cargo test --offline --locked -p rb-eval --test semantic_gate missing_development_query_counts_degradation_without_fallback -- --exact
cargo test --offline --locked -p rb-eval --test semantic_gate production_embedding_linear_gate_passes_goldens_and_untouched_holdout -- --exact --nocapture
```

**`replay_coding_memory_recorded_vectors` is the recorded gate.** The schema 1
`coding-memory` binary exits 0 for a completed report, including misses, or 2
for execution errors. Schema 2 `assertion-precision` exits 0/1/2 for required
pass/required failure/execution error. Check nonzero execution counts. A missing,
duplicated or skipped case or phase, invalid input, degradation or substitution
invalidates ordinary replay, including diagnostics. Only deliberate failure
controls may fail as specified. Record the revision, input hashes, commands,
required and diagnostic counts separately, per-query development differences,
errors and limitations on the same integrated revision. No averaging across
checks; no live provider, model download, agent, production store or judge.

Reviewed SHA-256 inputs at `b5a63ac`:

- `coding_memory.json`: `42320615cbd5f781d0a7ffb531526b88813c89332a143928890414d910c7de80`.
- `coding-memory-all-MiniLM-L6-v2.json`: `489511cb2abf0a3ee9d8107a805efb86209340b765be6e7ea40fedebc2f73e79` (19 strict document/query inputs, `all-MiniLM-L6-v2`, 384 dimensions).
- `assertion_precision.json`: `daf37ec3ca9aa76c350ed313655cc310add3ef54ef316e795ffd0e9343fe61e6` (deterministic, 32 dimensions, nonsemantic).

Recorded development replay at `b5a63ac`: **4/4 required, 0/2 diagnostic**
(4/6 observed, not a threshold). Seven queries, five slots each, fixed clock
`2026-01-01T00:00:00Z`. Numbers below abbreviate full UUIDs with prefix
`12470000-0000-4000-8000-` and twelve decimal digits. Require exact sets,
no duplicates, no abstention on positives and no unlisted contested IDs.

| Case | Contract | Baseline observation |
|---|---|---|
| `indexed-decision-and-incident` | Required: 2, 3 both directly available and attributed | Pass; not multihop |
| `controlled-one-hop-incident` | Required: keyword seed 4, incident 5 graph-only at distance one | Pass |
| `current-and-prior-decision` | Required: active 10, never 9; untruncated history 9 archived, 10 current | Both pass |
| `near-identical-conflicting-instructions` | Required: 11 and 12 both contested, never 13 | Pass |
| `unanswered-deployment-region` | Diagnostic: empty with explicit abstention, never 1 | Miss: 1 at 0.455442, no reason |
| `controlled-two-hop-incident` | Diagnostic: keyword seed 6, bridge 7, target 8 only at distance two | Miss: 8 absent |

Both graph experiments require verified distance and no direct leakage even on
a miss. Missing stored vectors for graph-only notes are deliberate, not missing
recordings. History is a retained timeline, not an as-of query. Separately the
synthetic baseline passed 3/3 required (supersession, budget, namespace) and
0/3 diagnostics (environment, unknown payroll policy, sequential topic drift).
These are exact-set checks, not reason-bearing daemon tests. Keep the independent
Linear semantic floors for 205 memories, 72 goldens and 20 aggregate-only
holdout queries; require zero degraded outcomes and zero query substitutions.
Never publish per-query holdout data. Timing is descriptive. None of these
counts grades answers, patches or performance relative to another system.

### Required product evidence (not established by replay)

Each row needs its owner's focused offline tests on the same revision. A skipped,
missing, zero-match or failing required check blocks acceptance.

| Boundary | Required evidence |
|---|---|
| 0.1 Backup | CLI and store: independent >1,000-ID set and oversized content from one committed generation under writes; interrupted publication, private output, zero retention refusal and safe rotation across namespaces/stores. |
| 0.2 Recovery | Restart the large captured snapshot. Compare IDs, timestamps, confidence, trust, curation, origin, restrictions, anchors/hashes, keys, links, lineage, reviews, receipts and visibility. Check empty and compatible populated targets, identical replay, mixed conflict, corruption, rollback and separate legacy import. |
| 0.3 Abstention | Real startup with and without config, socket and enabled HTTP: answerable and weak admitted candidates, omitted/positive/disabled/invalid settings, candidate restored when disabled, degraded outage distinct from abstention. |
| 0.4 Duplicates | Writer and stale-plan transaction race, conflicting pairs in both orientations, scope, curated and linked evidence, snoozed anchor/dependency protections, safe survivor and receipt replay. |
| 0.5 Purge | Store and wire: archive versus logical deletion, indexes and dependent visibility, blocked checkpoint, pending cleanup, restart and retry without resurrection. No forensic erasure claim. |
| 0.6 Capture | Claude Code and OMP adapters and real hooks: host lookalikes, generated/inherited/injected noise, redaction, interrupted/repeated checkpoints, stable IDs, changed predecessor, no empty replacement, validated reads and fresh delivery. Sanitized `session_replay` is separate. |
| 0.7 Audit | Stable control and synchronized writer between reads: returned IDs and fingerprint match the observed state or the report explicitly declines reproducibility. A later corpus read is insufficient. |

### Ranked recall audit (0.7)

Run the checks separately from quality replay:

```sh
cargo test --offline --locked -p rb-store --lib recall_revision
cargo test --offline --locked -p rb-engine --lib recall_audit
cargo test --offline --locked -p rb-daemon --lib --test daemon_e2e --test http_e2e recall_audit
cargo test --offline --locked -p rb-eval --test filtered_recall
cargo test --offline --locked -p rb-proto -p rb-mcp --lib recall_audit
cargo test --offline --locked -p rb-daemon --lib ranked_probe_measurement -- --ignored --nocapture
```

The local comparison below used the pre-audit implementation and the upgraded
implementation in the Milestone 1 tree based on `b5a63ac`. One debug process
per column, fresh temporary SQLite database, two readers, deterministic
8-dimensional provider, project `measure`, ranking clock 1800000000, limit 3.
Each of 32 rounds wrote a local note, refreshed its vector, submitted feedback
and an anchor observation, wrote a foreign note, then ran one stable query.
Cold time includes migrations and pool startup. File sizes are before shutdown;
WAL reuse makes these **not** cumulative write volume. Peak RSS is from
`/usr/bin/time -l` on the isolated test executable. These small local samples
include concurrent development changes; they are observations, not an isolated
cost attribution or a latency target.

| Measurement | Before | Upgraded |
|---|---:|---:|
| Cold open (ms) | 18.16 | 23.75 |
| Recall p50 / p95 (ms) | 0.824 / 1.003 | 0.941 / 1.396 |
| Five-write batch p50 / p95 (ms) | 0.798 / 1.091 | 0.759 / 1.321 |
| Writer operations | 160 | 160 |
| Reader acquisitions / saturated | 256 / 0 | 288 / 0 |
| DB / WAL bytes | 270336 / 4124152 | 278528 / 4120032 |
| Peak RSS bytes | 17121280 | 17629184 |
| Stable snapshots | 32/32 post-read only | 32/32 verified |

Separate upgraded controls, verified/total: 0/7 during forced commits (two
vector replacements, two final dispute changes and three foreign writes),
0/2 after revision exhaustion, 0/1 with the only reader held at close, and
0/6 with the singleton removed (hit and refusal over UDS, HTTP shortcut and
HTTP ops). No search failures or foreign hits in
these cases. An in-flight probe timed out without releasing its reader early;
the next quiescent read verified. The degraded engine control verified 1/1
when stable and 0/1 during change. Degraded reads do not establish vector
coverage. Endpoint-fault controls used one embedding per query and preserved
IDs, scores, channels, refusal reasons and one access per served ID, none
when withheld. An omission is **unverified**, not a successful abstention,
provider recovery or evidence of exact replay.

### Focused operator and interface checks

Use the same checkout as the offline gate above. Build the CLI and hook binaries
in the same Cargo target directory for the OMP callback test. The
[Milestone 1 evidence record](../plans/2026-12-24-trustworthy-memory.md)
separates required outcomes, diagnostic misses and the limits of the fixtures.

```sh
cargo test --offline --locked -p rb-store --lib -- store::snapshot:: store::recovery:: reembed namespace_stats purged_supersede_target recall_revision
cargo test --offline --locked -p rb-store --test reembed_guard --test migration_reproducibility
cargo test --offline --locked -p rusty-brain --lib -- backup::tests export::tests
cargo test --offline --locked -p rusty-brain --test snapshot --test evidence_lifecycle
cargo test --offline --locked -p rusty-brain --test end_to_end --test config_e2e --test mcp_e2e -- backup_ restore abstain_threshold retry_cleanup review_flow dependency_review mcp_adapter mcp_remember
cargo test --offline --locked -p rb-config --lib abstain
cargo test --offline --locked -p rb-engine --lib -- recall_audit abstain duplicate hook_write reembed near_dup pending_dependency_review
cargo test --offline --locked -p rb-proto -p rb-mcp --lib -- recall_audit retry_cleanup forget_ abstain dependency_review typed_wrappers_return_domain_types every_response_variant_round_trips
cargo test --offline --locked -p rb-daemon --lib --test daemon_e2e --test http_e2e -- abstain_threshold recall_audit retry_cleanup dependency_review retention_ scrub_over_the_wire review_ hook_ choice_key_hook consolidation reembed unkeyed_hook audit_probe automatic_duplicate near_dup database_admission stats_over_the_wire
cargo test --offline --locked -p rb-store --lib -- hook_and_consolidation_preserve_pending_drift snoozed stale_plan policy_merge purge_warning unkeyed_hook purge_ hard_sweep duplicate near_dup review_merge pending_dependency_review protected_tag_unicode undefined_distances retention_ scrub_ hard_checkpoint keyed_neighbors
cargo test --offline --locked -p rb-hooks --bin rusty-brain-hooks --test integration -- capture:: scratch:: transcript:: fold lookup checkpoint summary_admission abstain fact_retry
cargo test --offline --locked -p rb-agents --lib -- daemon:: omp:: claude_code::
cargo test --offline --locked -p rb-agents --test cross_adapter
cargo test --offline --locked -p rb-install --test e2e -- role_aware_native_folds large_claude_transcript omp_recalls_captured_decision
bun test scripts/tests/omp-extension.test.ts
cargo build --offline --locked -p rb-hooks -p rusty-brain --bins
bun crates/rb-install/tests/omp_capture.ts "${CARGO_TARGET_DIR:-target}/debug/rusty-brain" "${CARGO_TARGET_DIR:-target}/debug/rusty-brain-hooks"
```

### Fresh-session delivery (0.6)

```sh
cargo test --offline --locked -p rusty-brain --test evidence_lifecycle session_summary_reaffirms_file_then_flags_superseded_source -- --exact
cargo test --offline --locked -p rb-eval --test session_replay
```

The first selector must run one test. It uses a temporary repository, HOME,
SQLite store and daemon, not a live host. **Stored** means the CLI can read
the hook summary ID, its `invoice.rs` anchor and its `DerivedFrom` link to the
prior source ID. An unrelated tracked edit must leave the anchor clean. A
relevant edit triggers review; keeping it reaffirms the hash. Superseding the
source then triggers dependency review, not fresh file drift.

**Retrieved** means CLI recall returns both current IDs with the expected trust
and dependency flags. This separate check runs after the hook so it cannot prime
the fresh prompt. **Delivered** here means the fresh session's actual
`UserPromptSubmit` reply carries exactly two full handles in bounded, untrusted
`additionalContext`: the replacement ID (CLI, `human_confirmed`, decimal rule)
and the summary ID (Claude Code hook, `agent_attested`, `invoice.rs`,
`[dependency-review]`). Only the summary gets the warning. Neither the prior
source ID nor its integer-cents rule may appear. The IDs come from the write
and list receipts, not the prompt. This checks the returned context, not host
consumption or an agent's answer or patch. The second command checks sanitized
replay data, not real host behavior.

## Milestone 2 closeout

The [trace contract](../../openspec/specs/retrieval-evidence-tracing/spec.md)
explains what was measured. The [qualification](../../openspec/specs/query-evidence-qualification/spec.md)
and [graph](../../openspec/specs/bounded-graph-evidence/spec.md) criteria describe
what a candidate must demonstrate, not what the shipped engine guarantees.

**Keep one-hop Linear.** No experimental strategy met all promotion gates.
The required regressions passed on stock Linear (4/4 recorded, 3/3 deterministic),
but all five diagnostic cases still failed across six ranked questions.

- [M2.1 — Trace parity](#milestone-21-paired-development-evidence). Ordinary and
  traced Linear agreed on all 14 phases. All 29 served IDs reached fresh frames,
  but previews cut two labeled phrases short. Preparation does not establish
  host consumption or answer quality.
- [M2.2 — Reject query qualification](#milestone-22-query-evidence-qualification).
  Joint corrected all five targeted questions, not the two-hop miss. It retained
  every contrast positive but returned extra IDs: only 38/46 development and
  25/34 confirmation turns were exact. Three development turns added backend
  calls where none were allowed. Only 3/4 intended confirmation controls were
  vector-only; a revised rule needs fresh independent confirmation.
- [M2.3 — Reject two-hop admission](#milestone-23-bounded-graph-evidence).
  Unlike stock Linear, the trials discovered ID 8, but none established enough
  support to serve or credit it. Graph admission preserved semantic scores,
  but those splits do not test reachability. Even within the one-extra-request allowance,
  excluded links increased SQLite work and controlled fanout exceeded latency limits.

Joint and the combined strategy each lost more than 0.01 on every semantic
metric on both splits, fell below 0.80 holdout recall@5 and exceeded the 10%
paired latency allowance. The quality losses alone rule both out. Holdout
results are aggregate only; local timings are not service guarantees.

## Milestone 2.1: paired development evidence

```sh
cargo run --offline --locked -q -p rb-eval --bin retrieval-evidence
cargo test --offline --locked -p rb-eval --test retrieval_evidence
cargo test --offline --locked -p rb-hooks --bin rusty-brain-hooks -- fresh_replay delivered_hit
```

The first command writes a versioned JSON side report to stdout. It takes **no arguments**. Only the three reviewed development hashes above are accepted; no database, alternate recording, input text or holdout selector. The `run` timestamp identifies the invocation, not the fixed fixture clock. Join by suite, case, zero-based ordinal and fixture ID. This is not a production tracing interface. Errors exit 2 without a partial report. A completed comparison exits 0 even when capability diagnostics miss. Use the existing required gates as well.

Each arm starts from fresh SQLite stores; questions in one case share a store. The requested strategy is checked against the rank dispatch and observer receipt. The stock semantic gate accepts ordinary Linear, not detailed observation. `retrieval-evidence` compares only ordinary and instrumented Linear. Use `query-qualification` for qualification trials and `bounded-graph` for graph and combined trials. Traces contain channel positions (zero-based), actual weighted terms, source factors, order, effective thresholds where evaluated, disposition and accepted credit. `null` means unobserved, not zero. `not_retrieved` is separate from a floor rejection. Independent recorded-suite probes cost six embedding calls and 16 backend operations **per arm**, outside the ranked calls; they never count as traversal. Backend counts are bridge operations, not SQL statement counts.

### Development observations

Against the unchanged Milestone 1 inputs, all 14 phases agreed between ordinary and instrumented Linear, including history state, ordered hits, scores, channel signals, warnings, snapshot availability, refusals, calls, credits and preparation. All 13 ranked snapshots were available. No execution failures, duplicates, substitutions, degraded queries, contested-label discrepancies or additional embeddings. The five diagnostic misses are unchanged.

| Suite | Required / diagnostic passed | Missing / extra / forbidden IDs | Missed refusals | Ranked calls / backend operations / credits | Prepared IDs / visible fact labels |
|---|---|---|---:|---|---|
| Recorded MiniLM | 4 of 4 / 0 of 2 | 1 / 1 / 1 | 1 | 6 / 60 / 10 | 10 / 8 |
| Deterministic | 3 of 3 / 0 of 3 | 0 / 9 / 0 | 1 | 7 / 68 / 19 | 19 / 19 |

Forbidden is a subset of extra. One recorded phase is explicit history (one backend operation, no scoring, embedding, preparation or credit). Across the two suites, 37 candidate observations ended in 29 served, two below-floor and six scored but not tested against the floor after slots filled. For the six diagnostic questions all 17 observed rows agreed with the discovery reconstruction within 0.000001 for each applicable distance, weighted channel term, raw and adjusted score and floor. All six top bars were 0.176. The recorded resolution ending in 8 was absent at discovery: requested depth one, separate probe depth two. Its 0.136 score versus a 0.144 floor was a prediction in M2.1, not a rejection by stock Linear. [M2.3 measured both](#what-the-path-established) in a separate trial.

`renderer` is direct admission; `hook` is fresh-turn preparation with no prior ledger or working directory. Both use the shared 600-token frame. No whole row was dropped here, but the 80-character preview cut off the complete `unbounded queue` phrase (recorded 3) and the end of `do not enable automatic retries for payment writes` (recorded 12). Both disputed IDs retained their warning. `visible_facts` is a conservative check for the complete labeled phrase on that ID's own line, **not** a relevance verdict or proof a host read it. Separate offline hook tests compare actual final frames, including refusal notices and a previously covered result suppressed until a changed anchor restores it first with a stale warning.

Disabled-path timing: ten alternating pairs after one warm-up pair, same local debug profile, pre-change `71daaf2` versus M2.1, whole process including startup, SQLite setup and JSON. Median recorded replay 48.75 → 49.16 ms; deterministic 46.46 → 46.09 ms. These small samples describe overhead, not a production performance guarantee. The frozen gate retained golden recall@5/MRR/nDCG 0.962963/0.983796/0.953734 and aggregate-only holdout 0.975000/0.950000/0.949753, with no degradation or query substitution.

## Milestone 2.2: query evidence qualification

**Decision: reject the candidate; keep stock Linear.** The trial corrected the five motivating questions but failed independent precision, cost and semantic retention. No ranking switch, second model, wire change or persistent migration. These measurements are about evidence selection, not answer accuracy.

```sh
cargo run --offline --locked -q -p rb-eval --bin query-qualification > qualification.json
```

Exit 0 means the offline gates passed, not authorization to deploy. Exit 1 emits a complete negative result (the expected decision for this rule). Exit 2 means invalid arguments or incomplete execution, with no partial evidence. No user data or recording overrides. Compare `baseline` and `trials` by case/ordinal, and the two contrast partitions by subject, facet, order and swapped provenance. Each question reports the actual IDs in order, exact label errors, refusal, channel and credit evidence. The semantic section contains aggregates only.

### Frozen experiment

From `30d7868`, M2.1 inputs and thresholds unchanged. New labeled inputs in `crates/rb-eval/fixtures/qualification/`, SHA-256 before trials: development `00632ede4b6052fc16e16ec92d8fb006d4eab5a91caebe9869948303a275969a`, confirmation `f03a3c594325d367e9ed16d2070eb9aa7f055f56a101df85475117a987653044`. Their subjects, texts, queries and IDs are disjoint. Repeats of the original topic pair are a separate development diagnostic included in development totals. Reused golden vectors are **not** independent of the golden suite. No holdout rows were used to design policy.

Selected **Joint, retain uncertainty** before confirmation, not the best arm in hindsight. In the `eval-trace` build only, test eligible Linear candidates before slots. Compare numeric values and modifiers witnessed next to a common term, check interrogative focus and coverage relative to the strongest compatible row, and avoid exclusive matching on compounds/comparisons. Query and content scans stop at 512/2048 bytes and 32/128 terms. Graph-only hits inherit the eligible seed's support and require its floor. A denied candidate receives neither a slot nor credit. If all eligible evidence is denied, `below_threshold` takes precedence over incidental filter drops, but not `degraded_backend`. The existing best-survivor bar still applies; zero disables only that bar.

Vector-only cosine before priors: below 0.24 unsupported, 0.24 to below 0.38 uncertain, otherwise supported. The recorded development paraphrase (grade 3) and decoy measured 0.246313 and 0.202191; unrelated deterministic neighbors reached 0.379111. This overlap makes the brackets experimental, not calibrated. Exact query and composed document keys, strict input kinds and actual channels matter: the no-overlap development positive was vector-only; the weaker grade-1 confirmation positive also hit FTS despite no shared literal token. Only 3/4 intended vector-only controls in confirmation qualified. Do not count that positive as independent vector-only proof.

### Measured outcomes

On the original suites, isolate qualifier/property/vector and then combine. Counts below cover ranked questions; explicit history stayed identical. The unobserved two-hop ID is one additional missing ID in every arm, not an M2.2 success.

| Arm | Exact targets / 5 | Healthy refusals / 2 | Retained baseline positives / 19 | Extra IDs | Recorded required / 4 | Synthetic required / 3 |
|---|---:|---:|---:|---:|---:|---:|
| Linear | 0 | 0 | 19 | 10 | 4 | 3 |
| Qualifier | 1 | 0 | 19 | 7 | 4 | 3 |
| Property | 3 | 1 | 19 | 2 | 4 | 3 |
| Vector | 1 | 1 | 19 | 8 | 4 | 3 |
| Joint | 5 | 2 | 19 | 0 | 4 | 3 |
| Reject uncertain | 5 | 2 | 16 | 0 | 2 | 3 |

Joint refused region and payroll without credit; the remaining targets returned only deterministic IDs 1, 23 and 24 respectively (suffix convention in the baseline). Both contested warnings and the five deployment requirements reached fresh frames; the two M2.1 preview limitations remain. Ranked provider calls stayed at 13, backend calls fell from 128 to 122 and credits from 29 to 19. No unexpected degradation, substitutions, duplicate IDs or lost ranked snapshots.

| Partition / arm | Exact turns | Positive IDs retained | Extra IDs | Healthy refusals | Turns over backend budget |
|---|---:|---:|---:|---:|---:|
| Development / Linear | 4/46 | 35/38 | 99 | 0/10 | 0 |
| Development / Joint | 38/46 | 38/38 | 11 | 4/10 | 3 |
| Development / reject uncertain | 40/46 | 30/38 | 0 | 10/10 | 3 |
| Confirmation / Linear | 8/34 | 26/26 | 62 | 3/10 | 0 |
| Confirmation / Joint | 25/34 | 26/26 | 15 | 4/10 | 0 |
| Confirmation / reject uncertain | 26/34 | 16/26 | 0 | 10/10 | 0 |

Counts include repeated turns, not independent samples. Joint's development extras were on Lark conflict, Fir explanation, Moss unrelated (both provenances), Pipit missing and all three Orchard contrasts. Confirmation extras occurred on Tundra missing/unrelated, Harbor east/reversed/conflict, Dune explanation, Otter unrelated (both provenances) and Birch missing. Rejecting uncertainty lost seven property positives and the recorded paraphrase in development, then ten property positives in confirmation. No loss under Joint. No threshold selection from these results.

For each of isolated, forward and reverse turns, stock authentication/storage returned `[23,24,25,26,27]` / `[24,23,27,26]`; swapping provenance gave `[25,26,23,24,27]` / `[]` (`below_threshold`). Joint returned `[23]` / `[24]` for every order and both provenances. The three swapped storage turns went from refusal to one served answer; annotation and credit raised backend operations from 8 to 10. That still breaches the zero-added-call rule.

### Transport scope

`recall_delivery_` tests use **stock** Linear on a shared offline dispute through UDS, HTTP `/recall` and `/ops`, CLI, stdio MCP and prompt hooks. They check refusal, empty outage, useful lexical fallback, contested and dependency warnings, withheld evidence and persisted access counts after shutdown. A hook displays the fallback evidence, not a degradation bit. The opt-in policy runs inside the evaluation engine, **not** inside those daemons; shared preparation checks the candidate's fresh frames separately. This is a compatibility check, not a production rollout.

### Matched semantic gate

One local debug run, same pinned clock, strict all-MiniLM-L6-v2 replay and `semantic_gate.json` locks, fresh 205-memory stores. No per-row holdout diagnostics. Latencies are recall microseconds; small samples, not service percentiles. No embedding errors, substitutions or degraded queries; equal total embedding/backend calls including ingest per pair (277/1557 and 225/1037).

| Split / arm | Recall@5 | MRR | nDCG@5 | p50 | p95 | p99 |
|---|---:|---:|---:|---:|---:|---:|
| Golden 72 / Linear | 0.962963 | 0.983796 | 0.953734 | 1959 | 2066 | 2116 |
| Golden 72 / Joint | 0.821759 | 0.972222 | 0.887413 | 2358 | 2595 | 2699 |
| Holdout 20 / Linear | 0.975000 | 0.950000 | 0.949753 | 2014 | 2236 | 2297 |
| Holdout 20 / Joint | 0.750000 | 0.825000 | 0.792905 | 2398 | 2652 | 2684 |

All six quality losses exceeded 0.01. Holdout recall also fell below 0.80. Each measured percentile exceeded its paired 10% allowance. Reject the policy even without the latency evidence. A revised rule requires fresh independent confirmation, **not** tuning against these exposed controls.

## Milestone 2.3: bounded graph evidence

**Decision: reject promotion.** The extension found the missing incident but did not establish independent support for serving it. Excluded links also increased storage work. Keep one-hop production Linear, the original `coding-memory` verdict and the separate graph browser unchanged.

```sh
cargo run --offline --locked -q -p rb-eval --bin bounded-graph > graph.json
cargo test --offline --locked -p rb-store --lib provenance_fanout_measures_one_hop_and_added_work_separately -- --nocapture
cargo test --offline --locked -p rb-eval --test semantic_gate graph_gate_diagnostic -- --ignored --exact --nocapture
```

The first command takes no arguments. Exit 1 with a complete report means rejection, 2 means invalid inputs, incomplete comparison or output error. Exit 0 would mean the gates passed, not authorization to deploy. Inputs are the hash-locked M2.1 replays, frozen M2.2 contrasts and aggregate-only semantic splits. `baseline` is traced Linear checked against ordinary Linear. `graph: discover` only observes, `graph: admit` tests independent support, and `combined` applies the same rule after M2.2 Joint. First-pass candidates and `trace.expansion` are separate. No selection from holdout results.

### What the path established

Both directed references must be present at the opening generation in one SQLite read, with a matching latest link event. Generated hints, ambiguous similarity or unknown reasons and provenance links cannot establish a path. All three nodes must pass the active, scoped request including contest selection. The trial removes raw outgoing links from its result notes; it does not change production payloads. A changed generation prevents certification and discards the pending addition before access credit. The daemon tests use its actual read pool and buffered writer, not a new public switch.

After ordinary admission, at most four served bridges contribute eight ordered references each. Excluded nodes consume their position, not a replacement. The frozen lexical experiment requires at least two distinct meaningful terms on the seed, the last requested term on the target and a separate topic shared by bridge and target. When paths converge, any eligible bridge can supply that topic; the endpoint is hydrated, ranked and credited at most once. Competing supported endpoints or a potentially incomplete window prevent admission. Discovery and truncated windows do not assess support. This is a narrow hypothesis for noun phrases, not general entailment.

The recorded `Admissionlock` query supplies only a subject. All trials actually discovered 8 at distance two without FTS or vector attribution. Its measured score was **0.136**, ordinary floor **0.144**. None served or credited 8; `{6,7}` still fails `{6,7,8}`. All preserved `{4,5}` (5 graph-only at one hop) and `{2,3}` (both direct), 4/4 recorded and 3/3 deterministic required cases. No new diagnostic failures, duplicate IDs or lost dispute markers. One explicit history phase stayed unchanged.

| 13 ranked questions | Exact | Missing / extra IDs | Backend calls | Embeddings | Credits |
|---|---:|---:|---:|---:|---:|
| Linear | 7 | 1 / 10 | 128 | 13 | 29 |
| Discovery | 7 | 1 / 10 | 131 | 13 | 29 |
| Admission | 7 | 1 / 10 | 131 | 13 | 29 |
| Combined | 12 | 1 / 0 | 125 | 13 | 19 |

Each trial made three path requests, examining one qualifying reference in total. Combined kept Joint's two healthy refusals but repeated its contrast failures: 38/46 exact development, 25/34 confirmation, 11/15 extra IDs respectively. No paths exist in these contrasts. All three swapped storage turns still exceeded the call budget.

### Controlled fanout and work

Local debug run, four warm-ups and 100 timed recalls per arm, rotating start order, fresh in-memory stores per arm. Deterministic vector only on the seed; weak eligible keyword matches fill the 16-candidate window without filling the four output slots. These are capacity controls, not natural semantic hits. The positive used a requested rollback and a shared canary topic. The additional hit was credited only on admission. All 11 scenarios passed their behavioral controls, with zero false additions, missing dependency warnings or durable credit mismatches. A 64-reference bridge charged eight, reported truncation and added nothing. Each measured path cost one extra backend operation (10 → 11), no extra embedding. The 10% latency ceiling applies separately to p50, p95 and p99.

| Traced recall, µs (p50 / p95 / p99) | Sparse | Same graph + 128 provenance links | 64 references |
|---|---|---|---|
| Linear | 598 / 633 / 776 | 831 / 883 / 918 | 676 / 750 / 793 |
| Discovery | 733 / 786 / 874 | 966 / 1090 / 1179 | 972 / 1028 / 1140 |
| Admission | 743 / 821 / 948 | 970 / 1050 / 1123 | 975 / 1021 / 1141 |
| Combined | 772 / 828 / 933 | 1005 / 1064 / 1257 | 1009 / 1053 / 1084 |

The sparse and provenance-heavy windows returned the same one ranking edge but consumed 104 and 744 SQLite VM steps. The separate store probe inserts provenance **after** the reference on both sources, exercising the history lookup too. `EXPLAIN QUERY PLAN` shows a keyed first edge, a source-only primary-key range for the window and `idx_oplog_memory_seq` for link history. Neither source scan hits its limit. Key counts below are counted full ranges, not VM steps or a hardware row counter. The one-hop column measures only the existing walk, not all baseline hydration.

| Excluded links per source | Link keys per source | One-hop VM steps (1 statement) | Added read VM steps (12 statements) | Window VM steps within added read |
|---:|---:|---:|---:|---:|
| 0 | 1 | 98 | 501 | 103 |
| 32 | 33 | 226 | 2037 | 935 |
| 512 | 513 | 2146 | 25077 | 13415 |

The cap bounds candidates, **not indexed work**. A future storage change would need a separate review covering both directed-edge filtering and origin lookup. No migration here.

### Matched semantic replay

Same locked 205-memory replay, fresh stores per pair, no per-query holdout output, substitutions, embedding errors, unverified queries or degradation. Equal embeddings (277 golden, 225 holdout including ingest). No graph-only increase in aggregate backend calls; combined added one on golden. These splits do not establish graph reachability. Combined failed the 0.01 maximum quality-loss bound on all three metrics in both splits and the 0.80 holdout recall floor. Timings are descriptive, not service percentiles.

| Split / arm | Recall@5 | MRR | nDCG@5 | p50 / p95 / p99 µs |
|---|---:|---:|---:|---|
| Golden 72 / Linear | 0.962963 | 0.983796 | 0.953734 | 1867 / 1980 / 2355 |
| Golden / Admission | 0.962963 | 0.983796 | 0.953734 | 1833 / 1958 / 2235 |
| Holdout 20 / Linear | 0.975000 | 0.950000 | 0.949753 | 1906 / 2109 / 2218 |
| Holdout / Admission | 0.975000 | 0.950000 | 0.949753 | 1915 / 2118 / 2165 |
| Golden 72 / Linear | 0.962963 | 0.983796 | 0.953734 | 1867 / 2107 / 2226 |
| Golden / Combined | 0.821759 | 0.972222 | 0.887413 | 2220 / 2344 / 2423 |
| Holdout 20 / Linear | 0.975000 | 0.950000 | 0.949753 | 1867 / 2105 / 2128 |
| Holdout / Combined | 0.750000 | 0.825000 | 0.792905 | 2263 / 2555 / 2576 |

## Run offline

From the repository root (with the locked Rust dependencies already cached):

```bash
# JSON to stdout on either a passing or an unmet required gate.
cargo run --offline --locked --quiet -p rb-eval --bin assertion-precision \
  > /tmp/assertion-precision.json
# Exit: 0 = all required cases pass; 1 = a required case fails; 2 = execution/report error.

# Instrument correctness, deliberately independent of capability success:
cargo test --offline --locked -p rb-eval --test assertion_precision

# Required exact-ID regressions (budget plus supersede/namespace invariants):
cargo test --offline --locked -p rb-eval --test assertion_precision_baseline

# Opt-in unresolved hard-negative and topic-drift probes:
cargo test --offline --locked -p rb-eval --test assertion_precision_baseline \
  -- --ignored --nocapture --test-threads=1

# Entire eval crate, not the entire workspace:
cargo test --offline --locked -p rb-eval
```

The executable accepts no configuration for expectations or scoring thresholds.
Do not swallow exit 1 or call a successful instrument test a passing capability
score. Dependency caching is a build prerequisite; the resulting executable has
no network/model/provider requirement. It does not start the daemon or touch the
user's memory database.

### Local report trust boundary

The scorecard must generate its assertion report by executing the just-built
`assertion-precision` binary in the same job. Do not substitute a downloaded,
cached, or hand-authored report. `scorecard-controls.py assertion-gate` checks
schema and internal exact-ID consistency; it does not authenticate the producer
or independently replay retrieval. The fixture and report SHA-256 values are
provenance identifiers, not signatures or comparisons against trusted digests.
The build, checkout, executable, and local artifact directory therefore remain
inside the trusted job boundary.

## Frozen corpus and criterion

[`assertion_precision.json`](../../crates/rb-eval/fixtures/assertion_precision.json)
contains 27 fictional beliefs, six independently seeded cases, and seven queries.
Each belief has an explicit UUID, namespace, content, importance, and optional
session provenance. Each query has an explicit expected UUID set and five-result
limit. Cases reset storage; sequential queries inside the topic-drift case share
one store. The clock is pinned to `2026-01-01T00:00:00Z`.

Each case declares `gate_required`. The required set is fixed to the revised
ticket gate (budget eviction plus the supersede and namespace regressions);
hard-negative and topic-drift cases remain scored, visible investigation cases.

- A query passes only when **returned ID set == expected ID set**, with no duplicate
  returned IDs. One extra memory fails even when every expected memory is present.
- Empty expected sets require empty output. Missing expected IDs fail too.
- Returned IDs are taken directly from engine results, with no fixture-key lookup
  that might silently discard an unknown/extra ID.
- A case passes only when **every** query in that case passes.
- The all-case score is `fully passing cases / total cases`, not mean per-query
  recall. The required gate is separately `passed required cases == required
  cases`, with at least one required case. Neither calculation grants partial
  credit, judge interpretation, tolerance, or threshold calibration.
- The report includes ranked returned IDs, missing/extra/duplicate IDs, actual
  production scores and channel attribution, per-query/per-case verdicts, fixture
  SHA-256, explicit no-judge statement, and measurement limits.

Beliefs, labels and queries were frozen before the baseline was run. The only
pre-run correction was the session namespace's required syntax; no expectation
was weakened or changed after seeing output. Afterward, the `authorship` metadata
was clarified to say **no runtime model**: this coding-agent-authored fixture does
not claim human-only authorship. That metadata-only edit changes the file hash,
not any belief, query, expectation or outcome.

## Actual production path

`MemoryEngine::compose_note` performs production heuristic enrichment and
`DeterministicProvider(dim=32)` document embedding. The harness replaces only the
fixture UUID, namespace and session metadata, then calls the existing
`SqliteBackend::write` -> `SqliteStore::insert_memory`. Links are authored reference
edges through `add_link`; supersede chains use `SqliteStore::supersede` through the
existing `supersede_for_eval` bridge.

Retrieval calls `MemoryEngine::recall_with_status` with the default metadata filter,
linear fusion weights and score floor. It executes real SQLite FTS5, sqlite-vec,
scoped graph expansion, ranking and truncation. Degraded retrieval is an execution
error, not silently accepted evidence. There is no shadow retrieval implementation,
precomputed result list, custom vector table, or altered production ranking.

The deterministic embedding provider is **not semantic**. Its normal production
implementation is used unchanged; these results must not be generalized to a
semantic model. Ingestion deliberately uses compose + store rather than remember's
implicit similarity-link generation so graph topology is explicitly authored.
This does not test auto-linking, daemon writer concurrency, transport, capture,
consolidation, authorization, or agent response quality. Five returned slots are
exercised; the 80-character hook projection is measured separately by `retrieval-evidence`.

## Observed baseline, not requested failures invented after the fact

| Case | Expected evidence | Observed result |
|---|---|---|
| `hard-negative-environment` | Production health endpoint only | **FAIL:** also returns development endpoint (`...002`). |
| `hard-negative-unknown` | Empty: no payroll-retention belief exists | **FAIL:** returns coffee-grinder note (`...004`). |
| `supersede-chain` | Latest timeout (`...007`) only | **PASS:** neither ancestor resurfaces, including authored graph back-links. |
| `five-slot-budget` | All five deploy requirements (`...008`–`...012`) | **FAIL:** migration check (`...010`) and backup snapshot (`...011`) are evicted by dashboard and desk-lamp session notes (`...014`, `...018`). |
| `namespace-selection` | Bound project's endpoint (`...019`) only | **PASS:** excludes matching other-project, global and session rows, including cross-scope reference links. |
| `session-topic-drift` | Auth policy, then storage policy, each alone | **FAIL:** both queries include other-topic/session notes. |

Namespaces here are **selection scopes, not authorization boundaries**. The
cross-scope links are seeded through the store to test defensive retrieval, not
claimed to be creatable through the namespace-bound engine link API.

The revised task gate requires demonstrated **budget eviction** on the baseline
and the unchanged fixture to pass after the retrieval fix. Supersede-chain
exclusion and namespace isolation remain required passing regression invariants;
no missing trace is relabeled as a baseline failure. The corresponding task
comment records the evidence audit and decision.

The archived baseline has the two missing requirement IDs and two extra session
IDs; the current exact-ID regression returns only `...008`–`...012`. The
permanent `budget_eviction` test records this red-to-green behavior. Supersede
and namespace are also permanent exact-ID regressions.


### Production-shaped wire probes

`crates/rb-daemon/tests/daemon_e2e.rs` separately runs two deterministic,
offline daemon probes through the public Unix-socket protocol:

- three `Remember` operations linked through the actual `supersedes` request
  field, followed by `Recall`, must return only the current decision;
- two clients with identical records in different handshake namespaces cannot
  link across that boundary, and local `Recall` must return only the local ID.

These exercise the daemon's writer, handshakes, `Request::Remember`,
`Request::Recall`, and namespace checks instead of the evaluator bridge. They
are regression probes, not a manufactured baseline: a pass means the tested
production path did not reproduce that defect class and therefore cannot count
as the task's required red-to-green evidence.

### Trace availability

The only identified real operational antecedent is Vikunja task `#50`: two
memory-on scorecard runs answered an obsolete command despite the store holding
the supersede chain. Its retained record explicitly says session logs were
deleted and the mechanism was not established: archived recall, a missed
current head, ignored current evidence, and no recalled evidence remain
distinct possibilities. It cannot serve as a red baseline for *superseded
value resurfacing*.

The committed `session_replay` fixtures are invented/sanitized parser examples,
not corresponding production retrieval traces. No retained trace demonstrates
a namespace leak. A qualifying gate baseline must preserve a reviewed,
sanitized request sequence and store state sufficient to replay the observed
wrong ID set; a current engine or wire-probe pass cannot be relabeled as such
a failure.


### Fixes still needed / investigation targets

- **Precision/abstention:** the default retrieval path admits hard negatives and
  an unrelated memory even for the empty-evidence query. Investigate query-aware
  relevance/admission and an evidence-aware abstention gate, not corpus-specific
  ID/text exclusions. A score-floor change alone needs separate recall validation.
- **Budget eviction:** fixed by a source-quality prior for `session_id` memories
  plus a bounded lower floor for durable FTS hits. The source prior changes
  ordering, not relevance eligibility: session admission floors scale with the
  same multiplier as their scores. This prevents ordinary captured decisions
  from disappearing while retaining the prior-only rejection gate. The separate
  durable-FTS floor remains at the prior-only ceiling.
- **Topic drift:** source ranking does not solve query-aware admission; the
  unchanged topic-drift case still fails. Validate admission changes against
  the frozen queries and independent
  holdouts.
- **Supersede and namespace:** no defect/fix is established by these passing
  probes. Broader independently motivated cases may be added, but the existing
  successful results must not be relabeled as failures.

These are capability investigation targets, not verified fixes. Their failures
remain in the report and keep `all_cases_passed` false. Passing the required
small, nonsemantic corpus still does not establish semantic generalization.

## TDD and retained evidence

All artifacts are under
[`crates/rb-eval/evidence/assertion-precision/`](../../crates/rb-eval/evidence/assertion-precision/).

1. Authored the fixture and direct real-engine capability assertions first.
   `baseline-d98de4c.log`: the explicit ignored-test run exited **101**, with
   **3 failing class tests and 2 passing class tests**. The hard-negative class has
   two cases; topic drift has two queries. This is the real behavioral RED before
   the evaluator existed, not a compilation failure or fake retrieval result.
2. Added a compiling executable-contract test before implementing the executable.
   `instrument-red.log`: runtime assertion failure because there was no executable
   target/JSON report. Implemented the evaluator; `instrument-green.log` passes.
3. Required production score/channel evidence in the report before implementing
   those fields. `channel-red.log` fails at the absent evidence assertion;
   `channel-green.log` passes after adding actual engine attribution.
4. Added independent set-comparison tests before exposing the scorer helper.
   `set-api-red.log` records the **missing-API compilation failure** (not claimed
   as capability evidence); extracted the existing comparison into the helper,
   then `set-api-green.log` passes. Tests include unknown extras, missing IDs,
   empty sets, order invariance and duplicate output.
5. Added fixture-label validity and repeated real-engine run checks. These validate
   existing behavior and pass without forced failures. The subprocess test now
   invokes Cargo's built binary directly, avoiding nested build jobs.
6. Promoted budget eviction, supersede exclusion, and namespace isolation to
   permanent regressions. Only budget has archived red-to-green evidence. The
   production fix applies a session source-quality prior and durable-FTS
   admission floor without changing fixture expectations or the five-result
   budget.

`report-d98de4c.json` is the executable's actual baseline JSON output, exit
**1** under the original all-case gate. `provenance.json` records its revision,
host, fixture/report hashes, and production-source comparison. Schema 2 adds
gate-scope metadata without rewriting that archived output; current runs emit
the required/all-case split directly.

`crate-tests.log` is historical instrument evidence from the original capture,
not current validation. The initial `clippy.log` found a test-only explicit
panic lint; `clippy-green.log` records the corrected historical check.

## Legacy scorecard mapping: shared OMP scenario source

`scripts/memory-scorecard.sh` now replays the legacy scorecard’s exact thirteen
scenario rows through OMP’s native extension:

| Legacy dimension | Rows | OMP scorecard treatment |
|---|---:|---|
| Freshness | 4 | Explicit supersede chains and stale/current baseline contrast. |
| Retrieval at scale | 3 | The original 500/1,000-distractor corpus arms. |
| Auto-capture | 3 | The original plant-session and shutdown-capture rows. |
| Reach | 3 | The original identity-A-to-B rows. |

The shared source is
[`memory_scorecard_scenarios.json`](../../crates/rb-eval/scorecard/memory_scorecard_scenarios.json);
the runner's deterministic self-test checks those dimension counts. Migration
renamed runner-specific baseline fields from `*_claude_md` to `*_agents_md`
while retaining the scenario rows. Shared inputs do not establish equivalent
host lifecycle, model behavior, or assertion coverage: full OMP scorecard
outcomes require a separate live run.

The fixture is deliberately **not** an agent-task judge. The live scorecard
executes `assertion-precision` once, writes `RESULTS.tsv.assertions.json`,
independently recomputes every exact set/case verdict, verifies the fixed three
required case IDs and `judge_used = false`, and uses that result as its hard
gate. A malformed or missing report fails closed.

The five live arms remain represented, including memory-off and the
length-matched placebo with their per-arm injection estimates. Their historical
substring metric is explicitly report-only, excludes assistant prose, and is
unsupported as task-correctness evidence; it cannot produce `ASSERTION-PASS`.
Auto-capture, model response, identity/reach outcomes, and causal MIE attribution
remain outside this fixture rather than being silently declared successful.
