# Proposal

## Why

A pair can appear both as an explicit contradiction and as similar text. Skipping the contradiction item does not stop `review --apply --policy auto-merge-dups` from retiring both sides via the second item. Hook suppression and consolidation already do more checking, but can still join different sessions or histories.

## What Changes

- Make similarity a discovery signal only. Require the same exact, current and unambiguous evidence at planning and at the writer for hook captures (with and without request IDs), consolidation (scheduled and manual), and automatic review.
- Exclude decisions, incoming supersession histories, conflicting protections, quarantined origins, authored edges and unresolved evidence even when the queue hides them. Distinguish linker hints from an authored reference with the same reason. Preserve the existing sole-holder and curation survivor rules for otherwise eligible pairs.
- Preserve original evidence and attribution in a policy merge. Reject a stale composition or a direct contradiction disguised as a near-duplicate even on direct resolution. Keep intentional corrections and manual review of uncertain, noncontradictory pairs available.
- Retain the existing transactional request-id receipt, review history, per-item events and bounded scans. Expect fewer automatic merges, not a new ranking model or a guarantee of exhaustive discovery.

## Capabilities

### New Capabilities

- `duplicate-safety`: What can be collapsed automatically, how current evidence is rechecked, and what a successful or refused merge may change.

### Modified Capabilities

None. `choice-keys` specifies which protected member must survive **otherwise eligible** pairs; `idempotent-writes`, `anchor-drift` and `dependency-review` still apply unchanged.

## Impact

`rb-store` owns the decision and an additive link-origin column and predecessor index; `rb-engine` distinguishes generated links and prepares exact policy output; `rb-daemon` routes review, consolidation and both hook paths. No new CLI flags, wire variants, MCP tools, services or model requirements. Extend namespace snapshots/recovery for link origin. Update CLI guidance and offline safety fixtures. Existing ambiguous links remain protected, not backfilled by guessing.