# Design

## Context

See `proposal.md` for the adoption problem. At `2dfeb05`:

- `crates/rb-config/src/namespace.rs:128-310,366-447` resolves nonblank flag → `RUSTY_BRAIN_NAMESPACE` → root HEAD blob → nearest in-repo `CLAUDE.md` project matching the basename or local path/value pin → root basename → cwd basename → global. A committed file controls only identity. Local `namespace-pins.toml` is a different, user-owned consent mechanism. The current optional Git results conflate absence and failure; worktree divergence omits deleted/unreadable files. `rb-types/src/namespace.rs:24-56` distinguishes `project:global` from `global`.
- `crates/rusty-brain/src/cli.rs:208-288`, `main.rs:13-32`, `namespace_detect.rs:21-71`, `run.rs:233-345`: `init` already seeds data through an auto-starting client. Before dispatch, `--accept-namespace-override` can persist a local pin. Existing seed coverage: `tests/end_to_end.rs:368-460`.
- `crates/rusty-brain/src/mcp.rs:255-318` binds the CLI startup namespace to proxy and subscriber; reconnect is not re-detection. `crates/rb-hooks/src/main.rs:77-93,137-155` and `crates/rb-agents/src/namespace.rs:26-78` resolve per event from adapter cwd and environment, not the CLI flag. `crates/rb-install/src/cli.rs:61-98` targets cwd or explicit global scope, not a namespace; `src/installers/{claude_code,omp}.rs` place policy/hooks or the project extension there. Installer and MCP fixtures often force the environment (`rb-install/tests/e2e.rs:144`, `rusty-brain/tests/mcp_e2e.rs:281`); they cannot prove automatic agreement.

## Goals / Non-Goals

**Goals:** One explainable read-only result for onboarding and project audit; a separate, explicit file creation step. Distinguish active, masked, pending, blocked and unknown for the actual checkout.

**Non-Goals:** No change to runtime selection, capture or install behavior, no registry or repository identity inferred from history, no automatic Git operations beyond local read probes, no daemon/database access, telemetry, model calls, migration or MCP expansion. The six default tools and opt-in full set stay unchanged.

## Decisions

### 1. Isolate project mode before ordinary resolution

Keep `init` seed syntax intact. Parse `init --project [--name NAME] [--apply]` plus preview-only repeatable `--compare PATH` and `--previous-name NAME`. Require `--project` for every new option and an explicit name for apply. Reject `--accept-namespace-override` in either position and all explicit seed flags, including `--yes`, `--dry-run`, limits, importance, list and undo, before `resolve_for_cli`. Do not let defaulted limits count as user options. Dispatch synchronously from `main.rs` before ordinary resolution, runtime, effective daemon configuration and `run_client`; guard the library dispatch too. Reusing seed dry-run would still connect. Keep `doctor --project` independent of this command.

### 2. Collect evidence once, use one decision tree

In `rb_config::namespace`, factor source attribution into the existing selection branches, not a second precedence table. Keep ordinary short-circuiting, errors, pin acceptance policy and hook budgets intact. Expose a synchronous read-only `inspect_project(start, flag, env, pins)` report to both project commands. Pass bounded local pin evidence including load status; missing means no pins, malformed/unreadable means fallback with warning and no apply. Never call the interactive pin writer. The audit can use ordinary read-only resolution on its own; when both changes land it consumes this report without running `init` or adding write capabilities.

- Return typed effective namespace/source, override flags and override-free detection for the same snapshot; distinguish rejected claims, pin match/mismatch, worktree root and HEAD availability, committed validity, index and disk states, uncertainty and blockers. Keep raw paths internal. Compute projected **post-commit** detection with the proposed identity through the same selector; disclose if overrides would mask it. Apply refuses any active override, even one equal to the proposal. A previously accepted differing root pin or a changed claim against that pin requires manual review. An unpinned differing claim never becomes the suggested identity.
- Use the containing physical worktree, not a `.git` directory heuristic. Start the bounded nearest-file walk at the actual invocation directory and never cross its Git root. Use `crates/rb-config/src/git_proc.rs` subprocess lifecycle with capped output and the existing 1 s per-probe and 1 MiB identity limits; extend probe outcomes rather than treating `None` as an empty repository. Use local, noninteractive metadata reads only: root and HEAD object, root tree entry and raw blob at that object, exact index entries and disk bytes. Disable lazy fetching, helpers, external filters and optional index writes; refuse redirected Git coordinates or unverifiable containment. No repository-wide status, remote queries or file scans. If safe probing cannot reproduce ordinary resolution, mark detection unknown instead of claiming parity.
- Classify by evidence, not merely parsed name: HEAD absence requires a successful tree lookup; distinguish invalid file, absent/unborn HEAD, staging, conflict, modification, deletion, pending new file and clean match. Unrelated dirt is irrelevant. Treat unsafe or excessive inputs as unknown, never parse a prefix. No symlink traversal to read identity, frontmatter or pins. Retain ordinary behavior outside these diagnostics.

