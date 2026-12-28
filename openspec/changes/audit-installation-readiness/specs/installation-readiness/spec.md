# Spec Delta

## Purpose

Let operators check one project's local installation before rollout without changing it or mistaking configuration for successful capture, retrieval or recovery.

## ADDED Requirements

### Requirement: Project report and evidence states
`rusty-brain doctor --project` SHALL report the same findings, sources, reason codes and safe next steps in human form and via global `--json`. Each check SHALL distinguish observed success, warning, failure, unknown and not applicable. Exit SHALL be nonzero for failures; zero SHALL mean no hard failure, not readiness. Plain `doctor`, `stats` and `status` SHALL retain their existing contracts.

#### Scenario: Warning with no failure
- **WHEN** the service is coherent but runs the deterministic provider
- **THEN** project output explicitly warns that vectors are non-semantic, even if ordinary doctor returns `ok: true` and `failed: 0`
- **AND** the project summary distinguishes warnings and unknowns from a clean check and never certifies recall quality

#### Scenario: Partial inspection
- **WHEN** configuration is invalid or a required check fails
- **THEN** the report identifies the failure, marks dependent facts unknown and continues independent checks without silently using defaults

### Requirement: Non-mutating and confidential inspection
The audit SHALL use bounded local inspection only. It SHALL NOT start services, execute discovered binaries or repository-controlled commands, contact remote services, load or fetch models, run inference, perform retrieval, change files or stored data, record telemetry or invoke repair. All outputs including errors and logs SHALL be limited to safe classifications, public build facts, comparisons and scoped counts.

#### Scenario: Pin acceptance requested
- **WHEN** `--accept-namespace-override` accompanies project doctor in either argument order
- **THEN** the command refuses before resolving or writing any pin

#### Scenario: Hostile local inputs
- **WHEN** PATH contains traps, a hook embeds a shell command, or configuration, paths, environment and peer errors contain planted secrets or terminal controls
- **THEN** no trap executes and neither output stream includes raw inputs, paths, identifiers, secrets, commands, memory content or untrusted error text
- **AND** unsafe, oversized or unreadable evidence is not mistaken for missing configuration

### Requirement: Project selection and scope
The audit SHALL distinguish the effective namespace source and type from override-free repository detection, flag masking and divergence, and report socket, database and provider setting sources without revealing values. Comparisons across CLI, MCP and hook contexts SHALL require known inputs; matching namespace selection SHALL NOT imply authorization or global fallback consent.

#### Scenario: Override hides committed identity
- **WHEN** a CLI flag overrides the environment, a committed project name differs and an uncommitted edit is present
- **THEN** the flag wins, the masked repository result and worktree divergence remain visible as comparisons, and no other namespace is queried
- **AND** a known differing hook or MCP selection is flagged while an unavailable host environment remains unknown

#### Scenario: Weak or uncertain identity
- **WHEN** frontmatter is unpinned and divergent, only directory fallback exists, or repository discovery is unsafe
- **THEN** the report distinguishes ignored claims and fallback risk from unavailable evidence and never probes a guessed or global namespace

### Requirement: Binary and agent status
The audit SHALL distinguish the executing build, PATH resolution, sibling binaries and configured targets for CLI, hooks and installer. It SHALL separate per-host capability evidence, executable discovery, project and supported global wiring, and MCP policy from actual host loading, event delivery, durable capture and recall. Version equality alone SHALL NOT establish feature parity.

#### Scenario: Same package version, different capabilities
- **WHEN** another CLI has the same package version but lacks `decision` or `restore --recovery`, or a daemon lacks required capabilities
- **THEN** a different binary is flagged without running it or inferring its features from a version; only observed parser support and advertised daemon capabilities establish which features are present or absent on those components

#### Scenario: Wiring is not delivery
- **WHEN** an owned JSON marker survives a missing event, a configured hooks target is missing, or the launch directory lacks the OMP extension present at the Git root
- **THEN** each affected scope reports drift or absence rather than a working integration; a runtime target override is flagged separately
- **AND** unsupported scopes, partial support and unverified lifecycle delivery stay distinct even for an exact static match

#### Scenario: MCP is independent
- **WHEN** only an MCP entry or tool permissions are present
- **THEN** neither implies native hooks, a running server or successful tool use; the report distinguishes six default advertised tools from explicit full-toolset opt-in without changing either

### Requirement: Bound daemon evidence to the configured project
The audit SHALL check socket and database safety, local daemon reachability, protocol compatibility and writer liveness separately. It SHALL attribute service data to a project only when namespace, configured file, admitted file and site evidence agree. A known mismatch SHALL fail; missing or unverifiable evidence SHALL NOT establish agreement.

#### Scenario: Wrong or replaced database
- **WHEN** a socket serves another namespace or file, the file was replaced at the same path even with a copied site ID, or the admitted site's identity differs from stored metadata
- **THEN** the audit fails the comparison and withholds project counts and provider conclusions from that response

#### Scenario: Absent or older daemon
- **WHEN** the socket is absent, times out, rejects the protocol or lacks the project probe
- **THEN** absence, timeout and protocol rejection fail the service check, while lack of probe support warns about compatibility; no daemon is started or database opened to compensate, and unverified service, site and vector facts remain unknown, not zero

### Requirement: Embedding evidence and coverage
The audit SHALL distinguish configured provider, compiled support, local cache, serving provider, stored model and dimension, and current input convention. It SHALL report live project totals and disjoint missing, stale-present and current vector counts from one consistent observation. Unknown, empty, incomplete and non-semantic SHALL NOT count as verified semantic coverage.

#### Scenario: Missing local model or unavailable backend
- **WHEN** local is requested with a remote key also present
- **THEN** local takes precedence, missing build support or unsupported model fails, and missing, corrupt, verified or inaccessible pinned files are distinguished without falling back or downloading
- **AND** neither cached files nor credential presence proves inference works

#### Scenario: Enrichment is separately configured
- **WHEN** the embedding provider is local or deterministic but an external enrichment endpoint is configured or active
- **THEN** the audit warns separately about potential content disclosure, distinguishes configured from running enrichment, and never prints an endpoint, sends a request or claims the installation is offline

#### Scenario: Space or input mismatch
- **WHEN** configured, serving and stored models or dimensions conflict, including same-dimension provider changes
- **THEN** the mismatch fails and no migration runs; missing metadata or incompatible input-version evidence prevents a clean coverage claim

#### Scenario: Mixed and empty projects
- **WHEN** one live row lacks a vector and has stale stamps, another has an old vector, a third is current, and archived and foreign vectors exist
- **THEN** live is three, missing one, stale-present one, current one and pending two; foreign and archived data do not contribute
- **AND** an observed empty project is distinct from a failed read, a legacy default zero or a database-wide vector count

### Requirement: Safe next steps
Operator guidance SHALL separate inspection from explicit recovery and model migration, cover old installations that cannot make or restore current recovery backups, and never recommend automatic acceptance, deletion or a live bare-file copy.

#### Scenario: Legacy installation or deliberate model change
- **WHEN** binary or schema compatibility is uncertain or the operator wants semantic vectors in a different space
- **THEN** guidance requires quiescing all clients and autostarts, verified offline rollback material with compatible binaries and a disposable rehearsal before upgrade, then trusted recovery verification on supported schema before any deliberate cutover
- **AND** it distinguishes namespace backup from whole-store rollback and pending retries from completed re-embedding
