# Proposal

## Why

A successful `doctor` run can still mean deterministic, non-semantic embeddings, a different database behind the socket, or a host wired to an older binary. Before adopting Rusty Brain across repositories, operators need to distinguish those conditions from a missing model, an empty project and evidence the installation cannot provide.

## What Changes

- Add `rusty-brain doctor --project` with the existing global `--json` option. Report observed facts, configuration, conflicts and unknowns separately, with safe next steps. Keep plain `doctor`, `stats` and `status` compatible.
- Compare the running CLI, PATH candidates, hook targets, launch directory, effective namespace and masked repository identity. Report each host's static wiring separately from lifecycle support and MCP policy.
- Check an already running local daemon against the selected socket, database, site and project. Compare configured, serving and stored embedding identities and report missing and stale live vectors separately.
- Never start services, modify pins or data, run discovered programs, fetch models, perform inference or expose private inputs. Installation status is not evidence of host delivery or memory usefulness.

## Capabilities

### New Capabilities

- `installation-readiness`: A local, read-only project audit with bounded claims about binary, host, store and semantic retrieval prerequisites.

### Modified Capabilities

None. Keep ordinary diagnostics, namespace selection and agent permissions compatible.

## Impact

CLI dispatch and reporting, shared configuration diagnostics, installer inspection, embedding metadata, an additive local protocol/read-pool probe, fixture tests and operator documentation. No schema migration, new MCP tools, runtime telemetry, installer writes, capture changes or release gate. Repository onboarding owns identity setup, host lifecycle owns adapters and installation paths, and the pilot owns outcome evidence.
