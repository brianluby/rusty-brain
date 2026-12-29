# Architecture

This document describes how `rusty-brain` is put together: the crate boundaries,
the single-writer daemon, the write and recall data flows, the namespace model, and
the storage layout. It reflects what is **implemented today**. Like the rest of the
project, it is early-stage. Its broad automated suite emphasizes correctness;
there is no portable performance, large-corpus scale, sustained-concurrency,
resource-exhaustion, Voyage-quality, or multi-machine adoption measurement.
The supported local model has an offline authored-corpus semantic gate, and a
bounded N=5 Claude Code scorecard provides proxy capability evidence; neither
is production validation. For the user-facing overview and quickstart, see the
[README](../README.md).

## Design background

We surveyed existing agentic-memory systems before building this. They shaped the
ideas — ranking by a blend of recency, importance, and relevance, and treating
consolidation/forgetting as first-class — but their **architectures did not align
with our design criteria**: we wanted a local-first system assembled from small,
purpose-built crates with a single on-disk source of truth and a lean dependency
footprint, rather than a large general-purpose platform. The principles below are
the result, and they are enforced structurally (by the crate DAG and CI) rather than
left as guidelines.

| Principle | How it shows up |
|---|---|
| Focused crates, never a monolith | **18 workspace crates** with a compiler-enforced dependency DAG; heavy/optional pieces (ONNX) behind a feature flag; evaluation and contract guards stay outside the shipped runtime; supply-chain policy is checked in CI. |
| One database, one transaction, one truth | Memories, FTS, and vectors in a single SQLite file; all writes serialize through one thread; reads run concurrently over WAL. |
| Fail-closed boundaries | Namespace isolation and the embedding-dimension contract refuse to run on doubt. |
| Fail-open capture | Best-effort hooks continue on handled failures; this is not a whole-process wall-clock latency guarantee. |
| Reproducible from git | File-discovered, checksummed migrations; a CI gate rebuilds a fresh DB from committed SQL and exercises every query path. |
| Substrate, not orchestrator | Stores and retrieves memory; has no agent lifecycle and no LLM-driven evolution. The in-process job scheduler (consolidation, link-decay) is in-scope maintenance on the substrate itself, not agent orchestration. |

## Crate boundaries

Dependencies flow downward; no cycles.

```mermaid
flowchart TD
  subgraph bins["Binaries"]
    RB["rusty-brain<br/>(serve · mcp · client)"]
    HOOKS["rusty-brain-hooks<br/>(rb-hooks crate)"]
    INSTALL["rusty-brain-install<br/>(rb-install crate)"]
  end

  subgraph runtime["Runtime libraries"]
    rbdaemon["rb-daemon"]
    rbmcp["rb-mcp"]
    rbagents["rb-agents"]
    rbconfig["rb-config"]
    rbproto["rb-proto"]
    rbengine["rb-engine"]
    rbenrich["rb-enrich"]
    rbembed["rb-embed"]
    rbsearch["rb-search"]
    rbstore["rb-store"]
    rbredact["rb-redact"]
    rbtokens["rb-tokens"]
    rbtypes["rb-types"]
  end

  RB --> rbdaemon
  RB --> rbmcp
  RB --> rbconfig
  RB --> rbembed
  RB --> rbproto
  RB --> rbredact
  RB --> rbstore
  RB --> rbtypes
  RB --> rbtokens
  HOOKS --> rbagents
  HOOKS --> rbconfig
  HOOKS --> rbproto
  HOOKS --> rbredact
  HOOKS --> rbtokens
  INSTALL --> rbagents

  rbdaemon --> rbconfig
  rbdaemon --> rbengine
  rbdaemon --> rbenrich
  rbdaemon --> rbembed
  rbdaemon --> rbstore
  rbdaemon --> rbproto
  rbmcp --> rbproto
  rbmcp --> rbtokens
  rbagents --> rbconfig
  rbagents --> rbproto
  rbagents --> rbtokens
  rbenrich --> rbengine
  rbengine --> rbembed
  rbengine --> rbsearch
  rbstore --> rbredact

  rbconfig --> rbtypes
  rbproto --> rbtypes
  rbagents --> rbtypes
  rbenrich --> rbtypes
  rbengine --> rbtypes
  rbembed --> rbtypes
  rbsearch --> rbtypes
  rbstore --> rbtypes
  rbmcp --> rbtypes
  rbtokens --> rbtypes

  subgraph dev["Development and CI only"]
    EVAL["rb-eval"]
    GUARD["rb-contract-guard"]
  end
  EVAL -.->|"offline harness"| rbengine
  EVAL -.-> rbembed
  EVAL -.-> rbsearch
  EVAL -.-> rbstore
  EVAL -.-> rbtypes
  GUARD -.->|"inspects wire + migrations"| rbproto
  GUARD -.-> rbtypes
  GUARD -.-> rbstore

  classDef client fill:#e3f2fd,stroke:#4781c4,color:#0d2b4e;
  classDef proc fill:#ede7f6,stroke:#7e57c2,color:#311b54;
  classDef store fill:#fff3e0,stroke:#ef8e3a,color:#5a3209;
  classDef embed fill:#e8f5e9,stroke:#52a45a,color:#1b3d20;
  classDef decision fill:#fff8e1,stroke:#d4a72c,color:#5a4708;
  classDef accent fill:#fce4ec,stroke:#c96198,color:#5a1535;
  classDef base fill:#eceff1,stroke:#90a4ae,color:#263238;
  classDef muted fill:#f5f5f5,stroke:#bdbdbd,color:#616161;
  class RB,HOOKS,INSTALL client;
  class rbmcp,rbdaemon,rbengine,rbenrich,rbagents,rbconfig,rbproto,rbtokens proc;
  class rbstore store;
  class rbembed embed;
  class rbsearch decision;
  class rbredact accent;
  class rbtypes base;
  class EVAL,GUARD muted;
  style bins fill:#f2f7fd,stroke:#9bbbe0,color:#0d2b4e;
  style runtime fill:#f6f3fb,stroke:#b9a7da,color:#311b54;
  style dev fill:#f5f5f5,stroke:#bdbdbd,color:#616161;
```

