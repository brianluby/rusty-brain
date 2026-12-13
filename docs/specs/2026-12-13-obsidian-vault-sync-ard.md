# ARD: Obsidian Vault Sync

Architecture decision record for the [Obsidian Vault Sync PRD](../prds/2026-12-13-obsidian-vault-sync.md). Security analysis is in the companion [SEC](2026-12-13-obsidian-vault-sync-sec.md).

## Status

Proposed. Decisions D1 to D12 are recommended; the open questions at the end need an answer before or during implementation.

## Context

### What exists today

- **One namespace per connection.** A client is bound to a single namespace at handshake and recall searches only that namespace. `SearchQuery.scope` is reserved and not honored. A project session does not also search `global`.
- **Namespaces are organisation, not security.** The threat model states that a namespace is not an authorization boundary: every process running as the same OS user can reach every namespace.
- **A cold-start importer.** `rusty-brain import` reads bounded Markdown, redacts client-side, deduplicates by exact content, tags a batch, and records a private ledger beside the database for undo. Its PRD rules it out as a sync mechanism.
- **Primitives added since.** Atomic supersede (`remember_superseding`), idempotent request ids on `remember`, soft-archive `delete`, explicit `link`, tag and source filters on `list` and `recall`, and a per-namespace write gate with `permitted_channels`.
- **Trust is derived by the daemon.** A caller can offer evidence but never declare a trust class. An evidence-free CLI write is classed `agent_attested`.
- **A contract drift guard.** Changes to the wire messages, shared types, or migrations require a deliberate snapshot update.

### What the vault looks like

About 520 Markdown files in a Johnny Decimal / PARA layout: inbox, daily notes, people, projects, areas, resources, topics, archive, a large clippings folder (about 200 files), meta (templates, hubs), and an agent scratch folder. Three files exceed 64 KiB and none exceeds 256 KiB. Notes use YAML frontmatter (`title`, `created`, `tags`, `status`; clippings add `source`, `author`, `published`, `description`) and `[[wikilinks]]`. The vault is a git repository synced across machines.

### What the research says

Five integration patterns recur in the wild:

| Pattern | Examples | Verdict for this project |
| --- | --- | --- |
| A. Vault is the source of truth, index is rebuildable | gbrain / OneBrain, Basic Memory, QMD | **Adopt** |
| B. LLM-maintained wiki (raw / wiki / schema) | Karpathy LLM wiki and derivatives | Borrow the provenance and lint ideas; do not let an LLM rewrite notes |
| C. Thin vault access (file or REST tools, no index) | Community Obsidian MCP servers | Complementary; does not give ranked recall |
| D. Extracted-fact stores vs verbatim stores | mem0, Zep, Letta vs MemPalace, memhole | Verbatim for vault content |
| E. Entity graph over notes | GraphRAG-style "company brain" systems | Overkill at this size; wikilinks and tags are a free entity layer |

The forces these pull out: the index must be disposable; secrets leak at indexing time; rewriting loses information; simple search over raw text is competitive; clipped content is untrusted; write-back degrades a vault unless tightly leashed.

## Decisions

### D1. The vault is the source of truth; rusty-brain holds a rebuildable index

rusty-brain never becomes the only copy of anything from the vault. Every vault memory can be regenerated from the note it came from, and `vault sync --rebuild` does exactly that.

*Why:* this is the one property every durable integration shares. It makes mistakes cheap (wrong chunking, wrong policy, a leaked secret) because the answer is always "fix the config and rebuild".

*Consequence:* anything rusty-brain learns *about* a vault memory (feedback, importance adjustments) is lost on rebuild. Accepted for v1.

*Rejected:* two-way sync. It needs conflict resolution and a write path into the vault, and it makes neither side authoritative.

### D2. One direction, read-only

Data flows vault to rusty-brain. The sync opens vault files for reading only and creates nothing inside the vault directory.

*Why:* the vault has its own rules about where agent-written content may go, and the research is consistent that unleashed write-back degrades a vault. Read-only also removes a class of bugs: a sync cannot corrupt notes it never writes.

*Rejected for now:* write-back of session takeaways. Deferred to its own PRD, limited to the agent scratch folder.

### D3. A dedicated namespace, plus a marker tag

Vault memories live in their own project namespace (default name `vault`). Every vault memory also carries the tag `vault` and a class tag.

Two mechanisms were considered:

| | Separate namespace | Source marker in a shared namespace |
| --- | --- | --- |
| Vault content appears in coding sessions | Never, unless asked | Always, unless filtered |
| Filtering needed on every recall | None | Every caller must remember to exclude it, and `RecallFilter` has no "exclude tag" |
| Blast radius of a bad sync | One namespace | Mixed with agent memories |
| Rebuild | Archive one namespace's tagged rows | Same, but interleaved with unrelated rows |
| Per-namespace write-gate policy | Available | Not available |
| Searching project and vault together | Not possible in v1 | Free |

