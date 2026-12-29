# Design

## Context

See [the measured development baseline](../2026-12-27-trace-retrieval-evidence/design.md) for exact IDs, replay commands and limits. The selected failures are not equivalent:

- Region: the only note mentions deployment but answers an endpoint question. Rank-zero lexical evidence plus priors alone would score .336; the recorded vector plus priors alone would score .215442. Either clears .176. Requiring two channels would still admit it.
- Environment: development beats production .373431 to .356963 because the deterministic vector advantage exceeds the reciprocal lexical rank gap. Removing that vector still leaves the wrong note above its floor. A higher cutoff or top-one truncation cannot recover the expected singleton.
- Payroll: no lexical or graph evidence. The deterministic coffee note clears the top bar by .004230. This is a nonsemantic collision, not a measured MiniLM failure.
- Topic switch: seven extras across two queries. The other durable policy matches “policy”; session observations have incidental lexical or vector support. The first query already admits noise. Access count and last access are not scoring inputs. Scaling session scores and their floors equally changes ordering but not floor survival. Test order effects before attributing this to history.

## Goals / Non-Goals

Reject mismatched direct evidence without treating lexical overlap as proof, without deleting useful alternatives, and without narrowing authority through hidden filters. No answer generation, model change, session blacklist, new RPC, additional network call, database migration, or change to explicit history, stable context, RRF or the configured threshold. No use of labels at runtime.

## Decisions

1. **Measure first.** Compare stock Linear with qualifier-only, property-only, vector-only and combined arms over the same eligible pool using verified `trace-retrieval-evidence` receipts, not user-facing knobs. Keep absent, suppressed and ineligible data out of the comparison. Do not infer term coverage from ordinal FTS rank. The existing quoted OR search (`rb-store/src/store/core.rs:2001–2027`) is for candidate recall, not an answer test.
2. **Trial a deterministic support predicate, not another global score floor.** In `rb-engine/src/engine.rs:912–1059`, after eligibility and before slot selection, compute bounded normalized query/content token agreement from already hydrated evidence. Separate requested properties (interrogative focus), distinguishing qualifier conflicts between otherwise similar facts, and incidental single-term overlap. Compare the strongest compatible coverage in the pool; a candidate cannot borrow an unsupported attribute from another row. Preserve separately requested facets in compound questions and both sides of an active contested answer. Do not require every query word or hard-code case vocabulary. Measure missing versus contradictory qualifiers separately; a comparison question is not an exclusive qualifier. A shallow predicate may fail paraphrases: treat this as an experiment with a rejection criterion, not established generality.
3. **Isolate vector-only cases.** Test similarity evidence before importance/recency against preregistered supported paraphrases and unrelated near misses. Permit a strong vector-only paraphrase; do not equate “vector channel present” with positive support. Decide constants on new development contrasts only, freeze before independent evaluation, and record the candidate rule and its limits. A deterministic hash collision must not justify a production-wide similarity change by itself. Reject the strategy if protecting real paraphrases and eliminating the negative cannot coexist.
4. **Compose once.** Preserve original scores and order among retained candidates. Qualification is independent of the top gate (zero disables only that bar). Evaluate graph-only evidence through its eligible path, not direct text agreement; a rejected seed cannot supply support. Keep the existing active contradiction filter, stale/dependency disclosure, generation bracket and credit only served IDs. For nonempty eligible input wholly denied by support use `below_threshold` after degradation precedence; preserve empty-scope and filter-only reasons. Include configuration omission, equality and explicit overrides over UDS and both HTTP recall routes, plus MCP/CLI/hook presentation.

Hindsight `fc7ea87f`, `hindsight-system-evals/hindsight_system_evals/{corpus.py:338–360,recall_capabilities.py:217–233,386–403,516–533}`: adapt one-attribute decoys and wrong-year negatives. Reject imported cutoffs and the weaker test “correct words in top results”; abstaining in a generated answer is not evidence of empty recall. Use isolated, reversed and same-order session tests, not an assumption of carryover.

### Preregistered contrasts

Run each hypothesis alone, then jointly, using verified execution identities. Label each facet supported, unsupported or uncertain. Explicit mismatch is not mere absence: preserve uncertain evidence in the reference trial and separately count losses under counterfactual rejection. No uncertain classification alone licenses production rejection.

- Qualifiers: distinguish incompatible explicit values from comparisons and reverse lookup (environment by port). Reject any loss of a requested side or false inclusion of an incompatible side.
- Properties: compare explicit missing attributes against partial multi-fact configuration, historical and explanatory requests. Reject false answers and lost complementary facts; do not infer unsupported attributes from related rows.
- Vector-only: contrast unrelated near neighbors against independently recorded paraphrases. Reject false admissions or lost paraphrases. A deterministic collision alone is not semantic evidence.

Use the trace design's cost limits. Freeze the 0.01 loss cap before evaluation: one rank-one to rank-two drop on 20 single-answer queries costs 0.025 MRR. Do not tune after confirmation or holdout exposure.

## Risks / Trade-offs

- Suppressing genuine multi-fact answers → require exact five-slot, dual direct, graph-only, contested and session-only positive controls, including paraphrases with no shared term. Reuse recorded vectors only for exact recorded inputs. If a required independent semantic control is unavailable, mark promotion blocked, never substitute the deterministic provider.
- Corpus overfit → before trials, freeze disjoint development and confirmation pairs per failure family with new entities, paraphrases, lexical decoys, qualifier swaps and negative examples. Do not inspect or tune on the sealed semantic holdout. If confirmation fails, publish that outcome and require fresh confirmation before another decision.

## Migration Plan

Run as an offline comparison first. Require all five affected questions exact (region, environment, payroll, both topics), no degradation or substitutions, zero extras, duplicates and omissions on independent paired controls, both current required suites intact (4/4 and 3/3), and no new failures on other diagnostics. Keep the existing semantic gate and its per-metric floors; additionally propose no absolute drop greater than 0.01 in recall@5, MRR or nDCG versus the same-run baseline per split. Report each delta and paired latency separately. No default promotion on failure. Roll back by retaining the existing strategy; no stored state or fixture migration.