All 18 manifest members appear above. `rb-eval` depends on the
engine/store/search/embed crates for its offline harness but is excluded from
the shipped binary's dependency closure. `rb-contract-guard` inspects the wire
types and migrations from source and checks the compatibility snapshot in CI.

## Current product surfaces

- **CLI:** local client and operator commands, including `init`/`import`,
  `doctor`/`stats`, and portable `export`/`backup`/JSON `restore`.
- **MCP:** 12 existing tools remain routable over stdio; the default
  `tools/list` advertises six of them. Setting `RB_MCP_FULL_TOOLSET` to `1`
  or `true` (case-insensitive) advertises all 15. This opt-in gates both discovery
  and invocation of `decision_write`, `decision_get` and `decision_impact`.
  It is not authorization.
- **HTTP:** an optional, default-off loopback listener that mirrors the common
  wire operations for local non-MCP clients. It is not multi-host and is not an
  authentication boundary; admin and streaming operations remain unavailable
  over HTTP v1.

### Rust API migration for memory recovery and capture

The v5 wire contract is distinct from the Rust source API. When updating a
custom backend or a direct crate consumer:

- Replace `MemoryBackend::write_keyed` with `write_with_receipt`. `Some(key)`
  requires atomic ledger handling; `None` is an unkeyed capture. A collapsed
  write returns `KeyedWrite::Collapsed` with the actual survivor, not a replay.
- Handle `Request::Decision`, `Response::DecisionCurrent` and
  `Response::DecisionImpact` in exhaustive Rust matches. On the v5 wire,
  clients require `agent_decisions` and anchor support. They do not downgrade
  a decision to an ordinary remember or an unhashed write. Custom backends
  without an atomic `MemoryBackend::write_decision` implementation refuse it.
- Use `rb_types::WalCheckpointOutcome` instead of `rb_proto::ScrubCheckpoint`
  or `rb_store::WalCheckpointOutcome`. The serialized `busy`, `log_frames`
  and `checkpointed_frames` fields are unchanged.
- Iterate `RetentionSweepEffects::committed` as `(memory_id, oplog_position)`
  pairs instead of `archived_ids` or `purged_ids`. The sweep mode identifies
  the operation. Publish each change at its own position.
- `HookEvent::PostToolUse` now includes `tool_call_id`. Pass `None` if the
  host supplies no usable handle. A handle is not evidence of a successful read.

## The single-writer daemon

All persistence goes through one daemon process. Exactly one OS thread owns the write
connection; every mutation is sent to it over a bounded channel and applied serially.
Reads are served from a pool of separate connections over SQLite WAL, so they never
block the writer or each other. After each committed write, the daemon publishes a
small change event on an in-process broadcast channel, which is how the CLI's
`subscribe` command and the MCP `poll_changes` tool learn about cross-agent activity.

