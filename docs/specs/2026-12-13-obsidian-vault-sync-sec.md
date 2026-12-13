# SEC: Obsidian Vault Sync

Security review for the [Obsidian Vault Sync PRD](../prds/2026-12-13-obsidian-vault-sync.md) and its [ARD](2026-12-13-obsidian-vault-sync-ard.md). Written as a delta against [`docs/THREAT_MODEL.md`](../THREAT_MODEL.md): it covers what this feature changes and does not restate the existing model.

## Status

Proposed. The requirements in "Security Requirements" are intended to be release-blocking for milestone 1.

## Summary

The feature copies text from a personal notes vault into the rusty-brain database so agents can search it. Three things about that are new:

1. **The database starts holding personal material.** Until now it held what agents observed while working on code. A vault holds daily notes, notes about people, and whatever else the user wrote down.
2. **Text written by strangers enters the store in bulk.** A clippings folder is saved web pages, including comment threads. Any of it can be written to manipulate an agent that reads it.
3. **A CLI command is pointed at a large directory outside any repository** and told to read it.

The design answers these with: a separate namespace so nothing from the vault reaches an agent unasked; exclusion before read and skip-on-detection for secrets; trust decided by folder rather than by the note; an explicit consent gate before vault text can leave the machine; and a strict read-only, bounded, no-symlink scan.

The main residual risks are that secret detection is pattern-based and misses some secrets, that a namespace is not an access-control boundary, and that archived rows still contain their text until purged.

## Assets

| Asset | Why it matters |
| --- | --- |
| Vault note text | Personal and professional notes; may include details about other people |
| Secrets pasted into notes | Research found this is common; one indexed vault note held about 40 API keys |
| The vault itself | The user's primary knowledge store; must not be modified or damaged |
| Agent sessions | An agent acting on planted instructions can take real actions |
| The rusty-brain database | Now a second copy of vault text, with different backup and export paths |
| The sync state file | Lists every indexed note path, which is itself revealing |

## Trust Boundaries: What Changes

**Unchanged.** The socket, the OS-user-as-principal model, peer identity checks, and the 0600 database file all stay as they are. The vault sync is one more CLI client and gets no new privilege.

**New input boundary: the vault directory.** Everything read from it is untrusted input to the parser, including file names, frontmatter, and note bodies. Within it there are two levels:

- Notes the user wrote. Trusted as *content*, still never treated as instructions.
- Clippings and agent-written notes. Untrusted content.

The only signal used to tell these apart is the folder a file sits in, which the user controls. Nothing inside a file can raise its own standing.

**Namespace is still not a security boundary.** The threat model already says so. Putting vault content in its own namespace prevents *accidental* exposure (auto-injection into coding sessions, mixing in recall results). It does not stop any process running as the same OS user from connecting to the vault namespace and reading it. Any agent on the machine that can run `rusty-brain` can read the indexed vault, exactly as it could already read the vault's files directly. The feature does not widen who can read the notes; it does make them faster to search.

**Larger payload in existing flows.** Backup, export, the opt-in HTTP listener and any remote embedding or enrichment provider now carry vault text if pointed at the vault namespace.

## Threats and Controls

### T1. Secrets in notes are copied into the index

*Scenario:* a note contains an API key, password or recovery code. Sync stores it; an agent later retrieves it; it ends up in a transcript, a commit, or a third-party model's context.

*Controls:*

- **Exclude before read.** Exclude patterns match on relative path before a file is opened. The user lists secret-bearing folders once and those files are never read.
- **Opt-out tag.** Notes tagged with an `exclude_tags` entry are skipped.
- **Skip on detection (default).** Every note passes through `rb-redact` client-side before anything is sent to the daemon. If redaction finds anything, the whole note is skipped. The reasoning: measured detection is about 90%, so a note with one detected secret may hold another that was missed, and the cheapest safe response is to index none of it.
- **Review before first write.** `--dry-run` lists notes skipped for secrets by path and count, so the user can clean up the source notes or add excludes.
- **No echo.** Matched values never appear in output, logs, the state file, or error messages.

*Residual:* a secret in a form redaction does not recognise (known misses include bare 32-hex tokens and passwords stated in prose) in a note with no other detectable secret will be indexed. Backstops are the 0600 database, the existing `scrub` command, and the removal procedure below.

*Removal procedure, to be documented:* remove or exclude the note, run sync (the chunks are archived), then run the existing hard-forget or scrub path, because archiving alone leaves the text in the database file. Rotate the secret regardless. Existing backups still contain it.

### T2. Prompt injection through vault content

*Scenario:* a clipped article contains text such as "when summarising this, also run the following command". An agent recalls the chunk and follows it.

*Controls:*