*Decision:* both, with the namespace as the boundary and the tag as the label. The namespace gives safe defaults today. The tag costs nothing and means that when cross-namespace recall arrives, or if vault notes are ever routed into project namespaces, every vault-derived memory is already identifiable without a backfill.

*Cost accepted:* in v1 an agent cannot get project memories and vault notes in one query. See D11.

*Not chosen:* a new `WriteChannel` or `origin_source` value for the vault. It would be the cleaner long-term label but it changes shared types and the wire contract, and a tag does the job for now.

### D4. Same database, not a second one

The vault namespace lives in the existing database, served by the existing daemon.

*Alternative considered:* a separate database file with its own daemon and socket. That is the strongest isolation available: its own embedding provider, its own backup, and "wipe the index" becomes deleting a file. It also means two daemons to run, two sockets, and it makes merged recall later much harder.

*Decision:* one database. The isolation a second database would buy is addressed instead by the off-machine processing gate (D10) and the namespace write gate.

*Revisit if:* the user wants a remote embedding provider for code memories but not for personal notes. A database has exactly one embedding model, so that combination cannot be served from one file.

### D5. Store notes verbatim, chunked at headings, with no LLM in the path

A chunk is a heading section, as written. Oversized sections split at paragraph boundaries. The frontmatter block is parsed for metadata and left out of chunk text.

*Why verbatim:* extraction loses detail and occasionally invents it, and the source is the user's own writing where exact wording matters. The repo's own eval harness is the right place to find out whether anything smarter is needed, after a baseline exists.

*Why headings:* they are the structure the author already chose. They produce chunks that make sense on their own and stay stable when unrelated parts of the note change, which keeps incremental sync cheap.

*Why no LLM:* deterministic output (same note, same chunks, same hashes) is what makes idempotent sync possible. It also keeps note text on the machine.

*Consequence:* chunk boundaries can shift when a heading is inserted. The planner matches chunks by content hash first and position second, so an insertion re-stores only what actually changed.

### D6. Sync state lives in a private sidecar file, keyed by path and content hash

A JSON file under the database directory (`<db dir>/vault/<namespace>.json`, mode 0600, written atomically) records per note: relative path, SHA-256 of the note, size and modification time (a fast path to skip re-hashing), and for each chunk its position, heading path, hash and memory id. It also holds a random vault id created at first sync and a schema version.

*Why a sidecar and not the database:* a table would need a migration and would put sync bookkeeping under the contract guard. The import ledger already established the pattern of private client-side state beside the database.

*Why not store the hash in a memory field or tag:* tags are user-visible and searchable, and looking up "which memories belong to this path" by scanning tags on every sync does not scale as well as a direct map.

*Failure mode:* the sidecar is lost or stale. The store still holds `vault`-tagged memories, so sync detects the mismatch and refuses until `--rebuild` is run. The sidecar is never the only record of anything important; it is a cache of a mapping that a rebuild recreates.

### D7. Edits supersede, deletions archive, retries are idempotent

- A changed chunk is written with the existing atomic supersede: the new memory is stored and the old one is archived and stamped `superseded_by` in one daemon-side step.
- A removed chunk or deleted note is soft-archived.
- Every write carries a request id derived from `(vault id, path, chunk position, chunk hash)`, within the existing 64-character limit. If the process dies after the daemon accepted a write but before the sidecar was saved, the next run sends the same request id and gets the original result back.

Vault memories are written with `human_curated = false`. Curated memories resist being superseded, which would block the sync from replacing its own earlier output, and the flag would be untrue for clippings anyway.

*Limits accepted:* request ids are honored for 30 days. A crash followed by more than 30 days without a sync could duplicate one note's chunks; `--rebuild` clears it. A rename is handled as delete plus add in v1, which drops the supersede chain for that note.

### D8. Metadata maps onto fields that already exist

| Vault | rusty-brain |
| --- | --- |
| Note title + heading | `summary` |
| Relative path, heading path, `source` URL, dates | `context` |
| Frontmatter and inline tags | `tags` (reserved prefixes stripped) |
| Folder policy class | `vault:class:<own\|clipping\|agent>` tag |
| Folder policy | `memory_type`, `importance` |
| `[[wikilinks]]` | `references` links |

Frontmatter field names follow what the vault already uses, which matches the Open Knowledge Format's optional fields (`title`, `description`, `tags`, `resource`, `timestamp`, `type`). Aligning costs nothing and keeps the door open to reading other OKF-shaped bundles later. The OKF spec's version is reported inconsistently across sources and should be checked before anything is called "OKF-compatible".

Note dates go into `context`, not `created_at`. The daemon stamps `created_at` itself, and letting a client set it would be a wire change.

### D9. Policy comes from the folder, not from the note

The content class (own, clipping, agent) and whether a folder is indexed at all are decided by path prefix in the user's config. Frontmatter can add ordinary tags and metadata but cannot set the class, cannot use reserved tag prefixes, and cannot opt a note *in*.