Decision writes use this same writer, not a separate decision database. A
verified local CLI or MCP client supplies a normalized key, claim, rationale,
hashed file evidence and request ID. The daemon applies ordinary write policy,
provenance and embedding to an architecture decision without granting human
curation. A known receipt avoids composition. Under the immediate transaction,
the writer checks the namespace's 30-day receipt again **before** inspecting
ownership. A matching retry returns the original UUID even after retirement or
purge, without extending expiry. Changed arguments or a different operation
under that ID are refused.

Creation requires a vacant key. Replacement requires the expected UUID to
still hold that key in the same namespace and rejects curated, quarantined or
confidence-exhausted holders. A dispute alone does not release the key.
Unlike a best-effort session fold, a stale replacement never stores a separate
note. Insertion, archival, the successor pointer, key transfer and receipt
commit together; only a successful first write publishes changes at their
committed log positions. Exact lookup and direct impact inspection each use
a read-pool snapshot, not ranked recall or an access bump. A receipt is not
proof of current ownership.

```mermaid
flowchart LR
  subgraph clients["Clients (CLI · MCP · hooks)"]
    C1["client"]
  end

  C1 -->|"length-delimited JSON<br/>over Unix socket"| LISTEN["listener"]

  subgraph daemon["rusty-brain daemon"]
    LISTEN --> ROUTE{"read or write?"}
    ROUTE -->|writes| WQ["bounded mpsc"]
    WQ --> WRITER["single writer thread<br/>(owns write connection)"]
    ROUTE -->|reads| POOL["read pool (WAL)"]
    WRITER -->|"after commit"| BUS["broadcast: MemoryChanged"]
    BUS -->|"subscribe / poll_changes"| C1
  end

  WRITER --> DB[("SQLite + sqlite-vec")]
  POOL --> DB

  classDef client fill:#e3f2fd,stroke:#4781c4,color:#0d2b4e;
  classDef proc fill:#ede7f6,stroke:#7e57c2,color:#311b54;
  classDef store fill:#fff3e0,stroke:#ef8e3a,color:#5a3209;
  classDef decision fill:#fff8e1,stroke:#d4a72c,color:#5a4708;
  classDef accent fill:#fce4ec,stroke:#c96198,color:#5a1535;
  class C1 client;
  class LISTEN,WQ,WRITER,POOL proc;
  class ROUTE decision;
  class BUS accent;
  class DB store;
  style clients fill:#f2f7fd,stroke:#9bbbe0,color:#0d2b4e;
  style daemon fill:#f6f3fb,stroke:#b9a7da,color:#311b54;
```

This replaces an earlier single-file, exclusive-lock approach that serialized agents
with no read concurrency and no change propagation; the WAL + single-writer model
allows concurrent multi-agent access while keeping writes consistent.

## Write path (`remember`)

A write resolves the namespace, **validates against the per-namespace write gate,
enriches the note, builds the embedding input, generates the vector, persists
everything in one transaction, and (best-effort) links the new memory to similar
existing ones.** The gate runs before enrichment, embedding, and the store — a
rejected write never costs an embedding call and never reaches SQLite
(§Write-path defenses).

```mermaid
%%{init: {'theme':'base','themeVariables':{'actorBkg':'#ede7f6','actorBorder':'#7e57c2','actorTextColor':'#311b54','actorLineColor':'#b9a7da','signalColor':'#6b6b7b','signalTextColor':'#33333a','noteBkgColor':'#fff3e0','noteBorderColor':'#ef8e3a','noteTextColor':'#5a3209'}}}%%
sequenceDiagram
  participant Client
  participant Daemon
  participant Engine
  participant Enrich
  participant Embed
  participant Store as Store (writer thread)

  Client->>Daemon: Remember { content, type, importance, tags, context, evidence? }
  Daemon->>Daemon: stamp origin_channel (hook/mcp/cli from the UDS peer; http on the listener)
  Daemon->>Engine: remember(input)
  Engine->>Engine: write gate: namespace policy (types, channels, sizes, anchors)
  alt policy violation
    Engine-->>Client: structured rejection [write-gate:<code>] — nothing stored
  end
  Engine->>Enrich: summary / keywords / type (heuristic, or LLM if configured)
  Note over Engine: embedding_input = content + keywords + tags + context
  Engine->>Embed: embed(embedding_input)
  Embed-->>Engine: vector (fixed dim)
  Engine->>Store: insert note + vector + trust_class + stamps (one transaction)
  Store-->>Engine: ok
  Engine-->>Engine: link to similar memories (best-effort)
  Engine-->>Daemon: MemoryId
  Daemon-->>Client: { id }
  Note over Daemon: publish MemoryChanged after commit
```