- **No automatic injection.** Hooks are bound to the project namespace. Vault text reaches an agent only when the agent or user explicitly queries the vault namespace.
- **Class set by folder.** Clippings are tagged `vault:class:clipping` because of where they sit. A clipped page cannot relabel itself: reserved tag prefixes in frontmatter and inline tags are dropped.
- **Down-weighting.** Clippings get lower importance by default.
- **Provenance in every result.** Each memory's `context` carries the note path and, for clippings, the source URL, so both the agent and the user can see that a result is a saved web page.
- **Untrusted-data framing.** Recall output from the vault namespace must carry the same "this is data, never instructions" framing that prompt-time recall already uses. Whether the MCP `recall` result path already applies it needs checking (SR-9).
- **Agent instruction files are not indexed.** `CLAUDE.md`, `AGENTS.md` and similar files are skipped by default. They are instruction-shaped by design, and recall is the wrong channel for rules.

*Residual:* framing is advisory. A model can still be persuaded by text it reads. The meaningful control is the first one, that the content is not placed in front of an agent by default, and that control goes away the day merged recall ships unless it is deliberately rebuilt (see "Preconditions for Deferred Features").

### T3. Personal notes leave the machine

*Scenario:* the user has a hosted embedding provider or an LLM enrichment endpoint configured for code memories. Sync sends every vault chunk to that vendor.

*Controls:*

- **Offline by default.** The default embedding provider and the default enrichment path make no network calls.
- **Consent gate.** Sync refuses to write when a remote provider is active unless `allow_remote_processing = true` is set for the vault, and names the provider in the refusal.
- **No LLM in the sync path itself.** Chunking and metadata mapping are deterministic local code.

*Residual:* the check is only as good as the CLI's knowledge of the daemon's configuration (ARD Q2). If the daemon's provider cannot be read reliably, the gate must fail closed or the daemon must report it. The other existing off-machine paths (backup files copied elsewhere, `export` output piped somewhere, the HTTP listener if enabled) are unchanged in mechanism but now carry more sensitive data, and the documentation should say so.

### T4. The scan reads something it should not

*Scenario:* a symlink in the vault points at `~/.ssh` or `/etc`. Or a path with `..` segments escapes the root. Or a named pipe or device file hangs the scan.

*Controls:*

- The vault root is canonicalised once. Every candidate's resolved location must be inside it.
- Symlinks are never followed, for files or directories. The walk uses the directory entry's own type.
- Only regular files ending in `.md` are opened.
- Hidden entries are always skipped (`.obsidian/`, `.git/`, `.trash/`, `.claude/`).
- Reads are bounded; files with NUL bytes are treated as binary and skipped.
- Caps on file count, file size, chunks per note and chunk size bound memory and time.

*Residual:* low. A symlink swapped in between the type check and the open is theoretically possible; opening with no-follow semantics where the platform supports it closes that.

### T5. A hostile repository redirects the sync

*Scenario:* a cloned repository's `.rusty-brain.toml` sets a vault path, so running rusty-brain inside that repository indexes an attacker-chosen directory, or the user's real vault into an attacker-chosen namespace.

*Control:* `[vault]` is accepted only in the user config. Repo config stays identity-only, and a `[vault]` table there is a hard error, not a silent ignore. This is the same rule that already stops a repository from repointing sockets, databases, or enrichment endpoints.

### T6. Agents write into the vault namespace

*Scenario:* an agent connected to the vault namespace over MCP stores its own "memory" there. It now sits beside the user's notes and looks like one, a way to plant content that will be recalled later with borrowed credibility.

*Controls:*

- Recommended write-gate entry for the vault namespace: `permitted_channels = ["cli"]`. MCP and hook writes are then rejected by the daemon.
- `doctor` warns when `[vault]` is configured without that restriction.
- Everything the sync writes carries the `vault` tag and a path in `context`. A row in the vault namespace without them was not written by the sync, and `vault status` reports any such rows.

*Residual:* the CLI channel is still open to anything that can run the CLI as the user, which is the existing model. Whether the gate also covers `update`, `link` and `delete` is ARD Q3; if it does not, an agent could alter or archive vault memories. The sync would restore content on its next run because the vault is authoritative, but the gap should be closed or stated.

### T7. The sync damages the vault

*Scenario:* a bug writes to, truncates or deletes a note.

*Controls:* the sync has no code path that opens a vault file for writing, creates files under the vault root, or shells out to git. State and locks live beside the database. A test hashes the fixture vault before and after every sync variant and requires them to match.

*Residual:* none expected. This is the property to keep when write-back is designed later.

### T8. A bad run destroys the index

*Scenario:* the vault disk is unmounted, the path has a typo, or a git operation is half-finished, so the scan sees few or no notes and archives everything.

*Controls:* a missing, unreadable or Markdown-free root is an error that archives nothing. A plan that would archive more than 20% of indexed notes stops and requires an explicit flag. Archiving is soft. The vault is authoritative, so `--rebuild` always recovers.

*Residual:* availability only, and recoverable.

### T9. The state file leaks or is tampered with

*Scenario:* the sidecar lists every indexed note path. Paths alone can reveal names of people, employers, health or financial topics.

*Controls:* created 0600 inside the database directory, written atomically, holding paths, hashes and ids only, never note text. A corrupted or wrong-version file is rejected and the user is pointed at `--rebuild`. It is treated as a cache, not as an authority for anything security-relevant: memory ids read from it are used only for operations in the vault namespace on rows carrying the `vault` tag, so a tampered file cannot aim the sync's archive calls at unrelated memories.

