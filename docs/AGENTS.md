# Agent Support

rusty-brain is a cross-agentic memory system. OMP is the active scorecard
transport and can select configured models; OpenCode and Codex remain
first-priority adapter targets, while Hermes is discovery-gated (see
`docs/prds/2026-06-23-cross-agentic-agent-parity.md`).

The source of truth for per-agent support is the capability matrix in
`crates/rb-agents/src/capability.rs`. The README table is a rendered copy,
guarded against drift by `crates/rb-agents/tests/capability_docs.rs`. Every
agent is scored on four dimensions:

| Dimension | Meaning |
|---|---|
| capture | tool/session events are folded into memories automatically |
| retrieval | relevant memories are injected back into the agent's context |
| config | `rusty-brain-install` can wire the hooks into the agent's config |
| scorecard | `scripts/memory-scorecard.sh` can measure memory value for the agent |

Statuses are honest by design: `partial`/`unsupported`/`unknown` mean exactly
that, and unsupported paths fail with actionable messages rather than silently
succeeding.

## Shared capture contract

**Upgrade boundary:** finish sessions and drain retries with the matching old
hooks before switching. Back up the store and keep the prior binaries and
owned assets. Upgrade hooks and bridges together, then restart hosts and the
matching daemon. Do not overlap old and new writers. A v2 scratch file binds
one adapter, namespace and session, with a separate adapter-specific fold
receipt. A retained legacy file cannot establish that ownership. On refusal,
finish with the old installation in isolation or start a fresh session ID;
never delete pending files to unblock capture. Normal activity expires after
24 hours, but replay state may be retained for 30 days. To downgrade, drain
new sessions first, remove only intact owned assets with their installer,
check for concurrent edits, restore matching tools and restart in fresh
sessions. Do not replay across generations or replace edited host settings.

Events need a host session and an available absolute project directory, not a
tool argument. Unresolved, conflicting, delegated or implicit-global events
continue without capture or injection. Namespace isolation is logical: separate
security domains need separate protected stores and sockets with OS isolation.

- Hooks continue on handled errors/panics and exit zero. The five-second
  connect/capture timer is cooperative (connection timeout: two seconds), **not
  a whole-process deadline**. Waiting for stdin EOF, synchronous preprocessing,
  filesystem operations, or stdout can stall. Transcript parsing and scratch
  pruning run on blocking workers; shutdown does not join abandoned workers.
- Hook envelopes are capped at 1 MiB plus an oversize sentinel. Namespace
  pins/config/frontmatter files must be regular, whole-file inputs at most 1 MiB;
  oversized/special files are ignored, not prefix-interpreted. Committed `HEAD`
  configuration is capped while collecting Git stdout, including an overflow
  sentinel, and rejected whole if oversized. An invalid nearest `CLAUDE.md`
  does not expose an ancestor override.
- Regular transcript files retain an initial-goal window plus recent evidence:
  at most 1 MiB read including tail-boundary inspection (up to 256 KiB initial
  and 768 KiB tail for larger files), and 4000 selected records. Complete aligned
  tail records survive; only a fragmented first tail record is discarded.
  Omitted, partial, malformed or truncated evidence marks the digest incomplete.
  Skipped-byte counts are explicit; skipped-line counts cover known records only,
  not an unseen middle window.
  Adapter-side omitted bytes/records are unknown from the retained envelope;
  confirmed-fact context and summaries report them as unknown, never as local zeroes.
