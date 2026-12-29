# Proposal

## Why

The recorded incident requires an authored seed → bridge → resolution path. Current ranked recall stops after one edge. Even if reached, the resolution's projected score falls below the ordinary candidate floor.

## What Changes

- Test a bounded second hop in Linear recall through explicitly authored references. Verify every intermediate memory, preserve direction and shortest distance, and exclude provenance-only and inferred similarity edges from this extension.
- Start with trace-only discovery. Filter non-ranking relationships before budgeting. Require independent query support, not uniqueness or spare capacity, before any later experimental admission. Keep direct and existing one-hop evidence ahead of optional expansion.
- Require exact graph-only attribution, safe negative controls, deterministic budgets, and measured work before promotion.

## Capabilities

### New Capabilities

- `bounded-graph-evidence`: admit supported indirect evidence through a complete eligible path within a fixed retrieval budget.

### Modified Capabilities

None. The separate explicit graph browser, dependency warnings, audit semantics and existing evaluation oracles retain their contracts.

## Impact

`rb-store`, the memory backend and its daemon/evaluation implementations, `rb-engine`, `rb-search` and `rb-eval`. No change to public graph commands, database schema, RRF, provider calls or dependencies is proposed. Requires the development trace for acceptance and can be assessed without changing direct evidence qualification.
