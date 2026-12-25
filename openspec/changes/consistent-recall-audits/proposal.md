# Proposal

## Why

Ranked recall reads several independently committed views and labels them with a single later observation, even before it finishes annotating disputes. The namespace oplog also misses vector and anchor changes and the effect of other namespaces on shared keyword ranking, so even matching oplog samples can falsely certify a result.

## What Changes

- Return the existing optional corpus snapshot for ranked recall only when the whole read interval is validated, including empty and abstained responses. On change, unavailable evidence or audit contention omit it: the result is **unverified**, not reproducible.
- Track committed retrieval inputs, including shared FTS statistics, stored evidence, graph and dependency state, and vector maintenance, with a persistent revision separate from replay history. Keep counts, timestamps and returned records scoped to the requested namespace.
- Preserve the separate stable-context checks, including live repository comparison, retries and fail-closed behavior. Do not gate search on audit availability or rerun ranking, provider calls or access tracking.
- Define what comparisons mean and measure audit coverage and cost under real SQLite interleavings. No claim about exact output replay, immutable backups or fresh Git state from a corpus fingerprint alone.

## Capabilities

### New Capabilities

- `recall-auditing`: trustworthy optional evidence for the persisted state used by ranked retrieval.

### Modified Capabilities

None. `anchor-drift` and `dependency-review` supply inputs; neither the staleness rules nor the review policy changes.

## Impact

`rb-store` gains an additive migration and read-only probes; `rb-engine`, the `rb-daemon` read pool and `rb-eval` bridge validate ranked reads. `Response::Recalled` and MCP retain the optional snapshot shape; its generation becomes a store-wide retrieval revision for this operation, not an oplog cursor. No version bump, new endpoint, request log or external dependency. Compare only within the same store lineage, namespace, operation and audit scheme. Refresh the migration compatibility snapshot and correct overbroad documentation.
