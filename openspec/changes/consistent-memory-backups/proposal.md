# Proposal

## Why

The CLI checks for 100,000 rows after an ordinary list capped at 1,000 by the daemon. A partial export can look successful and evict another namespace's last backup; a large record can exceed a wire frame even on its own.

## What Changes

- Stream portable export and backups from one namespace-scoped SQLite read transaction, independent of an embedding provider or the ordinary list limit.
- Keep active-only portable JSON v1, Markdown and CSV exports. Produce a distinct versioned JSON recovery snapshot for `backup` by default, covering archived, superseded and restricted state too. Label Markdown/CSV backups as portable, not recoverable.
- Verify scope, schema, counts, relationships and digest before private atomic publication. Reject zero retention. Rotate completed artifacts only within the same store, namespace and format; never auto-prune legacy artifacts.
- Preserve command names, output fields and old files. Pair release of the new default with `transactional-memory-recovery` so the reader is available before changing the writer default.

## Capabilities

### New Capabilities
- `memory-backups`: consistent export, validated recovery snapshot creation, listing and rotation.

### Modified Capabilities
None. Existing choice, replay and dependency state must be carried without changing its semantics.

## Impact

`rb-store` owns read-only snapshot projection and verification; `rusty-brain` owns command dispatch, formatting and publication. No change to `List`, frame limits, live schema, ordinary daemon writes, HTTP, hooks or MCP. Document the local configured database as source, sensitive-file handling, and compatibility with the separate recovery reader. Use existing SQLite, serde, tempfile and SHA-256 support.