- For both new commands, resolve trusted system Git independently of user or repository PATH entries. If unavailable or unsafe, return unknown and refuse creation. A different ordinary Git environment may resolve differently; never claim runtime parity without observing equivalent contexts. The shared inspection returns typed evidence; preview can name sanitized project identities while doctor displays only comparisons. No change to ordinary runtime resolution.

### 3. Report risks, not inferred ownership

Preview exits zero for a completed diagnosis including explicit blockers; invalid usage and failed inspection exit nonzero. Apply exits zero only for created-pending, identical-pending or already-active; refusal or uncertain publication exits nonzero. Text and global `--json` render the same decision, reason, target relative to worktree, scope/source, impact and manual next step. Label inputs by ordinal, bound and escape displayed values and redact secrets; no absolute home paths, content dumps, Git stderr, environment dumps or shell-ready untrusted strings.

Compare the current checkout and candidate with override-free results for up to 16 supplied local directories and up to 16 prior bare names. Reject excess inputs, deduplicate aliases of the same physical checkout, preserve different linked worktrees. Report equal names across distinct roots as possible sharing, different names as possible splits for intended siblings, and departed names as possible stranded histories. An omitted, inaccessible or unknown input cannot establish uniqueness or orphanhood. No external inventory, remote matching or stored counts. Users decide whether a clone or fork belongs with the original; a fork inheriting an unwanted committed name requires a deliberate manual change before use.

### 4. Only create, never repair

Require a bare, non-secret project name: 1–128 UTF-8 bytes, unchanged by trimming, no controls, path separators, colon, `.`/`..` or reserved `global`. Serialize as TOML data and verify round-trip using the existing parser. This is a new writer policy, not a new restriction on existing names. `--previous-name` compares historical project names literally, not scope strings. No automatic normalization, force flag or implicit acceptance from a directory name.

| Fresh evidence for the target | Apply result |
| --- | --- |
| Verified HEAD; absent from HEAD tree, index and disk | Create one root file, pending manual commit |
| Valid matching committed name, clean matching index and disk | Already active, unchanged |
| No committed file, exact generated bytes on disk and index absent or matching | Pending, unchanged |
| Any other existing entry, divergence, blocked or unknown evidence | Nonzero, preserve everything; explain manual review |

Open and retain the verified physical root without following links (pattern: `crates/rb-config/src/anchor_verify.rs:196-236`). Prepare complete bytes in a private same-directory temporary file, sync, recheck root identity, HEAD, index, pin evidence and target, then atomically publish relative to that open root with no replacement. Adapt the absent-file pattern in `crates/rb-install/src/writer.rs:342-370`, never the replacing branch. Clean up only the owned temporary entry. Reject unsupported publication; after a late sync failure report that the file may exist, never delete the destination. Rechecking narrows races but does not lock Git against later changes.

## Risks / Trade-offs

- **Same name, different owners** → logical partitioning only (`docs/THREAT_MODEL.md:33-45`). Use different protected databases **and** sockets and isolated OS access for separate trust domains. A hostile same-user process can choose another namespace.
- **Previously unseen host launch context** → compare each real cwd/environment separately; preview is not proof of active host registration or a running process's namespace. Restart MCP after changes; recheck hooks from their session cwd. Run installer status separately from the intended installation root.
- **Uncertain Git or filesystem behavior** → refuse apply rather than weakening containment, claiming an absent file or silently selecting global. Label unsupported probes explicitly.

## Migration Plan

1. Ship the additive read-only report first. Preview each checkout, note existing names and overrides, compare intended siblings and review trust boundaries. No mandatory migration.
2. Before changing live usage, pause writers, take private v2 JSON backups for affected namespaces and rehearse recovery in an isolated destination under the original namespace with the daemon and auto-start clients stopped (`README.md:304-325`). For older installations without v2, follow the pre-upgrade rollback procedure in `audit-installation-readiness` before any upgraded daemon touches live data. An older JSON export is not a recovery backup. Stop on uncertainty. Onboarding never performs or claims to verify these operator steps.
3. Apply only in the intended checkout, review the file and commit manually. Re-preview each branch/worktree and restart clients in the intended environment before capture or separate seed import. An uncommitted file alone activates nothing.
4. To roll back, remove only an unchanged newly created untracked file after review, otherwise undo staging or revert the identity change manually. Recheck fresh clients. Select a prior project temporarily via `--namespace OLD` on the matching store. Old and new rows remain in their respective namespaces; recovery is not a cross-namespace migration.
