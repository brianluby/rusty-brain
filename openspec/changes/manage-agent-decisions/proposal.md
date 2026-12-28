# Proposal

## Why

An agent asking which database production uses needs the holder of `database/production`, not the most similar note. Today the CLI can name a choice, but MCP cannot manage it, and the ordinary supersede path intentionally accepts some stale writes as independent memories.

## What Changes

- Offer exact lookup, guarded writing and read-only dependent inspection through the opt-in **full** MCP toolset and matching CLI operations. Leave the six default schemas, default permissions and generic memory operations alone.
- Store a decision and its rationale as one ordinary architecture decision, with a normalized key, required retry ID and client-hashed implementation evidence. Replace only the expected current holder; a lost reply must not create a second decision.
- Distinguish ownership from trust. Show provenance, confidence, disputes, source limitations and pending review; follow predecessor UUIDs via existing history. Never answer from another environment when a key has no usable holder.
- Let Claude Code and OMP account for a successfully returned current decision without inferring a choice from a transcript or turning inspection into a write.

## Capabilities

### New Capabilities

- `agent-decisions`: explicit, evidence-backed decision lifecycle, safe opt-in access, exact current inspection and bounded impact review across clients.

### Modified Capabilities

- `session-read-set`: recognize the new exact decision lookup as a source of returned IDs. Retain all existing attribution, limits and retry semantics.

## Impact

`rb-types`, `rb-proto`, `rb-store`, `rb-engine`, `rb-daemon`, `rb-mcp`, the CLI and client-side hashing, `rb-hooks`, agent adapters and installer tests. Reuse choice keys, receipts, anchor drift, history and dependency review; no new database, migration, provider or ranking change. Capability-gate new protocol operations and document Rust enum match implications. No new HTTP surface, automatic decision extraction, review resolution, consolidation, maintained briefs or temporal reasoning. No new auto-approved tool.
