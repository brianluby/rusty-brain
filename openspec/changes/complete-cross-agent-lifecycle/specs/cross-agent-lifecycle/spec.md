# Spec Delta

## Purpose

Let a developer change coding agents in one project without confusing an installed hook, a prepared preview or an explicit lookup with verified native continuity.

## ADDED Requirements

### Requirement: Evidence is scoped to the host and operation
A support claim SHALL identify the host, version, mode, operation, limitations and evidence. New native support SHALL require reviewed, sanitized, versioned native fixtures and offline replay through the shipping path. Detection, configuration, adapter replay, startup preparation, prompt delivery, capture, explicit lookup and scorecard readiness SHALL remain distinct.

#### Scenario: Incomplete evidence
- **WHEN** only a version string, generated configuration, synthetic callback, transformed event, result log or successful MCP request is available
- **THEN** the report names what was exercised and the missing proof; it does not promote native support or mark a skipped operation passed
- **AND** absent, contradictory or unrecognized evidence leaves new behavior disabled and gives the operator a safe next step

#### Scenario: Qualification without live services
- **WHEN** a maintainer replays a release candidate
- **THEN** the evidence preserves ordered events, real turn and session boundaries, observed absences and sanitization provenance without requiring personal profiles, credentials, inference, production data or telemetry

### Requirement: Project-bound event admission
Native capture and injection SHALL require an attributable host session and project directory, use the existing namespace resolution order, and keep pending observations, read sets and retries separate across agents and namespaces. A missing or conflicting identity, unverified delegation, or implicit global fallback SHALL NOT authorize capture, injection or a flush in another project.

#### Scenario: Switch or reused session ID
- **WHEN** a queued callback outlives a project switch, two agents reuse a session identifier, or a tool's work directory differs from the host's project
- **THEN** work stays with the originating agent, session and resolved project or is skipped if that binding cannot be established; no other session inherits its reads, summary or replay identity

#### Scenario: Upgrade encounters ambiguous legacy state
- **WHEN** a new hook sees prior session state without a verified agent binding, including a write whose acknowledgement may have been lost
- **THEN** it neither adopts that state nor resubmits the session under a new request identity; it preserves the old retry path within existing retention and reports how to finish with the matching old hooks or start a fresh session
- **AND** retries on the same supported host reuse the reserved identity across checkpoint, compaction and end

#### Scenario: Unsafe input or unavailable service
- **WHEN** an event is ambiguous, malformed, oversized, from an unowned branch, or the hook process, scratch or daemon is unavailable or times out
- **THEN** the host continues within existing processing limits, with no fabricated success, confirmation or acknowledgement; unsettled work remains retryable when available
- **AND** no raw transcript, secret, successful tool body or hidden reasoning enters persistent capture or diagnostics

### Requirement: Reference agents retain distinct boundaries
Claude Code and OMP SHALL preserve their existing ownership, retrieval, bounded capture and read-set behavior. A reference path SHALL NOT establish support on another host.

#### Scenario: Claude Code reference
- **WHEN** startup, a submitted prompt, a tool result, Stop, pre-compaction and session end are replayed
- **THEN** eligible context uses the matching startup or prompt event, Stop stores nothing, pre-compaction retains pending work and successful end settles only the consumed snapshot

#### Scenario: OMP reference
- **WHEN** the project-local extension runs from its discovery directory, receives a first prompt, then a switch, branch or tree transition and shutdown
- **THEN** it prepares startup and prompt recall within one budget, avoids duplicate startup on resume, checkpoints without closing on a cancelled transition and drains owned work at shutdown
- **AND** no native compaction callback is claimed on the strength of adapter parsing alone

### Requirement: Codex boundaries require independent proof
Codex SHALL preserve observed shell and file activity without treating tool completion as a session end. Native Stop SHALL remain a capture no-op absent verified boundary semantics. Only a proven repeatable safe boundary may checkpoint and only a proven terminal boundary may settle a session. Compaction SHALL be evaluated independently and SHALL NOT establish ordinary shutdown coverage.

#### Scenario: Multiple edits before an unverified Stop
- **WHEN** recorded single-file and multi-file `apply_patch` events precede an unclassified Stop
- **THEN** all safe directive paths, including rename source and destination when present, remain in scratch, not patch text, hunk lookalikes or unsafe paths
- **AND** Stop neither stores a summary nor clears scratch; no success is inferred from prose

#### Scenario: A Codex boundary is qualified
- **WHEN** ordered native traces prove a repeatable safe boundary with later work or a distinct once-only end with no later work
- **THEN** the matching version and mode can use a retaining checkpoint or terminal settlement respectively; turn counts inferred from output lines, ambiguous cadence or missing evidence authorize neither change

#### Scenario: Compaction or checkpoint and retry
- **WHEN** an admitted pre-compaction or checkpoint follows substantive work, repeats unchanged, then more activity occurs
- **THEN** the first acknowledged projection remains current until changed work supersedes it, with prior activity and reads retained; a lost response retries the original request
- **AND** compaction instructions or an unverified transcript path cannot establish human decisions