- PreCompact, SessionCheckpoint and SessionEnd share one fold: a superseding
  activity summary plus independently recallable user-confirmed decisions,
  preferences and constraints. Each digest retains at most 30 confirmed and
  30 other evidence entries. Assistant proposals, bare “yes”, quoted/planning/
  rejected statements and assistant success claims do not become confirmed policy.
  Fenced contents are excluded from confirmation and adoption. Scoped adoption
  requires one complete retained named assistant proposal (`Adopt proposal: subject`
  or `yes, use that for subject`), even when the wider window is incomplete.
  Assistant `Proposal: subject: value` supplies a named proposal, not confirmation.
  Statement-leading proposal rejection remains unconfirmed; labeled policies such as
  `Constraint: review: reject proposals that include secrets` and
  `Correction: auth: reject anonymous requests` remain confirmed.
  Statement-leading `propose`/`I propose`/`we propose` indicates planning;
  proposal terminology and generic planning words inside explicitly confirmed facts
  do not remove confirmation (for example, `I confirm` a `"could not connect"` error).
  Bare task imperatives and `must not`/`should not` substrings alone do not confirm
  policy; use labeled facts or explicit decision/preference/confirmation language.
  Explicit `Preference:` and `I prefer` statements retain the preference type even
  when their values contain `must not`/`should not`; they are not constraint-only recall.
  `Decision: subject: value` (or `Decided: subject: value`) and
  `Correction: subject: value` permit ordered, explicit same-session correction:
  obsolete retained evidence is not admitted,
  and every known earlier matching-subject fact is retired after the correction
  is durable, except human-curated facts. Retirement rechecks protection in its
  transaction; refusals remain unretired in scratch. Failed retirements retry
  even when the correction is already recorded.
  Hook-origin writes cannot mark memories curated, and hook metadata updates
  cannot carry mark/unmark intent; deliberate CLI/MCP edits remain available.
  Stored corrections still filter obsolete evidence and finish pending retirement
  when their original transcript records leave the next bounded window.
  Matching uses persisted redacted subject/source identities, including replacement lineage.
  Ambiguous conflicts remain unresolved. Compaction custom instructions alone
  have no verified conversational role.
  If the latest matching predecessor is curated, a refused correction is not
  retried as an independent fact or presented as settled policy. Resolve the
  conflict explicitly; a subsequent fold can retry the original request.
- A summary needs a retained human task or decision, a session-attributed file
  mutation, a named command or a useful redacted failure. Statuses, proposals,
  generic errors, window diagnostics and reads alone are not activity. Only
  reported paths appear in the summary and its file anchors; a dirty working
  tree does not identify who made an edit. Shell commands do not imply paths.
  An unavailable transcript need not prevent the first useful scratch summary,
  but it cannot replace a prior transcript-backed summary with a partial copy.
- Repeated boundaries reuse an acknowledged summary. Changed evidence, listed
  file hashes or selected dependencies can supersede it, but changed diagnostic
  counts alone do not. If retention purges a summary, only new work can replace
  it; a missing predecessor creates no synthetic archive.
- Source context carries actual message IDs when supplied, record byte offsets
  or OMP branch positions, text-line order and window/status metadata; missing
  IDs are not invented. Attribution is not authority: hook-confirmed user facts
  retain daemon-derived `agent_attested` trust. Mixed activity summaries do not
  claim measured success merely because a command ran; tool outcomes distinguish
  observed success, failure and unknown status.
  Explicit failures retain the first nonblank error/stderr/message/content string;
  otherwise they record `tool reported an error`, including for nonmutation tools.
- A per-session 128-source identity ledger survives end/checkpoint resets.
  Repeated source facts keep their IDs; exhaustion is reported and stops new
  fact admission instead of evicting identities. Active scratch reserves request
  identities before sending. A lost reply can be replayed across different
  boundaries, including for facts whose source statement is still available.
  Replay is best-effort, not exactly once: expiry, lost scratch, missing future
  callbacks or an older daemon without replay support can prevent recovery.
  Redaction and instruction filtering precede summary persistence;
  directive-shaped legitimate constraints can
  still be dropped by the retained safety filter.
  Hook remember receipts name the final survivor after write-time deduplication,
  including an older curated row, so the ledger does not record a suppressed row.


## Explicit procedural memories

Use `bug_fix` for a specific repair or `code_pattern` for a reusable approach.
These existing types classify a record; they do not prove its steps work.
Start with explicit agent-authored capture, not an automatic extractor.

Put the outcome first so a compact summary cannot turn a failed attempt into
a validated repair:

```text
SUCCESS in <tested scope> / FAILED attempt, not validated / UNTESTED proposal, outcome unknown.
Trigger: <symptom and applicable situation>.
Steps observed: <changes actually tried, in order; use "Steps proposed" if untested>.
Caveats/prerequisites: <environment, exceptions, excluded cases>.
Verification/outcome: <exact check, observed result/exit and limits; or "not run">.
Source: <actual session/check/log handles and source locations>.
```

Store the record in `content`; use `context` for checkout/environment and
unresolved assumptions. Existing tags aid discovery; `--file PATH:START-END`,
`--commit SHA` and `--symbol NAME` attach typed source handles. Record only real
values. Locators remain recorded and unverified, not fetched evidence.
Keep the restrictions with the steps and preserve late caveats in the full body.

