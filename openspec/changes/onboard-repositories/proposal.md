# Proposal

## Why

Renaming a checkout can split project memory, while unrelated repositories with the same directory name or inherited pin can share it. A user needs to see which namespace will actually win before adopting a repository, without seeding memories or changing Git state.

## What Changes

- Add `rusty-brain init --project` as an offline preview, separate from the existing `init` seed, list and undo flows. Explain the current source, overrides, worktree versus committed identity, and what a proposed name would change after a manual commit.
- Compare only explicitly supplied checkouts and prior names. Flag possible collisions and stranded history without inferring common ownership or inspecting stored memories.
- Allow `init --project --apply --name NAME` to create only a missing worktree-root `.rusty-brain.toml`, never replace one or change Git, user pins, agent configuration or memory. Explain manual verification, backup, activation and rollback.
- Share read-only resolution evidence with `doctor --project` through the existing namespace resolver. Keep CLI, MCP and hook precedence and the installer’s scope unchanged.

## Capabilities

### New Capabilities

- `repository-onboarding`: Explain project namespace selection and safely prepare a repository identity across checkouts.

### Modified Capabilities

None. Existing capture, backup and recovery rules remain in force.

## Impact

`rb-config` owns resolution evidence; `rusty-brain` owns the project-mode command, file publication and reporting. Add isolated Git and CLI fixtures, cross-surface checks and operator guidance. No new daemon operation, database migration, registry, installer action, telemetry, network access or MCP tool. A namespace is a logical scope, not authorization.