Notes on the embedding input: enrichment runs *before* embedding, so the composite
input (content plus enrichment fields) is fully populated. Each row is stamped with
the embedding model and a composition version; the `reembed` command re-embeds rows
whose stamp is stale, bounded and idempotently, so the corpus can migrate to a new
representation without a flag day.

### Write-path defenses

Three layers sit on the write path (see `docs/THREAT_MODEL.md`, "The write
path", for the threat framing):

- **Validation gate** — the engine composes the per-namespace policy from
  `[write_gate]` (flattened section defaults plus
  `[write_gate.namespaces.<ns>]` overrides; on by default, unknown keys fail
  closed) and checks content type, channel, content/context sizes, and typed
  anchors **before** enrichment, embedding, or the store. Rejections are
  structured (`[write-gate:<code>]`) so a client can distinguish *policy*
  from *failure*. The gate is policy, not a filter: it decides whether a
  write is permitted at all, never what it says.
- **Channel trust tags** — the daemon stamps `origin_channel` from the
  connection's handshake surface (`hook`/`mcp`/`cli` over the UDS) or
  `http` on the loopback listener; no request payload can set the column.
  The UDS credential proves the peer's UID, not its binary — the surface is
  the honest client's self-report (same-user honest-path separation, not
  executable verification). Rows whose origin is not
  trusted by the namespace policy are **quarantined** — persisted for audit
  and admin `forget`, excluded from recall and context, and marked
  `[quarantined]` in CLI/MCP listings.
- **Compaction source filtering** — hook folds (session summaries,
  pre-compact snapshots) drop instruction-shaped entries before they can
  become durable memories (MPBench V-P2/V-S3), and the fold trigger stays
  lifecycle-structural, never content length.

Trust classes ride the same seam: the daemon **derives** each write's
`trust_class` from the channel plus client-declared *evidence* (never a class
itself — a channel can only claim what it can substantiate, anything else is
a hard rejection), and recall applies the class as a multiplicative prior
(§Recall path, trust-class prior).

## Recall path

Recall gathers candidates from three independent paths, fetches their notes in one
batch, ranks them with pure functions, and annotates contradictions before returning.

Keyword SQL and native sqlite-vec primary-key prefiltering apply the complete
recall filter plus quarantine/confidence eligibility **before** channel cutoffs.
`limit * 4` buys ranking headroom among eligible candidates; it is not a
post-filter completeness promise. Explicit vector filters materialize eligible
indexed IDs before distance/top-k; the default KNN fast path reruns that prefilter
if its safety probe encounters an ineligible row. The 4096-neighbor cap remains,
but applies to eligible vectors on these paths. Filtered work is corpus-dependent.
Archived recall has no vector channel. Graph expansion spends its one hop only
from an eligible seed and rechecks fetched neighbors for races.

An otherwise-eligible one-candidate probe on empty explicit-filter results
preserves `filter_excluded`; degraded-backend precedence is unchanged. The
common unfiltered path does not pay for this probe. Its vector eligibility SQL is
prepared once per search, and keyword statement preparation is reused.

Bounded latency verification uses identical 512-note offline CLI corpora and
five interleaved, feature-matched baseline/current pairs, plus 512/4096-note
SQL-channel probes. The paired CLI median shift was +0.6%, with both positive
and negative pair deltas and overlapping run ranges: no clear regression in
this check, not a zero-cost or production-scale guarantee. Reproduce the
channel probe with:

```bash
cargo test -p rb-store --release --test recall_fast_path_latency -- --ignored --nocapture --test-threads=1
```