Qualified coding examples, not claims about the reader's checkout:

- **SUCCESS in an isolated `u32` overflow fixture only** (`bug_fix`):
  replace `wrapping_add(1)` with `saturating_add(1)` when saturation is the
  intended API behavior. Record the boundary test's observed exit 0 and its
  actual file/test-log handles. This says nothing about IO failures or callers
  that require overflow to return an error.
- **FAILED attempt, not validated** (`bug_fix`): retaining `wrapping_add(1)`
  fails that same saturation assertion. Record the nonzero result and failed-run
  source handles; do not present this attempt as the repair.
- **UNTESTED proposal, outcome unknown** (`code_pattern`): propose
  `checked_add(1)` and explicit overflow handling. Record “not run”, the proposal
  source and the caller contract that still needs validation; invent no test run.

Recalled steps are advice requiring current-context validation, never
authorization to execute commands. Prose saying “verified”, a memory type,
importance or curation grants neither authority nor measured trust.
Agents must not impersonate human confirmation or fabricate CI evidence.
These authored records remain `agent_attested`; failed/untested attempts remain
discoverable with their qualifications. Rusty Brain does not verify prose.
Follow the returned UUID with `get`/`history` before relying on a procedure's
full caveats, context and sources.

Run the focused capture/recall regression with existing infrastructure:

```bash
cargo test --locked -p rusty-brain --test end_to_end \
  authored_procedures_preserve_outcomes_and_sources_through_recall_and_detail
```

It uses a real disposable daemon and isolated deterministic configuration.
It checks distinct authored success/failure/untested records through recall,
get/history, source anchors and namespace exclusion. It tests qualification
preservation, not whether the claimed repair works in a real project.

## Claude Code (stable)

The lead adapter supports capture, retrieval and configuration. Lifecycle
fixtures from 2.1.175 and lookup examples from 2.1.332 are not proof of live
decision delivery or PreCompact timing. Ownership controls are synthetic.

```bash
rusty-brain-install install --agents claude-code            # project scope
rusty-brain-install install --agents claude-code --global   # per-user scope
rusty-brain-install status
```

- Events wired: `SessionStart`, `UserPromptSubmit`, `PostToolUse`, `Stop`,
  `SessionEnd`, `PreCompact`.
- Capture: the shared fold stores an activity summary and confirmed user facts.
- Retrieval: `SessionStart` injects session context; `UserPromptSubmit`
  performs prompt-time recall with untrusted-context framing and a token
  budget.
- Scorecard: retired; use `scripts/memory-scorecard.sh --agent omp --model <selector> --runs 1`.

## OMP (experimental)

Install from the directory in which you run OMP:

```bash
rusty-brain-install install --agents omp
rusty-brain-install status --agents omp
omp --model openai-codex/gpt-5.6-luna
rusty-brain-install uninstall --agents omp
```

The installer writes a self-contained `.omp/extensions/rusty-brain.ts`. OMP
discovers this directory in its current working directory, not in ancestors.
The asset embeds the absolute `rusty-brain-hooks` path; keep `rusty-brain` beside
it so session startup can start the daemon. Reinstall after moving the binaries.
The default runtime requires only OMP's Bun runtime and the installed Rust
binaries, not this checkout. `RB_OMP_HOOKS_BIN` overrides the embedded path for
explicit testing. Model selection stays in OMP, not in the extension.

**Ownership:** a SHA-256 comment covers the installed source. Intact old versions
can be upgraded; a changed or unowned file is never silently overwritten or
removed. `status` reports `drifted` and fails for ownership conflicts. Move your
customized file outside the discovery directory before reinstalling, keeping a
backup if needed. Symlinked asset paths are rejected. `--dry-run` validates without
writing. Explicit `--agents omp --global` fails: OMP supports project scope only.
Without `--agents`, global install/status/uninstall select only supported global
installers and skip OMP.

**Lifecycle:**

- A fresh `session_start` asks the hooks binary to bind the session's project
  without contacting the daemon. It marks startup preparation as pending.
  Anonymous managers cannot authorize capture. Queued callbacks carry their
  original namespace and skip on disagreement. There is no registered native
  compaction callback. The first `before_agent_start` connects, auto-starts the daemon if
  needed, and performs deferred preparation of stable context and prompt-relevant
  memory in one hidden, agent-attributed message under one 600-token budget,
  including the shared untrusted-data framing. Full UUID handles lead to exact
  `get`/`history` detail; previews are not complete claims.
