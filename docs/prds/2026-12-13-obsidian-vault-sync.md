# PRD: Obsidian Vault Sync

## Status

Proposed. Not started.

Companion documents:

- Architecture decisions: [ARD](../specs/2026-12-13-obsidian-vault-sync-ard.md)
- Security review: [SEC](../specs/2026-12-13-obsidian-vault-sync-sec.md)

## Owner Area

Primary: `crates/rusty-brain` (new `vault` subcommand, built beside the existing importer).

Touchpoints:

- `crates/rusty-brain/src/cli.rs` (new `Vault` subcommand)
- `crates/rusty-brain/src/vault/` (new: scan, policy, parse, chunk, state, sync)
- `crates/rusty-brain/src/import.rs` (shared helpers: bounded read, private file write, redaction order)
- `crates/rb-config/src/file.rs` (new `[vault]` section in the user config)
- `crates/rb-redact` (reused unchanged)
- `crates/rb-proto/src/client.rs` (reused unchanged: `remember_superseding`, `delete`, `link`, `list_filtered`, `set_next_request_id`)
- `crates/rb-eval` (small synthetic vault fixture and needle questions)
- `docs/THREAT_MODEL.md`, `docs/ARCHITECTURE.md`, `README.md` (the config reference lives in the README)

Explicitly not touched in v1: `crates/rb-proto/src/messages.rs`, `crates/rb-types/src`, `crates/rb-store/migrations`. The design needs no wire, type or schema change, so the contract drift guard stays green without a snapshot update.

## Problem

rusty-brain remembers what agents learn while they work in a repository. The user's long-lived knowledge lives somewhere else: an Obsidian vault of project notes, daily notes, people notes and web clippings. Agents cannot search it, so the same context gets retyped into prompts, and decisions written down in the vault are invisible to the tools that would benefit from them.

The existing `rusty-brain import` cannot fill the gap. It is a bounded cold-start tool (50 files, 64 KiB each, one shot) and the import PRD says outright that it is "not an ongoing sync mechanism". A vault changes every day. Importing it again would duplicate every edited note and never remove a deleted one.

Research into how others have connected a notes vault to agent memory (gbrain/OneBrain, Basic Memory, QMD, the Karpathy LLM-wiki pattern, memhole, community Obsidian MCP servers) produced a consistent set of lessons this feature has to respect:

1. **The vault is the source of truth and the index is disposable.** Every durable design can delete its index and rebuild it from the notes.
2. **Indexing leaks secrets.** One published write-up found about 40 plaintext API keys in a single vault note after indexing. An exclude list has to run before anything is read.
3. **Rewriting is lossy.** Systems that have an LLM extract "facts" from notes lose detail and invent some. Storing the text as written, with a pointer back to the source note, holds up better, and recent benchmark write-ups argue that plain search over raw text is competitive with heavier memory pipelines.
4. **Recall is not rule enforcement.** A searchable memory is the wrong place for rules an agent must always follow. Agent instruction files should stay out of the index.
5. **Write-back needs a leash.** Agents that write freely into a vault degrade it. Read-only first.
6. **Clipped web pages are someone else's text.** They can contain instructions aimed at an agent. They need a lower standing than the user's own notes and must not be injected into sessions automatically.

## Goals

- Make the vault searchable through rusty-brain's existing hybrid recall, from the CLI and from any MCP-capable agent.
- Keep the vault authoritative: rusty-brain reads it and never writes to it.
- Make sync incremental and safe to repeat: an unchanged vault produces zero writes, an edited note replaces its old memories, a deleted note archives them.
- Keep vault content out of ordinary coding sessions unless it is asked for, by storing it in its own namespace.
- Carry every memory's origin: which note, which heading, which kind of content (own note, clipping, agent-written).
- Make the index rebuildable from the vault with one command.
- Ship without a schema migration or a wire-contract change.

## Non-Goals