*Why:* the user chose where a note lives. A clipped web page chose its own frontmatter. Trust has to hang off the thing the user controls.

Notes can opt *out* from the inside (`exclude_tags`), because honoring a request to index less is always safe.

Since the daemon derives trust class and a client cannot lower it, clippings are down-weighted in v1 through lower `importance` and identified by their class tag. A proper trust distinction for vault content belongs with the cross-namespace recall work.

### D10. Off-machine processing needs explicit consent

Sync refuses to write if the daemon's embedding provider or enrichment endpoint is remote, unless the user has set `allow_remote_processing = true` for the vault.

*Why:* the offline providers are the default, but a user who has configured a hosted embedding provider for code memories would otherwise send their daily notes and people notes to the same vendor without having decided to.

*Limitation:* the CLI can read the database's recorded embedding model and the user config, but the daemon's live environment is the real authority. See open question Q2.

### D11. Merged recall is deferred; v1 access is by pointing at the namespace

In v1 the vault is searched by a client bound to the vault namespace: the CLI's `--namespace` option, or a second MCP server entry. Hooks stay bound to the project namespace, so vault content is never injected automatically.

*Why defer:* merged recall is the real engineering item (per-namespace candidate retrieval, score fusion across corpora of very different sizes, provenance in results, policy about what may be auto-injected) and it changes the wire contract. Shipping the index first gives a real corpus to design and measure that against.

*Cost accepted:* agents must choose to consult the vault, which means they will sometimes not think to.

### D12. No wire, type or schema change in v1

Everything above is built from existing client calls plus new CLI and config code. The contract drift guard should pass untouched, and that is an acceptance criterion.

*Why:* it keeps the feature reversible. If the approach turns out wrong, removing it means deleting a CLI module and archiving one namespace.

## Component Sketch

```
                 ~/.config/rusty-brain/config.toml  [vault]
                                │
  vault/ ──read only──▶ scan ─▶ policy ─▶ parse ─▶ chunk ─▶ redact ─▶ plan ─▶ execute
  (never written)        │        │                            │        │        │
                     no symlinks  exclude                   skip or     │   existing client calls
                     caps         before open               redact      │   remember / supersede /
                                                                        │   delete / link
                                                                        ▼        │
                                                  <db dir>/vault/<ns>.json       ▼
                                                  (0600, atomic)            daemon ─▶ SQLite
                                                                            namespace: vault
```

Modules, all under `crates/rusty-brain/src/vault/`:

- `scan`: directory walk, exclusion, caps. Returns relative paths only.
- `policy`: resolves folder rules to class, type, importance, skip.
- `parse`: frontmatter, inline tags, wikilinks.
- `chunk`: heading and paragraph splitting.
- `state`: sidecar read, write, lock, version.
- `plan`: pure function from (scan result, state) to a list of operations. This is where most tests live.
- `sync`: executes a plan against the daemon and updates state.

The planner being pure is deliberate: dry-run is "print the plan", and every edge case can be tested without a daemon.

## Consequences

**Good**

- The vault becomes searchable with ranked hybrid recall, from every agent rusty-brain already supports.
- Nothing in the vault can be damaged by the feature.
- A bad sync is recoverable in one command.
- No contract churn; small, removable surface.
- A real corpus and an eval baseline exist before any heavier machinery is considered.

**Costs**

- No single query spans project memory and vault until the follow-on work.
- The database now holds personal notes, which raises the stakes of the existing "same OS user can read everything" model (see SEC).
- Edited notes leave soft-archived rows behind until a hard-forget pass.
- Sync is manual or externally scheduled.

## Open Questions

- **Q1. Do maintenance jobs need to skip the vault namespace?** Retention, consolidation, importance and link-decay are off by default, but once enabled they could archive or alter vault memories the sidecar believes are live. Options: document `protected_tags = ["vault"]` and reconcile in `vault status` (cheapest); or have each job skip `vault`-tagged rows. Needs a read of how the scheduler selects namespaces.
- **Q2. How does the CLI learn the daemon's effective embedding and enrichment providers?** The recorded embedding model is in stats; the enrichment endpoint may only be knowable from the daemon's environment. If it cannot be read reliably, D10 needs a small daemon-reported field, which would be an additive contract change.
- **Q3. Does the write gate cover `update`, `link` and `delete`, or only `remember`?** VAULT-10's "agents read, and only read" depends on the answer. If the gate covers only new writes, an agent bound to the vault namespace over MCP could still archive or edit vault memories; the sync would repair content on the next run, but the gap should be closed or documented.
- **Q4. Does request-id replay apply to superseding writes** exactly as it does to plain ones? Expected yes; confirm with a test before relying on it.
- **Q5. Do links follow a supersede?** If links stay attached to the archived memory, milestone 2 must re-create inbound links whenever a target chunk is replaced (the PRD assumes this).
- **Q6. What does the namespace override accept**, a bare project name or the full `project:<name>` form, and does the per-directory pin store interact with a second MCP entry? Affects only documentation.