- Later prompts suppress unchanged stable previews. A changed or unavailable
  current state produces a correction rather than silently treating old text as
  current. If the bridge drops a prepared correction, the next prompt warns
  that earlier previews are unverified. Bridge acceptance is not proof that
  the host displayed or retained the message.
- Failed startup preparation retries on the next prompt. Successful empty
  preparation does not keep retrying startup.
- Cold `--resume` also emits `session_start`. Retained conversation, compaction
  or Rusty Brain custom-message entries select resume semantics rather than
  re-injecting a startup block. Missing branch history is treated conservatively
  as resumed/unknown; current query recall remains available.
- `tool_result` records native `write.path`, hashline `edit.input`/`patch` paths
  (including moves/removals), and shell commands in redacted per-session scratch.
- Before switching or branching, a checkpoint folds the old session without
  clearing scratch. Cancelled transitions are safe; later folds supersede it.
- `session_shutdown` drains queued capture and folds bounded user/assistant
  branch text. The adapter retains the initial goal plus recent evidence under
  a reported 256 KiB JSONL cap, preserving actual entry IDs and branch positions.
  Each entry is capped at 64 KiB so a long final assistant response cannot consume
  the entire recent window before the preceding user turn is considered.
  Partial entries and omitted branch entries are reported; omitted byte count is
  unknown. Its view is conservatively incomplete, not equivalent to a full
  transcript. JSONL travels through stdin, not a temporary transcript file.
  Rust redacts and source-filters before persistence.
- Sessions/factories have independent state. Hooks have a 6.5-second subprocess
  deadline, bounded I/O, and fail open on missing binaries, errors or malformed
  output. A crash/forced kill can bypass shutdown; this is best-effort capture,
  not a durable event journal.

**Capture attribution (v1; reinstall the project-local extension after upgrading
hooks).** OMP 19.8.14 was checked offline, not through a live model. The
installed macOS arm64 bundle contains the prompt producer, task runner, session
manager and extension event producer. In isolation, the prompt's attribution
expression and message constructor, then `appendMessage`, were exercised with
identical synthetic text, fixed timestamp and entry ID. Direct non-synthetic
input gave `role: user, attribution: user`; the initial task dispatch options
produced `role: user, attribution: agent`. Synthetic input was developer/agent.
The installed cancellation path returned before emitting a branch event;
the positive path emitted before-branch and branch in that order. The branch
and tool event constructors were exercised with synthetic names,
paths and results. The installed MCP name producer emits `mcp__rusty_brain_get`,
`mcp__rusty_brain_recall` and `mcp__rusty_brain_context`. Its result producer
can append a fenced duplicate view; `details.structuredContent` is authoritative.
The callback emits `toolCallId`, `toolName`, `input`, `content` and
`isError`. The task producer sets header `forkTrigger: task` for persisted task
sessions. The bridge skips those sessions. Unsupported: unmarked delegated
traffic, missing attribution, shell-indirect MCP, and proof of host delivery.
Host attribution is not authentication: programmatic prompts can default to
user attribution too. No session history, credentials, or inference were used.

`scripts/tests/omp-extension.test.ts` replays the sanitized v1 shapes. Its
cancellation, cold resume, tree divergence, absent ID and disposal sequences
are synthetic callback tests, not live transition traces. A first observation
quarantines the retained prefix. Before tree navigation, the extension
checkpoints the current branch without closing it. Cancelling keeps the
session open; rewinding or jumping to an existing descendant excludes the
destination history and admits only subsequent local turns.
A role alone, an anonymous session or a
legacy/contradictory JSONL window cannot confirm policy. Claude Code also
excludes sidechains, foreign sessions and copied prefixes. Ambiguous trailing
parent input is dropped until a local request marker. Claude transcript
ownership cases are synthetic; see the fixture README for recorded hooks.

**Historical live verification:** OMP 18.2.4, Bun 1.4.2, separate bounded
`openai-codex/gpt-5.6-luna` and `openai-codex/gpt-5.6-terra` live pairs. Native
project discovery, write capture, shutdown storage, subsequent recall after
archiving the original seed, and placebo isolation passed. See
[`eval/omp-extension-verification.json`](eval/omp-extension-verification.json).
This is transport/lifecycle evidence, not model-quality or scorecard efficacy.

