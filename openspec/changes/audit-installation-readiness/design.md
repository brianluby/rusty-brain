# Design

## Context

At `2dfeb05` the health report is useful but not an adoption check:

- `crates/rusty-brain/src/doctor.rs:65-105,291-339,415-452,511-554` counts only failures, uses a plain connection and stats, compares the daemon to its own DB stamp or reads offline metadata. It renders raw paths/errors. It never compares the live provider to this client's configuration or checks agent wiring. `main.rs:13-32` and `namespace_detect.rs:21-71` can write pins and print user input **before** `run.rs:95-106,233-245` resolves config and dispatches.
- `crates/rb-types/src/stats.rs:13-42,74-83` defaults absent numeric fields to zero. `rb-store/src/store/stats.rs:104-116,237-249` counts vectors database-wide and combines missing and stale active rows in one namespace. Stats also carries top IDs, not site identity or a consistent, separate coverage breakdown. `rb-daemon/src/store_handle.rs:745-778` adds the admitted file identity; `rusty-brain/src/backup.rs:12-42` compares path and device/inode.
- `crates/rb-install/src/engine.rs:314-395` calls detection, trusts any JSON sentinel, and can label failed reads absent. `detect.rs:63-82` executes `--version`. OMP's ownership digest covers installed bytes, not parity with today's template (`writer.rs:270-293`). `docs/prds/2026-07-02-doctor-and-stats-observability.md:79-94` deferred wiring; installer status now exists but cannot safely be invoked by doctor.

## Goals / Non-Goals

**Goals:** One project-local report for troubleshooting a rollout; make the strength, scope and limits of every comparison visible. Leave ordinary commands unchanged.

**Non-goals:** No installation, profile inventory, project registry, auth boundary, service start, DB opening by the CLI, memory retrieval, ranking changes, migration, external checks or pilot scoring. No host or model execution, new tools or permission grants. No changes to fail-open host continuation or rejection of unsafe capture.

## Decisions

### Delivery order and exit criteria

Start with the read-only identity tasks in `onboard-repositories` §1. The project doctor and the optional identity writer can then proceed independently. The installer layout facts here describe existing paths only; `complete-cross-agent-lifecycle` owns any new per-host paths and the evidence to enable them. `measure-real-world-memory-value` consumes operator attestations, never raw doctor output. None of these changes requires the others to modify a running installation.

Review first on a fresh isolated store, then against a private rehearsal copy if authorized. The maintenance decision is per operation: missing client/daemon decision support blocks a decision handoff, not ordinary CLI use. A deterministic provider can exercise isolation but cannot certify semantic retrieval. Keep any embedding-space switch separate from upgrading binaries and from the baseline being measured.

### 1. Separate dispatch and sanitized rendering

Handle `doctor --project` immediately after parsing, before pin acceptance, normal logging, raw config warnings and auto-start dispatch. Reject pin acceptance in either position; guard library dispatch too. Preserve plain doctor and its existing JSON. Collect typed findings once, render a human list or a single JSON object with `checks` (`name`, `scope`, `status`, `source`, `reason`, safe `facts`, `hint`) and totals by status. Use `ok`, `warn`, `fail`, `unknown`, `skipped` (not applicable); no overall readiness boolean. Exit nonzero on failure or invalid invocation. Include an explicit “not tested” line for delivery, capture, inference, usefulness and recovery.

Use static reason/hint text and allowlisted facts, never format input then try to redact it. Report role labels and equality (e.g. `path_cli: different`, `effective_vs_head: differs`) instead of paths, namespace values, site IDs, hashes, URLs, arbitrary model strings, raw diagnostics or env values. Sanitize stderr and tracing too. For config and wiring read only known local regular files within their expected roots, capped at 1 MiB plus overflow detection; no link escapes, special files, prefix parsing or ambient directory scans. Treat malformed user config as failure, not defaults. Reuse `rb-config/src/file.rs:260-306` parsing and `lib.rs:585-626` precedence with bounded input and source labels. Warn separately about active model-change opt-in, remote embeddings and configured versus actually active external enrichment (`serve.rs:86-118`, `rb-daemon/src/server.rs:301-324`): even local embeddings do not rule out sending content externally.