- No writing to the vault. Write-back is a later PRD and, when it comes, is limited to the vault's agent scratch folder.
- No cross-namespace recall ("search my project, then also the vault, and merge"). That is the natural next step and its own PRD. In v1 the vault is searched by pointing a client at the vault namespace.
- No automatic injection of vault content into session-start or prompt-time context.
- No LLM in the import path: no summarising, no fact extraction, no entity extraction.
- No knowledge-graph layer beyond the links the user already wrote (wikilinks).
- No file watcher or background sync inside the daemon. Sync is a command the user (or their scheduler) runs.
- No dependency on the Obsidian application, its plugins, or its Local REST API. The vault is read as a folder of Markdown files.
- No routing of vault project folders into matching `project:<name>` namespaces. Deferred until cross-namespace recall exists.
- No indexing of attachments, PDFs, canvases or `.base` files. Markdown only.
- No Windows-specific path work beyond what the rest of the CLI already does.

## Functional Requirements

### VAULT-1: Configuration lives in the user config only

A `[vault]` section in `~/.config/rusty-brain/config.toml` defines the vault path, the target namespace (default: a dedicated `vault` project namespace), exclude patterns, per-folder policy, and size caps. Unknown keys are rejected, as elsewhere in the config.

The repo-committed `.rusty-brain.toml` cannot set any vault option. A cloned repository must not be able to point rusty-brain at a directory on the user's disk.

```toml
[vault]
path = "~/repos/vault"
exclude = ["90-meta/templates/**", "copilot/**"]
exclude_tags = ["private"]
on_secret = "skip"            # or "redact"
allow_remote_processing = false

[[vault.folder]]
prefix = "65-clippings"
class = "clipping"            # own | clipping | agent
memory_type = "reference"
importance = 3

[[vault.folder]]
prefix = "99-ai-scratch"
class = "agent"
skip = true
```

### VAULT-2: Bounded, read-only scan

`rusty-brain vault sync` walks the configured path and considers only `.md` files.

- Always skipped, regardless of config: hidden entries (`.obsidian/`, `.git/`, `.trash/`, `.claude/`), symlinks, and anything that is not a regular file.
- Skipped by default, overridable: agent instruction files (`CLAUDE.md`, `AGENTS.md`, `GEMINI.md`) and templates.
- Exclude patterns match on the vault-relative path **before the file is opened**. An excluded file is never read.
- Notes whose frontmatter tags include any `exclude_tags` entry are skipped after the frontmatter is parsed; nothing from them is stored.
- Hard caps with defaults: 10,000 files, 1 MiB per file, 200 chunks per note, 16 KiB per chunk. A file over a cap is skipped and reported, never truncated silently.

The scan never writes inside the vault: no lock files, no state files, no frontmatter edits.

### VAULT-3: Verbatim chunks with provenance

Each note is split at Markdown headings. A section larger than the chunk cap is split again at paragraph boundaries. A short note is one chunk. Chunk text is the note's text as written (after redaction); the YAML frontmatter block is not part of any chunk.

Every chunk is stored as one memory with:

| Field | Value |
| --- | --- |
| `content` | The section text, verbatim |
| `summary` | `<note title> — <heading>` (truncated as the importer already does) |
| `context` | Vault-relative path, heading path, and the frontmatter `source` URL and dates when present |
| `memory_type` | From folder policy; default `insight`, `reference` for clippings |
| `importance` | From folder policy; default 5, 3 for clippings |
| `tags` | System tags plus the note's own tags |
| `human_curated` | `false` (see ARD D7) |

System tags written on every chunk: `vault`, `vault:class:<own|clipping|agent>`, `vault:folder:<top-level folder>`. Tags from a note's frontmatter or inline `#tags` are kept, but any tag in the reserved `vault` / `vault:` / `import_batch:` space is dropped, so a note cannot label itself.

Frontmatter is read using the field names the user's vault already uses, which line up with the Open Knowledge Format's optional fields: `title`, `tags`, `description`, `source` (OKF `resource`), `created` / `published` (OKF `timestamp`), `type`. The content class comes from **folder policy**, not from frontmatter, because a clipped page controls its own frontmatter.

### VAULT-4: Incremental, idempotent sync

A private state file beside the database records, per note: vault-relative path, content hash, and the memory id of every chunk.

- Unchanged note (same hash): no daemon calls.
- New note: chunks are stored.
- Edited note: only the chunks whose text changed are replaced, using the existing atomic supersede so the old memory is archived and points at its replacement. Removed sections are archived. Added sections are stored.
- Deleted or newly excluded note: all its chunks are archived.
- Renamed or moved note: treated as delete plus add in v1.