The bounded native-callback fixture exercises the installed asset with real hook
processes, a disposable daemon/store, prompt injection and recall (no live model):

```bash
bun crates/rb-install/tests/omp_capture.ts target/debug/rusty-brain target/debug/rusty-brain-hooks
```

The compact-context tranche exercised installed native callbacks with real hook
processes and disposable data. On 2026-10-16, authenticated OMP 18.8.6 with
`litellm/deepseek-v4.1-flash` also passed startup, UUID-followed exact late-detail
recovery, unchanged-preview suppression, supersession correction, namespace and
zero-confidence poison exclusion, MCP get/history, and actual persisted-session
resume. The cold-resume check found and fixed duplicate startup preparation.
Returned text estimates were 201/265/203 tokens across the recorded preparations;
the unchanged prompt emitted no duplicate stable preview and resume emitted only
query-specific text. These include framing/handles, not full host envelopes or
provider billing. See [dated verification evidence](eval/2026-10-16-closeout-verification.json).
This is lifecycle/detail-access evidence, not universal model-level poisoning
resistance, generated-answer quality, or a completed N=5 efficacy scorecard.

**Troubleshooting:** start with a trusted build's `doctor --project` from the
actual OMP launch directory. Verify the extension and its hooks target there.
`--no-extensions` disables native discovery; explicitly pass
`--extension .omp/extensions/rusty-brain.ts` when using it. If OMP ignores the
asset because of discovery settings or ignore rules, use that explicit path.
There is no MCP server or special memory tool to enable.

The scorecard explicitly loads `scripts/scorecard-omp-extension.ts`, a re-export
of the same shipped runtime, and replays thirteen shared scenario rows. Its
fresh profiles require provider environment credentials or configured broker
environment variables; local profile credentials are not copied. Use concrete
model selectors (or provide the role through `PI_SLOW_MODEL` for `@slow`).
Do not pool outcomes across models. See
[`eval/scorecard-controls.md`](eval/scorecard-controls.md) for receipts and controls.

## Codex (experimental)

```bash
rusty-brain-install install --agents codex            # writes <project>/.codex/hooks.json
rusty-brain-install install --agents codex --global   # writes ~/.codex/hooks.json
```