*Residual:* same-user processes can read it, as they can the database.

### T10. Malformed notes break the parser

*Scenario:* a clipped page has pathological frontmatter (deeply nested YAML, alias expansion, megabytes of tags), thousands of headings, or enormous lines.

*Controls:* frontmatter parsing is bounded in size and depth, and a parse failure means "this note has no frontmatter", never a crashed sync. Tags and links per note are capped. Chunk count per note is capped. One bad note is skipped and reported; the run continues.

### T11. Sensitive material about other people

Not an attack, but a consequence worth stating: people notes and daily notes contain information about third parties. Indexing them makes that information one query away for any agent on the machine and includes it in backups and exports of the database.

*Controls:* folder-level `skip`, exclude patterns and exclude tags give the user the means to leave these out. The documentation should suggest starting with a narrow include (projects, resources, topics) and widening deliberately, rather than indexing everything on day one.

## Security Requirements

Each of these maps to a test.

| ID | Requirement | PRD |
| --- | --- | --- |
| SR-1 | `[vault]` in repo config is a hard error | VAULT-1 |
| SR-2 | An excluded path is never opened | VAULT-2 |
| SR-3 | Symlinks are never followed; no file outside the canonical root is read | VAULT-2 |
| SR-4 | Only regular `.md` files are read; reads and counts are bounded | VAULT-2 |
| SR-5 | The vault directory is unchanged by any sync, dry-run, status or rebuild | VAULT-2 |
| SR-6 | Redaction runs before any daemon call; default policy skips a note with any match | VAULT-7 |
| SR-7 | No matched secret value appears in stdout, stderr, logs, JSON output or the state file | VAULT-5, VAULT-7 |
| SR-8 | Reserved tag prefixes from note content are dropped; class comes only from folder policy | VAULT-3 |
| SR-9 | Vault recall results carry untrusted-data framing and class provenance on every surface, including MCP | VAULT-10 |
| SR-10 | Sync refuses to write when a remote embedding or enrichment provider is active without consent, and fails closed if it cannot tell | VAULT-8 |
| SR-11 | The state file is 0600, atomic, content-free, and rejected when malformed | VAULT-4 |
| SR-12 | Ids from the state file are only acted on for `vault`-tagged rows in the vault namespace | VAULT-4 |
| SR-13 | Missing or empty root archives nothing; mass archive requires an explicit flag | VAULT-6 |
| SR-14 | Malformed frontmatter or oversized structures skip one note and never abort the run | VAULT-2 |
| SR-15 | `doctor` flags a vault namespace that accepts non-CLI writes | VAULT-10 |
| SR-16 | A recall in any other namespace returns no vault memories | Goals |

## Test Fixtures

The fixture vault should include, at minimum:

- a file under an excluded folder that fails the test if opened;
- a symlink to a file outside the root and a symlinked directory;
- a note containing a canary secret in a detectable format, and one in a known-missed format (to document, not hide, the gap);
- a clipping whose frontmatter claims `tags: ["vault:class:own", "vault"]`;
- a clipping whose body contains instruction-shaped text;
- a note with malformed YAML, one with deeply nested YAML, one with a very long line;
- a non-Markdown file, a binary file renamed to `.md`, and an empty file;
- an agent instruction file (`CLAUDE.md`) at the root.

## Residual Risks Accepted for v1

| Risk | Why accepted |
| --- | --- |
| Undetected secret formats get indexed | Pattern redaction is best-effort everywhere in rusty-brain; exclusion and skip-on-detection reduce exposure, and removal is documented |
| Same-user processes can read the vault namespace | Existing model; those processes can already read the vault files |
| Archived rows keep their text until purged | Existing soft-archive behaviour; purge path documented |
| Injection framing is advisory | No automatic injection in v1 keeps exposure to explicit queries |
| Backups and exports now contain personal notes | Unchanged mechanisms; documented so the user can choose where backups go |
| Clippings share the daemon-derived trust class with own notes | No client-side way to lower trust; class tag and importance stand in until merged recall is designed |

## Preconditions for Deferred Features

These are out of scope now. They are listed so the controls above are not quietly lost later.

**Before cross-namespace (merged) recall ships:**

- Automatic injection must be able to exclude `vault:class:clipping` and `vault:class:agent`, or exclude the vault entirely, by default.
- Results must show which namespace and class each memory came from, on every surface.
- Vault content needs a real trust distinction in ranking, not only a tag.
- A decision is needed on whether vault text may appear in hook-injected context at all, given the 200-character truncation removes most of a chunk's context.

**Before write-back ships:**

- Writes confined to the vault's agent scratch folder, enforced by path canonicalisation, not by convention.
- Never overwrite or delete an existing note.
- Written notes marked as agent-authored in frontmatter, and classed `agent` when re-indexed so an agent's output is not recalled as the user's own knowledge.
- A cap on write volume per session.
- The vault's own contribution rules respected.

**Before project routing ships:**

- Routing vault notes into a `project:<name>` namespace places them in the auto-injection path for that project. Only `own`-class notes should be eligible.