### 2. Resolve identity once, compare contexts explicitly

Use onboarding's `rb_config::namespace::inspect_project(start, flag, env, pins)` evidence, not its CLI or writer. Reuse `namespace.rs:128-211` selection with the same effective and override-free views: flag > environment > committed HEAD > matching/pinned in-repo frontmatter > Git basename > cwd > global. Show override masking, ignored divergence and fallback risk. A literal project named `global` is not global scope. Compare the same typed facts as onboarding, but redact names here. Only probe for an explicit project or an unambiguously established committed or trusted project identity; never query directory guesses, unresolved or global fallback. Unavailable safe Git inspection means unknown, not absence.

Compare CLI flag versus same-environment no-flag resolution as a **projection**. MCP binds at launch and hooks resolve event cwd; host cwd, environment and process state cannot be inferred from the shell. Show known explicit setting conflicts, otherwise unknown. Recommend checking each actual launch context and restarting clients after changes. Namespace separation is logical; use distinct protected stores, sockets and OS access across trust domains.

### 3. Inspect wiring as data, not by running the installer

`.github/workflows/ci.yml:168-175` prohibits linking agent, hooks, installer or evaluation crates into the CLI. Factor passive layout constants (relative paths, supported scopes, events, matcher, marker and native template identity) into `rb-config` for existing installers and doctor. Keep support evidence authoritative in `rb-agents/src/capability.rs`; check the compact report projection against it using the existing CLI dev dependency and installer fixtures. No new registry or runtime dependency on adapters. Host lifecycle owns new paths and qualification; until proven, OpenCode installation and Hermes discovery stay unsupported/unknown. Never infer support from executable presence or substitute MCP for native delivery.

- Inspect executing CLI build/feature and actual parser support for `decision`, `restore --recovery` and project doctor. Compare file identities of first executable PATH candidates, siblings, installer-selected hooks, configured targets and the hooks' sibling daemon fallback (`rb-hooks/src/main.rs:322-336`). Warn on skew, missing or shadowed components. Equal package versions, mtimes and different file identities do not prove parity or age. Other executables' features remain unknown without trusted evidence. If PATH's CLI lacks this command, use a trusted current build by absolute path; do not execute the suspect build to diagnose it.
- Separate launch cwd from Git root. Check supported project and user scopes independently, flag double wiring. Match owned JSON groups, expected events, tool matcher and exact generated command shape without shell evaluation; unknown wrappers stay unverified. For OMP require safe cwd-relative asset ownership, current normalized template and a usable embedded target; distinguish `RB_OMP_HOOKS_BIN` override. An old self-consistent digest is not current. Distinguish not installed, drifted, unreadable and unsupported; optional absent hosts are not service failures.
- Recognize only documented explicit MCP stdio entries in inspected config, not guessed host paths. Separate permissions, registration and runtime. Report this process's six-tool default versus `RB_MCP_FULL_TOOLSET=1` or case-insensitive `true` using `rb-mcp/src/tools.rs:30-64`. Actual server env, listing and invocation remain unverified. Legacy direct calls and decision gating stay unchanged.

### 4. One local service observation, not expanded general stats

Use a capability-gated `ProjectReadiness` request over the existing bounded UDS protocol, not `status` (can auto-start), general stats (legacy zeros, extra IDs) or a second SQLite connection (sidecar and consistency risk). Check owner and mode before connecting (socket 0600, parent 0700, DB regular 0600); verify same-user peer before sending a namespace, omit identity/cwd. Bound connect, handshake and one probe together to five seconds, no retry. Missing/refused socket, timeout, contract rejection, unsafe modes or dead writer fail independently. A compatible peer without the capability warns; do not send an unsupported request or substitute a stats zero. Surface `anchors` and `agent_decisions` availability independently of package version.