- Events wired: `SessionStart`, `PostToolUse`, `Stop`, `PreCompact`.
- Capture — **partial**: shell (`Bash`) tool use and `apply_patch` file edits
  are captured into the per-session scratch, but Codex's native `Stop` stays
  mapped to canonical `Stop` (no fold). `PreCompact` routes to a retaining
  fold **if delivered**; the fixtures do not establish its timing, an ordinary
  fold or a terminal event. The terminus mapping is fixture-gated: it will not
  be promoted until a recorded Codex lifecycle fixture proves whether `Stop`
  fires per-turn or per-session
  (`docs/plans/2026-06-26-cross-cli-terminus-mapping.md`).
  `apply_patch` capture is live-fixture-verified: Codex emits `PostToolUse`
  for it since 0.123.0 ([openai/codex#16732](https://github.com/openai/codex/issues/16732)),
  carrying the raw V4A patch under `tool_input.command`. Every directive path
  is recorded — `*** Add|Update|Delete File:` plus the `*** Move to:` rename
  destination (a rename records both source and destination), including
  multi-file patches. Parsing is hunk-aware (patch CONTENT inside `@@` hunks
  is never treated as a directive) and paths are vetted (leading `./`
  stripped; empty, absolute, and `..`-traversal paths rejected — V4A paths
  are relative-only by spec). Recorded from codex-cli 0.144.1, see
  `crates/rb-hooks/tests/fixtures/codex/` and
  `docs/follow-ups/2026-06-02-codex-apply-patch-capture.md`.
- Retrieval — **unsupported**: the closest equivalent to Claude's
  `UserPromptSubmit` injection is Codex's `SessionStart` context injection
  (prepared via `hookSpecificOutput.additionalContext`), whose consumption is unproven.
  Native `UserPromptSubmit` payloads parse to `Other` and are not acted on
  until a recorded fixture verifies their shape. There is no prompt-time
  recall for Codex today; do not assume parity.
- Scorecard — **skipped** with `phase=capture`:
  `scripts/memory-scorecard.sh --agent codex --runs 1` prints a
  machine-readable skip line and exits 0.

## OpenCode (experimental)

- Capture — **partial, adapter replay only**. A directory-bound `session.idle`
  checkpoints accumulated work, retaining it across repeated idle and later
  edits. Neither deletion nor `session.compacted` authorizes a fold. The 1.17.5
  logger flattened callbacks; the patch example was derived from CLI output.
  Missing session or directory metadata cannot be supplied by a tool workdir.
- Config — **deferred**. The historical logger was explicitly registered, not
  evidence of standalone discovery. `rusty-brain-install install --agents opencode`
  reports `[E_INSTALL_AGENT_DEFERRED]` without changing files. The offline
  [fixture collector](../scripts/fixtures/opencode-logger/README.md) needs a
  harness sink and is not an installable bridge. Before enabling one, verify
  project-local load-once, ownership, ordered callbacks, unload and restart
  for the same version and mode. Until then use deliberate CLI or approved
  MCP calls. There is no plugin to remove or global install to roll back.
- Retrieval — **unsupported**: no OpenCode prompt-submission event is mapped;
  there is no recorded fixture proving one exists with a stable shape. No
  injection channel is active for OpenCode.
- Scorecard — **skipped** with `phase=config` (blocked on the plugin/config
  path): `scripts/memory-scorecard.sh --agent opencode --runs 1`.

## Gemini (experimental, descoped)

The adapter and installer exist (`SessionStart`, `AfterTool`, `SessionEnd`,
`PreCompress`), but Gemini is descoped from the cross-CLI terminus track
(2026-06-27): its native `SessionEnd` stays on canonical `Stop`, so per-tool
observations are recorded but never folded. No fixture or mapping work is
planned. Scorecard target is skipped with `phase=scoring`.

## Hermes (discovery)

Discovery-gated: no hook names, config paths, or lifecycle semantics are
hard-coded anywhere in the codebase, and no installer path exists. Known
facts, unknowns, and next steps live in
`docs/follow-ups/2026-06-23-hermes-discovery.md`. The scorecard target is
skipped with `phase=config`.

## Agent-agnostic prompt-time recall (CA6)

Recall-before-work is a product capability, not a Claude implementation
detail. The injection contract is defined once, independent of any agent's
event name, in `crates/rb-agents/src/recall_contract.rs`
(`PROMPT_TIME_RECALL`):

1. **Top-k under a budget** — at most 5 memories per prompt, each displayed
   at ≤200 chars (summary-or-first-N-chars, the W3.3 projection rule).
2. **Untrusted-data framing (W2.5)** — the shared data-not-instructions
   preamble precedes every injected block; each memory is quoted and labeled
   with provenance.
3. **Source-aware suppression** — do not repeat unchanged stable previews already
   prepared for the session. Claude `resume` injects nothing immediately; it
   preserves the preparation ledger. If that ledger expired or is missing, the
   next prompt warns that earlier context is not proven current. Zero query hits
   do not hide a needed correction or an explicit abstention.

Claude startup/clear prepares bounded decision, constraint and preference
navigation; compaction prepares constraints only. OMP combines startup
navigation with query hits at its first `before_agent_start`. Each preparation
uses one 600-token text budget. Dynamic hits are limited to five previews of at
most 200 characters; stable navigation is limited to ten entries. Matching
stable/query previews appear once, without displacing independent query hits.
An unavailable repository probe is not proof that a source anchor is current.

Per-adapter mapping (the capability matrix records the truth — never silent
parity):

| Agent | Mapped event | `retrieval` |
|---|---|---|
| claude-code | `UserPromptSubmit` (rb-hooks consumes the contract constants directly) | supported |
| omp | `before_agent_start` native extension custom message | supported |
| codex | none — native `UserPromptSubmit` payloads are fixture-gated | unsupported |
| opencode | none — no prompt-submission event fixture exists | unsupported |
| gemini | none — descoped | unsupported |

Agents without a mapped event can still get recall-before-work from their
own tooling via the opt-in loopback HTTP surface (`serve --http`, see the
README "HTTP listener" section and `docs/THREAT_MODEL.md`): `POST /recall`
with the prompt as the query and the required `x-rusty-brain-namespace`
header, then wrap the results per the contract above
(cap the item count, apply the untrusted preamble) before injecting them
into the agent's context. This is a documented integration path, not a
claim of native support — the matrix rows above stay authoritative.

## Validation

**Offline decision handoff** (no host or model required):

```bash
cargo build --locked --offline -p rusty-brain -p rb-hooks -p rb-install
bun crates/rb-install/tests/cross_agent_handoff.ts target/debug/rusty-brain target/debug/rusty-brain-hooks target/debug/rusty-brain-install
```

Use sibling artifacts from one build. The harness uses an isolated daemon,
Git checkouts, the actual installed OMP asset and synthetic callbacks, not
live host discovery. It checks explicit MCP creation of A, a reported OMP
read and dependent summary S, explicit CLI replacement by B, history and
impact inspection, the warning on S, and a second project that sees neither.
The result distinguishes **client interoperability** from **native parity**.
Codex and OpenCode replay does not qualify native lookup attribution or prompt
injection. A missing `decision` command or missing `agent_decisions` or `anchors`
capability requires a matching upgrade and restart. Do not use ranked recall
as a substitute. Full MCP requires `RB_MCP_FULL_TOOLSET=1` or `true` (case
insensitive) and separate host approval. Six tools are advertised by default.

```bash
cargo test -p rb-agents -p rb-hooks -p rb-install
scripts/memory-scorecard.sh --self-test

scripts/memory-scorecard.sh --agent omp --model @slow --runs 1
scripts/memory-scorecard.sh --agent codex --runs 1      # explicit skip
scripts/memory-scorecard.sh --agent opencode --runs 1   # explicit skip
scripts/memory-scorecard.sh --agent all --runs 1        # prints skips, runs OMP
sh scripts/memory-scorecard.test.sh                     # agent-targeting functions
```

## Troubleshooting

**Hooks don't seem to fire.** Use a trusted current CLI by absolute path and
run `doctor --project` in each actual launch directory before using installer
status (which can execute discovered binaries). Check the Git root separately:
OMP discovery is cwd-local, and other project and user hooks can overlap.
`binary_skew` means different files, not a known version order. The same version
string can identify builds with different commands. `group_drift` means a
managed hook group is incomplete or changed; `absent` under OMP means no asset
there. A matching file is not delivery. Check `RB_OMP_HOOKS_BIN`, the actual
MCP launch environment, tool registration and permissions separately. Review
the installation with trusted tools before reinstalling. Restart clients after
any change. Hooks fail open, so an ordinary host exit cannot prove capture.

**`[E_INSTALL_AGENT_DEFERRED]` when installing OpenCode.** Expected: OpenCode
needs a JS/TS plugin and has no persistent installer. The fixture under
`scripts/fixtures/opencode-logger/` demonstrates its plugin shape.

**Capture is `partial` for my agent — where did my session go?** `partial`
means a lifecycle boundary is not fully verified. For Codex, tool observations
reach the per-session scratch but no fold event is fixture-verified. For OMP,
the authorized live fixture verified `session_shutdown` folding.
Gemini remains deliberately descoped. Existing memories still recall and inject
normally.

**Scorecard prints one line and exits 0.** That is a machine-readable skip,
not a silent success. Fields: `agent`, `dimension`, `scenario`, `phase` (the
earliest blocked pipeline stage: `capture`, `config`, or `scoring`),
`status=skip`, `reason`, `detail`. A supported target that fails instead
reports per-run failures with agent and phase.

**No memories injected at prompt time.** Prompt-time retrieval is supported for
Claude Code and OMP (through `before_agent_start`). Codex and OpenCode lack a
verified native prompt channel. Any agent whose tooling can issue an HTTP request
can wire recall-before-work through the opt-in loopback listener; see
"Agent-agnostic prompt-time recall (CA6)" above.

## Session read set

While a session runs, the hooks keep a list of the memories the agent was
shown or looked up. When the session's summary is stored, it is linked to
those memories with `derived_from`, so that if one of them is later
superseded, archived or marked wrong, the summary comes up in
`rusty-brain review` as resting on it.

- **Injected:** whole memory entries in prepared context. Fetched entries
  cut by the token budget are not counted. Preparation is not evidence of
  host acknowledgement, attention, or causal use.
- **Recalled:** records returned by `recall`, `get`, `context` or an available
  `decision_get`, only when a qualified Claude Code or OMP callback reports
  a complete successful result. Codex and OpenCode lookups are unverified. A
  harness that does not report them contributes no recalled entries. OMP
  forwards bounded text blocks and any structured view to the local hook,
  without query arguments. The 256 KiB lookup cap applies to the complete
  response, not to each view separately. No inference from shell text,
  requested IDs, failures or quoted IDs.
- **Selection:** scratch keeps up to 500 distinct IDs. An explicit lookup
  upgrades an injected ID to recalled; later injections never downgrade it.
  Recalled entries take priority, then the most recently surfaced.
- **At session end:** the summary is linked to at most 50 of them, recalled
  before injected and the most recently surfaced first. A memory that can no
  longer be linked (archived since, for one) is skipped. The summary's text is
  not changed by any of this.
- **Only ids are kept.** The read set lives in the per-session scratch file
  (private to the user, like the rest of the scratch) and holds a memory id,
  the channel and the order of surfacing. It never holds what a memory says:

<!-- read-set-example -->
```json
{"read_set":[{"id":"0b6f3a52-7c1d-4e8a-9f20-3d5c8e1a7b94","channel":"injected","at":0},{"id":"c41e9d07-2a6b-4f35-8b1c-6e0d9a2f5c83","channel":"recalled","at":1}],"read_clock":2}
```

- **Recording and linking are best-effort.** Writers retry a busy lock for
  100 ms, extending only while this session's scratch changes, up to 500 ms
  total. A timeout or failed write skips that update, never writes unlocked,
  and does not fail the hook. Incomplete linking leaves the stored summary in
  place and logs a warning with the linked and requested counts only. The
  original selection is frozen before the write. Once progress is saved, a
  retry spends its time only on unresolved targets for the same summary ID.
  It never appends a second selection to that summary.
- **Lifetime.** A successful end clears only observations and reads it consumed;
  concurrent activity, including a refreshed ID, survives. A checkpoint or
  pre-compaction retains them. Failed delivery, incomplete linking or uncertain
  history keeps retryable work. A genuinely empty end discards the snapshot
  without writing links. Active reservations and replay fingerprints expire
  along with observations and source identities.
  After 24 hours of inactivity, cleanup keeps only the fold counter, prior
  summary ID and read-order counter for a settled fold until the 30-day
  request-ID window expires. The counter keeps concurrent reads ordered
  without retaining old read IDs, commands or delivery data.

### Following a named decision across sessions

Restart the MCP server with `RB_MCP_FULL_TOOLSET=1` to use `decision_get`,
`decision_write` and `decision_impact`. Host approval may still be required.
Reinstall the project-local OMP extension after upgrading the hooks. The CLI
also supports `rusty-brain decision get database/production`, but shell output
is not a reported MCP lookup.

Claude Code's `PostToolUse` JSON text and OMP's `tool_result` text blocks
(with or without a structured view) can attribute `decision_get`. Only the
`available` holder's UUID counts, even when `contested` is true. The result
and holder must agree on the normalized key and every reported JSON view
must agree. Missing, restricted, malformed, oversized, truncated or conflicting
results count as no read. Neither receipts (including replays), conflicts,
`history` nor `decision_impact` identify a decision the session read. These
callbacks alone create no summary, confirmation, curation or keyed write.

For example, if a lookup returns **A** for `database/production` and the
session does substantive work, its summary **S** can link to **A** with
`derived_from`. A transcript `Correction:` may create a separate, unkeyed
fact; it neither disputes nor replaces **A** automatically. Record a dispute
explicitly with `link` and inspect its direction and reason in `history(A)`.
To replace **A**, supply its UUID as `supersedes` with a new request ID,
claim, rationale and file evidence. If another writer wins, re-read the key
rather than retrying as a create. After **B** replaces **A**, a fresh lookup
returns **B**, `history(A)` preserves **A**'s rationale and recorded hashes,
and `decision_impact(A)` can show **S** pending review. **S** still points
to **A**, never automatically to **B**. Recorded hashes do not establish
freshness, and an agent-authored decision remains agent-attested.

The offline Claude and OMP lifecycle fixtures exercise opposite CLI/MCP
writer roles with disposable stores. These are synthetic callbacks, not
proof of host delivery, model attention or use.