Every write carries a deterministic request id derived from the vault id, path, chunk position and chunk hash, so a sync interrupted between the daemon write and the state-file save replays cleanly instead of duplicating. The state file is saved atomically after each note.

Running `vault sync` twice in a row performs zero writes the second time.

### VAULT-5: Dry run and status

- `rusty-brain vault sync --dry-run` prints what would be added, replaced, archived and skipped, with reasons (excluded, too large, secret detected, binary), and touches neither the daemon's stored data nor the state file.
- `rusty-brain vault status` prints the vault path, namespace, last sync time, note and chunk counts by class, and the count of notes skipped by reason.
- Both support `--json`.
- Neither prints note content. Paths, counts and reasons only.

### VAULT-6: Rebuild and safety guards

- `rusty-brain vault sync --rebuild` archives every memory tagged `vault` in the vault namespace, discards the state file, and syncs from scratch.
- If the vault namespace already holds `vault`-tagged memories but the state file is missing, sync refuses and points at `--rebuild` rather than duplicating.
- If the configured path is missing, unreadable, or contains no Markdown, sync fails without archiving anything.
- If a sync would archive more than 20% of indexed notes, it stops and asks for `--allow-mass-delete`. This protects against an unmounted disk or a half-finished git checkout wiping the index.
- Only one sync runs at a time (lock on the state file).

### VAULT-7: Secrets handling

Each note's text passes through `rb-redact` before anything is sent to the daemon, matching the existing importer's order.

- Default `on_secret = "skip"`: a note in which redaction finds anything is not indexed at all, and is listed in the report by path and match count. A detected secret is treated as a sign the note is a secrets note, since pattern-based redaction misses roughly one in ten.
- `on_secret = "redact"`: the note is indexed with matches replaced.

Matched values are never printed, logged, or written to the state file.

### VAULT-8: Off-machine processing gate

Before the first write, sync checks whether the daemon's embedding provider or enrichment endpoint is remote. If either is, sync refuses unless `allow_remote_processing = true` is set in `[vault]`, and the refusal names which provider would receive vault text. With the default offline providers the check passes silently.

### VAULT-9: Wikilinks become links (milestone 2)

After chunks are stored, `[[Note]]`, `[[Note|alias]]`, `[[Note#Heading]]` and `![[embed]]` references are resolved against the indexed notes and written as `references` links from the citing chunk to the target note's first chunk. Unresolved and ambiguous targets are counted in the report and otherwise ignored. Links stay inside the vault namespace. When a target chunk is replaced, links pointing at it are re-created against the replacement.

### VAULT-10: Agents read, and only read

Documentation covers the two ways to search the vault in v1:

- CLI: the existing global `--namespace` option on `recall`, `list`, `get`.
- MCP: a second `rusty-brain mcp` server entry bound to the vault namespace through the existing namespace override.

The recommended `[write_gate]` entry for the vault namespace restricts writes to the CLI channel, so an agent connected over MCP or hooks can search the vault but cannot add to it. `rusty-brain doctor` warns when a `[vault]` section exists without that restriction.

## Acceptance Criteria

- Given a fixture vault, `vault sync --dry-run` reports the planned work and leaves the store and state file unchanged.
- A first `vault sync` stores one memory per chunk in the vault namespace, each tagged `vault` and carrying its note path in `context`.
- A second `vault sync` with no vault changes makes zero write calls.
- Editing one section of a note replaces exactly that chunk; the old memory is archived with `superseded_by` set.
- Deleting a note archives all of its chunks on the next sync.
- A recall in a different project namespace returns no vault memories.
- A file matched by `exclude` is never opened (verified with a fixture file whose read would fail the test).
- A symlink inside the vault that points outside it is not followed.
- A note containing a fixture secret is skipped under the default policy and appears in the report without the secret value.
- A note whose frontmatter claims `tags: [vault:class:own]` inside a clippings folder is stored as `vault:class:clipping` only.
- Killing sync mid-run and re-running it produces no duplicate memories.
- `vault sync --rebuild` leaves the namespace with exactly one live memory per current chunk.
- A sync against an empty or missing path archives nothing and exits non-zero.
- With a remote embedding provider configured and no consent flag, sync writes nothing and names the provider.
- The contract drift guard passes with no snapshot change.
- The vault directory is byte-for-byte unchanged after any sync (verified by hashing the fixture before and after).
- `rb-eval` has a recorded baseline for needle questions over the fixture vault.