### Requirement: OpenCode native capture is gated separately from adapter replay
OpenCode SHALL require proof of project-local plugin loading, session ownership and ordered native event forwarding before installer support. A verified bridge SHALL forward attributable tool events to local hooks and use idle only as a repeatable checkpoint. Deletion or an unverified compaction notification SHALL NOT be treated as terminal or as evidence of pre-compaction.

#### Scenario: Adapter works but plugin loading is unproven
- **WHEN** only recorded or reshaped adapter inputs fold through idle
- **THEN** that capture result remains identified as adapter-level and explicit installer selection continues to report deferred support without writing files

#### Scenario: Tool completion and repeated idle
- **WHEN** a qualified plugin receives a shell command and a patch followed by two idle notifications, then a new edit and another idle
- **THEN** the first checkpoint includes both observations with OpenCode provenance, the duplicate does not rewrite it and the new edit produces one superseding summary retaining the original work
- **AND** missing session ownership or a conflicting directory never falls back to the plugin process directory

### Requirement: Owned and reversible installation
Installation SHALL preserve unrelated configuration and permissions. Preview and status SHALL be non-mutating. A new OpenCode installer SHALL require explicit project selection, reject global scope, and support repeatable install, upgrade, status and uninstall only for verified owned artifacts. No host SHALL receive new tool grants, trust bypasses or automatic full-toolset activation.

#### Scenario: Ownership conflict or failed upgrade
- **WHEN** an asset is modified, unowned, symlinked or unsafe, or activation fails partway through an upgrade
- **THEN** installation reports the conflict or failure without replacing user changes; it restores the last intact owned state or reports a safe manual recovery if concurrent edits preclude restoration
- **AND** uninstall preserves unrelated plugins, hooks, user edits, trust settings and stored memories even if the host binary has disappeared

#### Scenario: Repeat installation
- **WHEN** an approved project installation is previewed, installed twice and removed
- **THEN** preview writes nothing, only one registration is active, status distinguishes presence from execution, and removal leaves no owned active registration

### Requirement: Native prompt retrieval requires a verified consumer
Codex and OpenCode SHALL advertise prompt retrieval only after evidence demonstrates both an attributable prompt and a host-consumed model-context channel. Supported delivery SHALL use the shared bounded, untrusted, warning-preserving retrieval path. Preparing a response SHALL NOT be represented as host acknowledgement or use.

#### Scenario: Only startup or display output works
- **WHEN** the only known channel is a startup response, user notification, an explicit tool or an unverified prompt callback
- **THEN** prompt retrieval stays unsupported and no speculative prompt handler is installed; documentation distinguishes explicit access from injection

#### Scenario: Qualified prompt channel
- **WHEN** a verified prompt yields relevant, stale or disputed records, no eligible records, or a timeout
- **THEN** only eligible, budget-fitting previews with their handles and applicable warnings enter model context as untrusted data; no empty or failed result invents guidance or a read

### Requirement: Explicit decision reads are distinguishable from injection
A host-reported decision lookup SHALL count as an explicit read only for a verified complete successful Rusty Brain `decision_get` result with one available holder, matching normalized keys and agreeing views. Only that holder UUID SHALL be recorded as recalled. An explicit read SHALL NOT alone create a summary or change policy.

#### Scenario: Isolated read with a decoy UUID
- **WHEN** no startup or prompt has injected A, a verified callback returns A plus another UUID in its rationale, and the session later performs substantive work
- **THEN** only A is recorded as recalled and eligible for the summary's `derived_from` link, even if contested; its warnings remain visible
- **AND** an injection-only control remains injected, not recalled, and later injection never downgrades an explicit read

#### Scenario: Unproven or conflicting result
- **WHEN** a result is absent, restricted, failed, truncated, oversized, contradictory, unsupported or only a request, replay receipt, shell text, history or impact output is observed
- **THEN** no explicit read or dependency is inferred from that event, even if an ID is present or the underlying MCP call succeeded

### Requirement: Four-agent handoff preserves the exact decision and warning
A handoff across Claude Code, OMP, Codex and OpenCode SHALL distinguish each native route from explicit CLI or opt-in MCP access in one project. It SHALL preserve the exact current holder, rationale, source evidence, trust and warning state across explicit replacement, without relinking earlier summaries or exposing a different project's data.

#### Scenario: Replacement leaves a visible dependency warning
- **WHEN** Claude Code's leg records A for `database/production`, OMP explicitly reads A and folds substantive work into S, Codex's leg explicitly supersedes A with B, and OpenCode's leg inspects the outcome
- **THEN** fresh exact reads return B, history retains A and its recorded evidence, S still depends on A, impact for A names S as superseded-source dependent, and returning S through recall discloses pending review
- **AND** an old receipt is not current ownership, stale replacement fails, another project sees neither answer nor warning, and CLI or MCP legs do not count as native coverage

#### Scenario: Tool or runtime skew
- **WHEN** the selected executable lacks decision commands, the daemon lacks `agent_decisions` or `anchors`, or the MCP host has not opted in and authorized the call
- **THEN** the affected route is reported unavailable with upgrade, restart or opt-in guidance; only a separately verified exact route can substitute, never ranked recall
- **AND** the default six advertised MCP tools and existing approval boundaries remain unchanged