```mermaid
flowchart TB
  Q["query"] --> EMBED["embed query (raw)"]
  Q --> KW["FTS5 keyword search"]
  EMBED --> VEC["sqlite-vec similarity"]
  KW --> SEED["graph seed:<br/>top in-namespace keyword hit"]
  SEED --> GRAPH["1-hop graph expansion"]

  KW --> MERGE["unique candidate set"]
  VEC --> MERGE
  GRAPH --> MERGE
  MERGE --> FETCH["one batched fetch<br/>(namespace-scoped, active, non-quarantined)"]
  FETCH --> RANK{"ranking mode"}
  RANK -->|Linear default| LIN["weighted blend of<br/>vector · keyword · graph · importance · recency"]
  RANK -->|Rrf opt-in| RRF["two-stage RRF<br/>rank fusion → priors"]
  LIN --> CONF["× confidence dampener (floor)"]
  RRF --> CONF
  CONF --> TRUST["× trust-class prior<br/>(admission floor)"]
  TRUST --> CONTEST["annotate contested + stale<br/>(fail-open annotations)"]
  CONTEST --> ABSTAIN{"abstention gate<br/>(Linear only; RRF passes through)"}
  ABSTAIN -->|top ≥ bar| OUT["ranked SearchResults<br/>+ optional corpus snapshot"]
  ABSTAIN -->|below bar| ABST["ABSTAIN: reason code,<br/>no results"]

  classDef client fill:#e3f2fd,stroke:#4781c4,color:#0d2b4e;
  classDef proc fill:#ede7f6,stroke:#7e57c2,color:#311b54;
  classDef embed fill:#e8f5e9,stroke:#52a45a,color:#1b3d20;
  classDef decision fill:#fff8e1,stroke:#d4a72c,color:#5a4708;
  classDef accent fill:#fce4ec,stroke:#c96198,color:#5a1535;
  class Q,OUT client;
  class RANK,LIN,RRF,ABSTAIN decision;
  class CONF,CONTEST,TRUST accent;
  class EMBED,VEC embed;
```

Ranking lives in `rb-search` as pure, deterministic functions:

- **Linear (default):** a weighted sum of normalized signals — vector similarity,
  keyword reciprocal rank, graph proximity, importance, and a 30-day-half-life recency
  term.
- **RRF (opt-in):** Reciprocal Rank Fusion of the three paths' rank lists, followed by
  importance/recency/confidence priors. Scale-free; the default flips only if/when the
  offline harness shows it wins.
- **Confidence dampener:** the final score is multiplied by `floor + (1 - floor) *
  confidence` (default floor 0.5), so a low-confidence memory is suppressed but never
  zeroed. Applies in both modes.
- **Trust-class prior:** the damped score is multiplied by the memory's trust-class
  factor (measured CI 1.00 > measured local 0.95 > human-confirmed 0.90 >
  agent-attested 0.80 > inferred activity 0.70), with an identically-scaled
  admission floor — a measured result never ranks below an agent-attested one on
  identical signals, and the class never rescales across the scale in a way the
  floor would hide. Applies in both modes.
- **Contradiction and staleness surfacing:** a result is flagged `contested` when the
  memory has an active `contradicts` link (inbound or outbound), and `stale` when a
  commit-anchored memory's repo state has moved past its anchor (bounded git snapshot,
  fail-open). Both are read-side annotations computed after ranking and are
  **fail-open** — a lookup failure returns unannotated results rather than failing
  recall.
- **Abstention gate** (Linear mode only, `ABSTAIN_THRESHOLD` = 0.22, calibrated from
  the recorded score distributions behind the W1.3 floor): the daemon uses
  this default when `[search] abstain_threshold` is omitted, including on
  auto-start. A finite positive value through `1.0` overrides it on restart;
  `0.0` disables only the top-result check, not the independent candidate
  floors or eligibility checks. If the best surviving candidate
  falls below the bar, recall returns **no results** plus a machine-readable reason
  (`no_candidates`, `below_threshold`, `filter_excluded`, `degraded_backend`) —
  ABSTAIN is a distinct outcome from an empty result set on every surface.
  The bar scales with the top hit's session and trust priors. RRF is exempt
  (uncalibrated scale). A degraded empty answer always reports `degraded_backend`,
  even when the gate withheld keyword evidence.
- **Ranked audit**: UDS, HTTP and structured MCP responses can include a
  `snapshot`, even for an empty, abstained or degraded read. Its fingerprint is
  `memories:generation:last_write_epoch_s`. Count (including archived rows)
  and latest authored update are namespace-scoped. Generation is store-wide
  because other namespaces can alter shared keyword ranking. It covers vector
  replacement, anchor observations, dependency and dispute evidence, not
  access-only counters. It is neither a replay cursor nor the namespace and
  global-admin oplog watermark used for stable context.

After embedding, ranked recall checks the revision before candidate lookup
and again in the same statement as the scoped aggregate after final annotation.
A change, unavailable annotation or missing, busy or failed probe omits the
field: **unverified**, not an empty corpus. Optional probes never queue for a
reader and have a 25 ms budget each. No search, provider call or access credit
is repeated. Required reads and explicit dispute filters still fail on errors.

The query itself is embedded raw (only the stored *document* representation is
composite). Vector search currently uses `sqlite-vec` brute-force KNN, which is
appropriate at small/medium scale; an approximate index is a documented future option,
not a hidden assumption.

## Stable context and detail navigation

