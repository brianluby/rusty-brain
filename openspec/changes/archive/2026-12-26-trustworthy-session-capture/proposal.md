# Proposal

## Why

A host can present an assignment, recap, inherited prompt or injected memory as a user message. Today that text can become an independent decision; a later empty OMP window can replace a useful summary, an unchanged checkpoint can write again, and successful OMP lookups lose their returned IDs.

## What Changes

- In Milestone 1, §0.6, decide who owns a turn and where it came from **before** selecting the initial goal, collecting proposals, confirming facts or considering corrections. Keep genuine human tasks as activity, not standing policy. Remove identified machinery and memory framing without deleting adjacent human prose.
- Preserve message, block, line, tool-call and result-status attribution without copying tool output. Keep Claude Code and the installed OMP asset on the same bounded Rust evidence path. Name unknowns explicitly: a `user` role alone in an ambiguous branch is not proof of human authorship.
- Admit summaries from substantive filtered sections only. Stop treating dirty working-tree paths as this session's edits. Preserve prior summaries and retry state when evidence is missing; coalesce unchanged projections across checkpoint, pre-compaction and shutdown while still processing changed evidence, dependencies and outstanding corrections.
- Count only validated returned memory UUIDs on supported successful Rusty Brain lookups, including OMP. Preserve prepared-injection accounting, ranked read-set limits, best-effort linking, existing failure budgets and privacy.

## Capabilities

### New Capabilities
- `session-capture`: Session ownership, attribution, filtered evidence, summary admission and repeated-fold behavior.

### Modified Capabilities
- `session-read-set`: Define successful lookup evidence, exposure vs delivery, and dependency settlement when a fold is empty, unavailable or reuses an existing summary.

## Impact

`rb-agents`, `rb-hooks`, the single `rb-install` OMP asset and its scorecard/installer consumers, isolated fixtures, `docs/AGENTS.md` and the existing capture evaluation. Optional local envelope and private scratch fields only. Reuse `rb-types`, `rb-tokens`, redaction, keyed writes, anchor hashing and typed links; no SQLite migration, new daemon request, public CLI/MCP schema, ranking change, hosted service or runtime dependency. Upgrade the installed extension with the hooks binary. No historical rewrite or deletion, raw transcript journal, guessed host callbacks, or changes to `Stop` cadence.