## Verification

```bash
cargo test -p rusty-brain vault
cargo test -p rb-config
cargo test -p rb-eval vault
cargo run -p rb-contract-guard -- check
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

Manual check against the real vault, in this order: `vault sync --dry-run`, review the skipped-for-secrets list, `vault sync`, `vault status`, then a handful of needle queries whose answers are known.

## Risks

- **A secret is indexed despite redaction.** Mitigate: exclude list before read, skip-on-detection default, dry-run report for review, documented removal procedure (see SEC).
- **Prompt injection through clipped pages.** Mitigate: separate namespace so nothing is injected automatically, class tag set from folder not frontmatter, lower importance, untrusted-data framing on recall output.
- **Personal notes leave the machine through a remote embedding or enrichment provider.** Mitigate: VAULT-8 consent gate; offline providers remain the default.
- **A wrong or empty path archives the whole index.** Mitigate: VAULT-6 guards. Archive is soft, and `--rebuild` restores from the vault.
- **Maintenance jobs change vault memories behind the sync's back.** Retention could archive low-importance clippings; consolidation could merge near-identical chunks. Mitigate: document `protected_tags = ["vault"]` for retention; `vault status` reconciles the state file against the store and reports drift; `--rebuild` is always available. Whether jobs should skip the vault namespace entirely is an open question in the ARD.
- **Chunk quality.** Heading-level chunks may be too coarse for long notes or too fine for outline-style notes. Mitigate: caps are configurable, and the eval fixture gives a baseline to tune against before adding machinery.
- **Soft-archived rows accumulate** as notes are edited. Mitigate: this is existing behaviour for superseded memories; document the existing hard-forget path for periodic cleanup.
- **Scope creep toward write-back and merged recall.** Mitigate: both are named non-goals with their preconditions listed in the SEC.

## Implementation Checklist

Milestone 1: sync core

- [ ] Add `[vault]` to the user config with `deny_unknown_fields`; reject it in repo config.
- [ ] Add `Vault { Sync, Status }` to the CLI.
- [ ] Scanner: canonical root, relative-path exclude before open, no symlinks, regular `.md` files only, caps.
- [ ] Frontmatter parser (YAML block only; tolerate malformed frontmatter by treating the note as having none).
- [ ] Folder policy resolution and reserved-tag stripping.
- [ ] Heading chunker with paragraph fallback.
- [ ] Redaction step with `skip` / `redact` policy and a values-free report.
- [ ] State file: private, atomic, versioned, locked.
- [ ] Planner: diff scan against state into add / supersede / archive / skip.
- [ ] Executor: deterministic request ids; per-note state save.
- [ ] Guards: missing path, missing state with existing memories, mass delete, remote processing.
- [ ] `--dry-run`, `--rebuild`, `--json`, `vault status`.
- [ ] Fixture vault and tests for every acceptance criterion.
- [ ] `rb-eval` needle baseline.
- [ ] `doctor` warning for a missing vault write-gate restriction.
- [ ] Docs: `README.md` config reference, `ARCHITECTURE.md`, `THREAT_MODEL.md` delta.

Milestone 2: links

- [ ] Wikilink parser and Obsidian-style target resolution.
- [ ] Link pass with re-linking on supersede.
- [ ] Report counts for unresolved and ambiguous links.

## Roadmap Fit

This is the first feature that brings human-written knowledge into rusty-brain alongside agent-captured memories. It deliberately reuses what already shipped (the importer's redaction order and private ledger pattern, atomic supersede, request ids, the write gate, namespaces) and adds no new daemon surface.

It sets up three follow-on PRDs, in the order the research suggests they pay off:

1. **Cross-namespace recall**: let a project session also search the vault, with merged ranking and visible provenance. This is where most of the day-to-day value is, and where most of the security work is.
2. **Project routing**: send notes under a vault project folder to the matching `project:<name>` namespace.
3. **Leashed write-back**: let agents file takeaways into the vault's agent scratch folder, never anywhere else.
