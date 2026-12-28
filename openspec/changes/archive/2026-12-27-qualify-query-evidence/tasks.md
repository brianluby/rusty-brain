# Tasks

## 1. Preregister contrast cases

- [x] 1.1 Establish the `trace-retrieval-evidence` baseline. Add separate failing precision assertions for recorded region and deterministic environment, payroll, authentication and storage questions. Verify baseline reproduces all five wrong result sets; check reasons through the engine, not the deterministic JSON alone.
- [x] 1.2 Freeze independent development and confirmation pairs before trials: at least one answerable and one unsupported example per family per partition, disjoint subjects, including qualifier reversal, explicit comparison, attribute swaps and weak vector-only decoys. Verify corpus hashes and exact labels are independent of outputs. Do not edit existing fixtures.
- [x] 1.3 Add a genuine recorded no-literal-overlap positive and a session-only positive; verify exact query/document recording keys and channel attribution. Mark missing recordings as blocked rather than substituting vectors. Run both topic orders and isolated turns with matched provenance swaps; report each exact set.

## 2. Compare support decisions

- [x] 2.1 Add failing engine cases at limits one and five for a higher-scored incompatible row, shared generic terms, multi-fact answers and active disputes. Require backfill, both contested warnings, no stale predecessor, and no access credit on rejection.
- [x] 2.2 Run isolated qualifier, property and vector-only hypotheses plus their combination with verified arm identity. Contrast reverse lookup, comparisons, history, explanation and partial facets. Report uncertainty and positive losses under retain versus reject. Enforce design rejection criteria and trace cost limits, unchanged candidate scores and eligibility; forbid label-dependent rules.
- [x] 2.3 Test omission, zero, equality, overrides, no candidates, filter exclusion, useful degradation, empty degradation and RRF. Verify the selected policy retains existing reason precedence, scope, warnings and generation behavior using affected store/engine and daemon tests. Document the selection and refusal semantics when exposed.

## 3. Gate promotion independently

- [x] 3.1 Freeze the selected rule before confirmation. Require zero missing, extra, forbidden or duplicate IDs on all five target questions and paired controls, healthy explicit refusals for both empty cases, 4/4 recorded and 3/3 synthetic required passes, and no deterioration of graph diagnostics. Report positive retention, abstention and error counts separately.
- [x] 3.2 Exercise UDS, HTTP `/recall` and `/ops`, CLI, MCP and hook delivery for refusal, fallback and annotated positives. Assert agreement on IDs, applicable reasons, no withheld injections and credits only for served IDs. Verify the five deployment requirements survive and both active contested instructions remain visible.
- [x] 3.3 Run the frozen semantic gate before and after under matched conditions. Require existing floors, no absolute metric loss above 0.01 per split for recall@5/MRR/nDCG, zero unplanned degradation/fallback and aggregate-only holdout. Record paired p50/p95/p99, inputs and failure cases in evaluation docs. Keep baseline behavior on failed or incomplete evidence.