Wire v3 replaces the old activity tuple with
`ContextResult { context: ProjectContext { stable, snapshot, repo_state } }`.
`ContextEntry` is bounded navigation: UUID, type, short incomplete subject,
bounded provenance, trust/curation/dispute/staleness fields and a full-evidence
change fingerprint. Full content, context and source anchors stay behind
`get`/`history`; even several large stored constraints cannot overflow a context
response by eagerly copying their bodies into it.

The engine selects eligible current decisions, constraints and preferences before
the SQL cutoff. Corpus generation and live Git snapshots bracket constituent
reads; inconsistency retries boundedly and then fails closed. Global scrub/admin
mutations invalidate relevant snapshots without changing authorial timestamps.
This is validated observation, not a lock against later external writes.

`rb-tokens::context` shares lower-trust framing, whole-entry budgeting and bounded
prepared-handle state across hooks, CLI and MCP without pulling agent/evaluation
crates into the default CLI runtime. Prepared output is not a host acknowledgement.
Changed prior context gets a current-state correction on supported refresh/recall;
old host text cannot be revoked. Exact stored evidence remains unverified advice,
not permission to execute it.
For commit-anchored entries, currentness fingerprints include whether repository
HEAD is resolvable. Losing or recovering that evidence invalidates earlier
preparation even when `stale` stays false: unknown state is not proof of staleness.
Unbound entries do not acquire a repository-state dependency.

## Namespace model

Every memory belongs to exactly one namespace, and reads and writes are scoped to
it. The daemon fails closed on row access: a query cannot return memories from
another namespace. The `contested` flag requires both ends of a `contradicts` link
to be active and in the same namespace. Keyword ranking is not namespace-independent:
the shared FTS index uses corpus-global BM25 statistics, so foreign-namespace rows
can influence the ordering and cutoff of local results without being disclosed.

```mermaid
flowchart TD
  GLOBAL["global"]
  P1["project:my-app"]
  P2["project:other"]
  S1["session:my-app:abc123"]

  GLOBAL -.->|broadest| P1
  P1 -.->|narrowest| S1

  classDef global fill:#e8f5e9,stroke:#52a45a,color:#1b3d20;
  classDef project fill:#e3f2fd,stroke:#4781c4,color:#0d2b4e;
  classDef session fill:#ede7f6,stroke:#7e57c2,color:#311b54;
  class GLOBAL global;
  class P1,P2 project;
  class S1 session;
```

The CLI and hooks resolve the current namespace off the async runtime before any work
begins, through one shared implementation (`rb-config`), first hit wins:

1. an explicit `--namespace` flag or `RUSTY_BRAIN_NAMESPACE` env override;
2. a repo-committed `.rusty-brain.toml` (`namespace = "..."`), read from the blob
   committed at `HEAD` (`git show HEAD:.rusty-brain.toml`) — identity survives cloning
   under any directory name, and only the committed content counts: an untracked or
   locally-modified worktree file cannot redirect the namespace and is ignored with a
   warning (commit it to take effect);
3. a `CLAUDE.md` front-matter `project:` key, walking from the working directory up to
   and *including* the git toplevel, never past it (there is no first-H1 fallback). A
   `project:` that differs from the toplevel name is never silently trusted: the CLI
   warns and uses it only once pinned via `--accept-namespace-override` (known-hosts
   style); hooks never honor an unpinned override — they log it and fall back — so a
   malicious repo's own `CLAUDE.md` cannot claim another project's namespace;
4. the git top-level directory name;
5. the working directory name; else `global`.

Detection shells out to git and reads files, so it runs synchronously off the runtime
to respect the "no blocking I/O on async workers" rule.

**Inspection versus activation.** `init --project` and `doctor --project` share
this selector and additionally inspect the physical checkout, HEAD tree, index,
disk and local pin evidence separately. Bounded system-Git plumbing runs without
caller PATH lookup, lazy fetches or optional writes. Unsupported layouts and
unavailable evidence remain unknown, not a verified absence. Only `init --project
--apply --name NAME` may create a missing root identity. It rechecks the snapshot
before no-replace publication; it does not lock Git or activate a staged name.
Installation uses the selected project directory or explicit user scope, MCP binds
at startup, and hooks resolve the host event directory. Check each independently.

**Lost hook acknowledgements.** If a transcript is unavailable, a same-user
project hook can use the v5 `fold_receipt` capability to look up its original
summary ID without writing a replacement. The daemon checks the session and
agent before returning the ID. Only the original read targets are linked;
later activity waits for a complete summary. With an older daemon or no
verified receipt, the reservation stays pending. A prompt prepared without
scratch warns that earlier context cannot be verified.

