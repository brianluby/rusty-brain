# Proposal

## Why

`restore` projects v1 rows into new `ImportItem`s. It cannot reconstruct original authority, restrictions, history or relationships, and some previously ineligible rows can become recallable. Users need recovery after loss, including into a store that already holds independent work.

## What Changes

- Add deliberate local recovery of `consistent-memory-backups` snapshots, with preflight and dry run, under exclusive daemon admission. Restore the same namespace, not a clone. Never treat a digest alone as authority.
- Restore missing state in one transaction, preserve identical records, and reject the entire operation on conflicts. Keep IDs, evidence, original classifications, timestamps, history, keys, restrictions and retry receipts. Rebuild derived indexes without a model call.
- Keep ordinary `restore` for portable v1 interchange, including per-item key conflicts. Validate its envelope and fail closed for restrictions it cannot preserve. Never reinterpret a damaged recovery file as portable content.

## Capabilities

### New Capabilities
- `memory-recovery`: trusted namespace recovery and safe legacy import boundaries.

### Modified Capabilities
None. Portable restore retains the existing `choice-keys` contract; atomic disaster recovery is a different operator action.

## Impact

Depends on the versioned snapshot specification. `rb-store` owns validation and transactional installation, `rb-daemon` shares exclusive maintenance admission, `rusty-brain` handles intent, previews and reports. No new network operations, hook privileges, MCP tools or change to normal daemon writes. Preserve target site identity and migration checksums. Document stop/restart, conflict and model compatibility rules and unsupported downgrade paths.