Advertise only on UDS, require verified same UID at dispatch; deny generic HTTP ops and expose no MCP mapping to tools. Keep v5 and existing stats unchanged. Pass runtime dimension/model, input version, enrichment activation and writer status from the serving process. On the existing read pool compare the connection's seeded site ID to fresh `meta.site_id`, validate dimension/model and return only site agreement, admitted file identity and canonical path for internal comparison, namespace, typed metadata and scoped counts. No expected historic site is configured: matching live metadata cannot prove this is the operator's intended profile. Compare configured canonical file and device/inode before and after the request against admission, not just path or site. Reject a changed path, site or namespace and discard dependent findings. Missing evidence means unknown. Never follow a peer-supplied path to inspect another database.

In one short read snapshot, count live rows in the connection namespace. Match vectors by **both** namespace partition and memory ID (`rb-store/src/store/lifecycle.rs:384-395`). Missing takes precedence; present but wrong model or input stamp is stale; remaining rows are current relative to the daemon. `pending = missing + stale`; require checked totals equal live. Archived, orphan and foreign vectors never qualify. Bound query work and release readers on timeout; busy, failed, conflicting or partial samples are unknown, not empty. Compare input convention to this build separately. Warn on pending rows, incompatible convention or empty corpus. Current stamps prove neither vector correctness nor useful recall.

Test a v5 peer that advertises decision support but not project readiness, as well as a peer with neither: contract version alone does not certify either operation. Document that additive request and response variants affect exhaustive Rust matches even though the handshake stays compatible.

### 5. Separate provider expectation, runtime, storage and cache

Share `serve.rs:31-69,158-212` selection and static provider metadata, not provider constructors. Explicit local backend or model wins over a nonblank Voyage key, then deterministic. Compare model **and** dimension: deterministic and Voyage can both be 512; MiniLM is 384. A known mismatch fails. Missing identity is unknown; deterministic always warns as non-semantic. Voyage selection warns about network exposure, never validates a key. A requested unsupported local build/model fails without fallback.

For supported local builds, reuse the five pinned files, revision and cache-root selection from `rb-embed/src/local.rs:40-111,166-207`; stream hash bounded regular files, allowing only contained cache blob links. Missing warns that first use may download, corrupt fails, unsafe/unreadable or budget-exceeded is unknown, verified means cached here only. `HF_HOME` in this shell is not guaranteed in the auto-start allowlist (`rb-config/src/lib.rs:75-108`). Never call the fetch path or infer tokenizer/runtime success from cache presence.

## Risks / Trade-offs

- Stale clients cannot self-report a command they lack → use a trusted separate build and retain unknowns rather than launching arbitrary binaries.
- File checks and same-user cooperation are point-in-time evidence, not attestation → exclude unstable observations and never call status a successful workflow. Only lifecycle fixtures and separately authorized pilot outcomes can supply that evidence.
- Read-pool contention or huge corpora → bound both server work and client wait; do not count an abandoned query as a valid sample.

## Migration Plan

The report itself needs no migration. Removing the flag/probe restores previous behavior; old peers remain usable. Publish the following **operator-only** sequence separately from running doctor:

1. Before starting upgraded binaries on old data, stop hosts, auto-start clients, daemons and other DB users. Preserve original binaries/configuration and a private, verified consistent offline rollback copy of the entire store including required sidecars. Never copy just a live main file. Prove rollback with the matching old build on an isolated disposable clone, with separate socket and DB. Stop if quiescence or consistency is uncertain.
2. Rehearse upgrade on another disposable copy first. Older `backup` commands need not produce recovery snapshots. The current reader accepts checksum-contiguous schemas 019–022 only (`rb-store/src/store/snapshot.rs:183-192`); normal startup can migrate. On supported schema take private v2 JSON backups per affected namespace, rehearse `restore --recovery` dry-run and actual restore into isolated fresh targets with matching namespace/model and stopped services. Verify data, restrictions and history. Portable exports and one namespace backup are not whole-store rollback.
3. Only after explicit approval change provider across the shared DB. Prefer testing local MiniLM separately before remote disclosure. Restore matching settings or, for intentional cutover, follow `README.md:595-616`: stop clients, preserve rollback, accept once, clear opt-in, reembed until `scanned=0`, fix skips and recheck coverage. A project count cannot certify other namespaces. Roll back offline to the verified copy with its matching binaries/settings, never by opening migrated state with an old writer.