**Project readiness.** A v5 daemon advertises `project_readiness` on local UDS.
The operator client verifies private files and kernel peer UID before sending a
project handshake without identity or cwd. The five-second budget covers connect,
handshake and one request. No autostart or fallback SQLite open. Server dispatch
requires a verified same-user peer and project namespace; no HTTP or MCP route.
The additive request and response require updating exhaustive Rust matches, not
an upgrade for legacy v5 clients. Missing capability is a compatibility warning.

One read-pool transaction checks the connection's site against metadata and counts
live project rows by vector presence in the same partition, then model/input stamp.
Missing takes precedence over stale; pending is their sum. Busy, interrupted or
inconsistent samples never yield partial counts. The client compares namespace,
canonical path and device/inode before and after against admission, plus site
agreement. Mismatches fail without displaying foreign counts. No historical site
ID is configured; a match does not prove the operator picked the intended profile.

## Storage layout

A single SQLite file holds everything, opened in WAL mode:

- **`memories`** — the note rows (content, enrichment, type, importance, confidence,
  timestamps, archive/supersede state, the embedding model + composition-version
  stamps, and provenance: `origin_user`, `origin_host`, `origin_agent`,
  `origin_source`, `session_id` — nullable, never backfilled, so pre-provenance rows
  keep `NULL`). `human_curated` is a dedicated, default-false maintenance-protection
  bit, not a tag, trust classification or authorization principal.
  `legacy_unknown` is a separate persisted historical classification: migration
  015 marks preexisting NULL-source/NULL-channel rows, while new identity-less
  writes default false and remain explicitly unverified. Historical rows stay
  available for audit but are filtered before recall/context limits, including
  after curation or restore. A capability-gated, namespace-scoped exact-content
  probe deduplicates historical restores with a boolean response rather than
  materializing the corpus or depending on the ordinary list cutoff.
- **`memory_vectors`** — a `sqlite-vec` virtual table of embeddings, one per memory.
- **`memory_links`** — directed edges between memories (e.g. `references`,
  `contradicts`) with a decaying strength.
- **`memory_oplog`** — a durable operation log: one row per mutation (insert, update,
  archive, supersede, link/unlink, confidence and link-strength changes), appended in
  the same transaction as the mutation itself, ordered by a site-local monotonic `seq`
  and stamped with this database's `site_id`.
- **full-text index** — an FTS5 index over content for keyword search.
- **`meta`** — invariants seeded at init: the embedding dimension, the embedding model
  identity, the current embedding composition version, and the `site_id` (uuid v4)
  stamped onto oplog rows.

