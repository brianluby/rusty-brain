# Proposal

## Why

rusty-brain can say a memory is stale only when HEAD has moved past its commit anchor, and it cannot say that a memory rests on another memory that has since been replaced or marked wrong. The 2026-11-27 review of agentic-graphrag showed a more precise model: tie each record to the exact evidence it was derived from, flag it when that evidence changes, and make the reviewer act on the flag. These six changes bring that model to rusty-brain's existing anchors, links and review queue without adding a new subsystem.

## What Changes

- File anchors gain an optional content hash recorded at capture. Clients (hooks and CLI) verify hashed anchors against the working tree and report the result; the daemon never reads project files.
- Staleness for a memory with verified hashed file anchors is decided by those anchors instead of by "HEAD moved". Memories without hashed anchors keep today's commit-anchor rule.
- The review queue gains two reasons: `anchor_changed` (an anchored file changed or was removed) and `dependency_changed` (a memory this one depends on was superseded, archived or marked wrong).
- `keep` on an `anchor_changed` item becomes a reaffirmation: it must carry a fresh verification and re-stamps the anchor hash. It is refused when the file is missing or no fresh verification is supplied.
- A new `derived_from` link type records that one memory was produced using another. Dependency review follows `extends`, `implements` and `derived_from` links, one hop per trigger.
- Memories gain an optional `choice_key`. A namespace holds at most one active memory per key; replacing the holder requires an explicit supersede. A conflict listing shows keys whose project and global holders differ.
- Hooks record which memories were injected or recalled during a session (ids only) and link the SessionEnd summary to them with `derived_from`.
- `remember` accepts an optional `request_id`. A retry with the same id and arguments returns the first result; the same id with different arguments is rejected. The SessionEnd hook sends a deterministic id so a retried capture cannot store a second summary.

Existing rows need no backfill. Wire additions are optional fields and new enum variants; there is no compatibility layer for clients or daemons built before the change (one user, one machine, decided 2026-11-30), so the daemon and long-running clients are restarted together after an upgrade.

## Capabilities

### New Capabilities

- `anchor-drift`: content-hashed file anchors, client-side verification, drift-based staleness, the `anchor_changed` review reason, and reaffirm-on-keep.
- `dependency-review`: the `derived_from` link type and the `dependency_changed` review reason that flags memories whose dependencies were superseded, archived or marked wrong.
- `choice-keys`: optional per-namespace choice keys with one active holder per key, supersede-to-replace, and project-versus-global conflict listing.
- `session-read-set`: per-session tracking of injected and recalled memory ids, attached to the SessionEnd summary as `derived_from` links.
- `idempotent-writes`: optional request ids on `remember` with replay and reuse-rejection semantics, and deterministic ids for hook captures.

### Modified Capabilities

None. `openspec/specs/` is empty, so no existing requirement changes.

## Impact

- **Storage (`rb-store`)**: new migrations after `015_legacy_unknown.sql` — anchor hash and observation columns or table, a `choice_key` column with a partial unique index, a request-id ledger, and `derived_from` added to the link-type CHECK constraint.
- **Types and wire (`rb-types`, `rb-proto`)**: additive fields on `MemoryAnchor`, `Remember`, `MemoryUpdates`, `ReviewAction::Keep` and recall results; new `ReviewReason` and `LinkType` variants; one new request for reporting anchor observations. `rb-contract-guard` snapshots must be regenerated.
- **Engine and search (`rb-engine`, `rb-search`)**: staleness evaluation, review sweep, supersede path (choice-key inheritance), and exclusion of `derived_from` from graph-proximity ranking.
- **Hooks (`rb-hooks`)**: hash at capture, verify at SessionStart, read-set in session scratch, deterministic request id at SessionEnd.
- **CLI and MCP (`rusty-brain`, `rb-mcp`)**: `anchors verify`, `choices`, `--choice-key`, `--request-id`, new review reasons in `review`. The default MCP toolset and its token budget are unchanged.
- **Evaluation (`rb-eval`)**: the golden and held-out recall replays must not regress, because new links and a changed staleness rule touch ranking inputs.
- **Scope**: this change is a specification only. Nothing here is approved for implementation, and each capability can ship independently.