**Point-in-time lists (recording time).** Every timestamp is recording
(transaction) time stored as whole Unix seconds, and `archived_at` is write-once,
so `list --as-of T` (`RecallFilter.as_of`, list only) answers "what did the store
hold as active at T?" with `created_at <= T AND (archived_at IS NULL OR
archived_at > T)`. It replaces the archived-state predicate (`--archived`, or a
wire `state` other than the default, is a validation error), rejects sub-second
instants, orders by `(created_at, memory_id)` and pages with a `next_after`
keyset cursor (`truncated` is computed by fetching one row past the daemon's
1,000-row clamp or the requested limit). Its limits are stated in every
response (`temporal_basis: "recorded"`, `precision: "second"`, `metadata:
"current"`): it is not validity time, a row created and archived in the same
second is never a member, summary/tags/importance/confidence are the current
values, and purged rows never appear. Ranked recall refuses `as_of` because
archived rows have no vectors. The daemon advertises an `as_of` handshake
capability and clients refuse to send `as_of` without it, because an older
daemon would drop the field and answer an ordinary active-only list. `history`
entries carry each version's `archived_at` ("current until"). See
`docs/eval/2026-10-18-point-in-time-recall-assessment.md` (Vikunja #88/#102).

Migrations are individual `NNN_*.sql` files discovered at build time, checksummed, and
applied transactionally. A CI test builds a brand-new database from the committed SQL
and runs every query path against it, so the schema the code expects and the schema the
migrations produce cannot silently diverge.

Two open-time invariants are load-bearing and fail closed. The embedding dimension is
seeded on first init and verified on every startup, and every vector read is
length-checked: a provider whose dimension disagrees with the stored value makes the
daemon refuse to start rather than write mismatched vectors. The embedding model
identity (`meta.embedding_model`) is the second: a same-dimension provider swap also
refuses to start — mixed vector spaces must be impossible — unless explicitly accepted
via `serve --accept-model-change` (or `RB_ACCEPT_MODEL_CHANGE=1` for auto-start).
Acceptance opens without loading the old vector layout and, in one immediate
transaction, replaces the derived vec0 index, updates the model/dimension/layout
markers and invalidates embedding-input stamps. Authoritative rows, anchors, graph,
oplog and site identity stay unchanged. Bounded `reembed` batches process active rows;
skips remain retryable and completion is `scanned=0`, not merely `changed=0`.
An identical model/dimension acceptance is a no-op, preserving partial progress.
A legacy database with no global model marker is reconciled from
`SELECT DISTINCT memories.embedding_model`: an empty corpus or one matching model
may seed the marker; conflicting or mixed corpora require explicit acceptance.

Daemon serving and standalone acceptance acquire the same nonblocking admission
guard before opening SQLite connections. Private `0600` sidecars live in the
owner-owned `0700` directory `<OS-account-home>/.rusty-brain-db-admission`, keyed
by the open database's device/inode so aliases and separate sockets coordinate.
The canonical home is resolved for the effective UID, independently of `HOME`,
XDG and temporary-directory overrides. Unsafe or unavailable homes fail closed,
without a fallback lock root. The guard outlives daemon, writer-thread and borrowed
read-pool connections, including cancelled asynchronous callers. Sidecars are
never unlinked; do not remove them while a daemon is running.
SQLite's own file is not flocked (that conflicts with WAL locking on macOS).
This is cooperative exclusion only: stop all pre-upgrade daemons before switching
from the former `/tmp` admission directory, and stop legacy binaries and unmanaged
SQLite clients before migration. Database replacement by an unrelated process is
not an enforced boundary.

The database file holds captured memory text, so it gets the same posture as the
daemon socket: the file is created `0600` and tightened fail-closed on every open
(including leftover `-wal`/`-shm` siblings from an unclean shutdown), and the daemon
creates the data directory `0700` when it creates it.

## Namespace backup and recovery

Portable export and backup use a dedicated read-only connection to the
configured database, not a sequence of independently changing list pages.
The reader pins one WAL view and releases it before publishing or copying to
stdout. For a live daemon, local stats report the device and inode retained
by the admission guard. The CLI compares both the configured path and the
pinned reader against that identity; SQLite's file-moved check prevents a
replacement at the same path from passing as the original open file.
No inference or network service is needed. Portable JSON v1 projects
active notes for ordinary import; a verified JSON v2 backup carries lifecycle
state, restricted notes, ordered events, anchors, observations, links, review
watermarks, replay receipts and compatible vector values. Stale vectors are
omitted. Full-text search is rebuilt from the restored rows.

Recovery verifies schema checksums, section layout, counts and integrity in
a private staging database. It accepts known source migration prefixes 019–022;
upgrade older databases normally before making a recovery snapshot. Earlier
schemas confer no similarity-hint privileges and have no purged-dependency
rows. The target keeps its own site, replay sequence and recall revision.
Recovery remaps local keys and event positions and preserves the original
receipt ages. A populated target must be current and compatible. The same
admission guard used by the daemon excludes online installation. A conflict
aborts the entire transaction, not just the conflicting row. This is neither
replication nor arbitrary namespace cloning.

## What is intentionally out of scope (for now)

These are designed-but-not-built seams, called out so they read as boundaries rather
than gaps:

- **LLM-assisted evolution** — reconciliation and reflection beyond the
  deterministic consolidation, decay, and importance-recalibration jobs that
  already ship.
- **Networked / multi-host operation** — today the daemon is single-machine and
  per-user; a networked surface with real authentication is a separate future crate.
- **Approximate vector search (ANN)** — the current brute-force KNN has a documented
  scale ceiling.
- **Byte-exact database images and replication.** Logical namespace recovery
  does not reproduce a SQLite file or synchronize independent writers.

## Honesty note

Everything above is implemented and exercised by unit and integration tests. Retrieval
quality is now gated offline with committed real `all-MiniLM-L6-v2` vectors over 205
memories plus an untouched 20-query holdout, alongside the deterministic ranking
regression harness. The bounded N=5 Claude Code scorecard adds small-sample proxy
capability evidence: its recovery run was safe with zero memory-induced errors,
and 2/4 tracked dimensions passed. Together these are evidence at authored
first-release scale, not proof of portable performance, large-corpus behavior,
Voyage quality, resource-exhaustion resilience, real-world value, multi-machine
adoption, or production hardening; those remain separate gates.
