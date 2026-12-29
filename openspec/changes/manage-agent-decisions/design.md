# Design

## Context

Discovery baseline: `404e013` (M2.3 merged). See [proposal](proposal.md) and the [decision](specs/agent-decisions/spec.md) and [read-set](specs/session-read-set/spec.md) deltas. M2 left five diagnostic misses open. Exact key lookup is a separate read, not a precision improvement to ranked recall.

| Surface today | Evidence relative to the repository root | M3.1 gap |
|---|---|---|
| CLI | `crates/rusty-brain/src/run.rs:481–528,663–705,1198–1263` | `remember` can take key, request ID and predecessor, `choices` lists by key, `history` inspects an ID. An explicit CLI supersede authorizes curated retirement; that is not an agent permission. |
| MCP and installer | `crates/rb-mcp/src/tools.rs:32–76`, `proxy.rs:198–281,547–552`, `crates/rb-install/src/installers/claude_code.rs:17–36` | Six of twelve tools advertised and auto-approved by default. Hiding a tool does not disable dispatch. Generic remember parses locators but supplies neither key, request ID nor predecessor, and hides replay. |
| Protocol and writer | `crates/rb-daemon/src/server.rs:2123–2225`, `crates/rb-store/src/store/requests.rs:95–179`, `core.rs:662–716`, `migrations/019_choice_keys.sql` | The ledger and partial unique index exist. A missing or retired predecessor can still leave a fresh live note under generic supersession. Uniqueness alone does not protect a vacant key or an active predecessor whose key was cleared. |
| Inspection | `crates/rb-engine/src/engine.rs:1650–1706`, `crates/rb-store/src/store/history.rs:45–103,616–656`, `review.rs:371–406,616–734` | Get charges access; ordinary list annotation is best effort. History scopes both endpoints and pins a snapshot but drops stored hashes. A bounded general review page is not an exhaustive source-specific impact query. |
| Hooks | `crates/rb-hooks/src/capture.rs:395–408,468–503,541–629`, `crates/rb-install/assets/omp-extension.ts:508–547`, `crates/rb-agents/src/omp.rs:53–87` | Only successful recall/get/context envelopes can currently feed the read set. Neither a transcript correction nor a returned write ID proves a keyed decision was read. |

## Goals / Non-Goals

**Goals:** One explicit decision workflow from two clients. The daemon owns consistency. A reader can distinguish the current holder, the version it read, its recorded evidence, active disputes and the impact of retiring that version.

**Non-goals:** No change to generic remember, choices, update, ranked recall, default schemas, HTTP routes, installer approval list or the automatic fold's retry rules. No alias registry, new decision table, automatic key extraction, cross-namespace fallback, synthetic provenance, multi-file evidence bundle, conflict resolution, historical validity inference or model call for discovery. M3.2–3.4 remain separate.

## Decisions

### 1. Separate the privileged intent from default tools

Use three new full-toolset operations with matching CLI commands. `RB_MCP_FULL_TOOLSET` must be set for both advertisement and dispatch of **these three**; check before parsing paths or invoking the proxy. Keep existing twelve tools directly routable. This is a product opt-in, not authentication. Do not add permissions or hide new mutation arguments in the auto-approved `remember` schema. Preserve the default 900-token tools list, 150-token instructions and 600-token context ceilings. Document how clients restart with the full toolset and that host approval can still be required.

| Full MCP | CLI under `rusty-brain decision` | Contract |
|---|---|---|
| `decision_write` | `write KEY CLAIM --rationale TEXT --file SPEC --request-id RID [--supersedes UUID]` | `choice_key`, `content`, `rationale`, `file`, `request_id`; optional `supersedes` is the expected current UUID, never a best-effort hint. Returns `{id, replay}` including false. |
| `decision_get` | `get KEY` | `choice_key` only. Returns `{status, choice_key, holder}`; `available` has one scoped holder, `absent` and `restricted` have null holder. Restricted includes a reason, not claim text. |
| `decision_impact` | `impact SOURCE_UUID [--after UUID] [--limit N]` | `source_id`, optional `after` and `limit`. Returns `{source_id, items, truncated, next_after}` for pending direct dependents, not a plan that can be applied. |

Use CLI `--json` and identical JSON in MCP text and structured output. Bind namespace to the connection. Reject unknown fields, null/malformed optional UUIDs (never downgrade replacement to creation), invalid keys, blank text and unsupported intent. Local argument errors are invalid params; daemon failures remain typed `isError` results with safe messages, not empty successes. Separate transport failures from refusals. Human-readable output must label disputes, restrictions and unverified sources, and escape terminal controls. Existing `history(id[,depth])` and `link` provide explicit timeline and authored edge inspection/creation; no new history or review-action tool.

### 2. One operation family, no weaker peer fallback

Add a namespace-scoped `Decision` request with tagged write/get/impact bodies and read projections; reuse `Remembered` and existing error kinds. Use typed, closed inputs shared by CLI and MCP. The new write carries one hashed file anchor, not an arbitrary caller-supplied memory. Advertise `agent_decisions` on v5 UDS. Gate the raw `Client::send_request` seam, including reconnect, not just typed wrappers. Decision support requires typed hashes; never strip them. Limit new operations to verified same-user local peers on the CLI/MCP paths, deny hook, unknown and HTTP including the generic tagged request route. Surface tags are self-reported provenance, not peer authentication (`docs/THREAT_MODEL.md`). A same-user process already has other administrative paths; no stronger security claim.

Retain the `ClientProxy` send/receive distinction (`crates/rusty-brain/src/mcp.rs:69–96,184–244`). Reconnect with the same materialized request; classify only the two reads as safe for automatic post-send retry. On ambiguous write outcome tell the caller to retry the same request with identical evidence. No automatic reissue with a fresh ID. Keep typed capability/size failures local without poisoning the stream. New variants require auditing exhaustive Rust matches even though older peers never receive them.

### 3. Make file evidence mandatory only on this path

Reuse `MemoryAnchor::parse_file_spec` and `rb-config` hashing primitives in the Rust CLI/MCP host, not in the store, the daemon or a new filesystem-aware MCP schema layer. Resolve the root from the client's actual working directory at startup (worktree root, otherwise cwd); bind it for the session, never from tool arguments or namespace text. Keep pure routing separate from file I/O. Do blocking work off the async executor. Reject absolute paths, parent traversal, symlink escapes and nonregular files. Read at most 5 MiB plus one byte from a safely confined opened file; do not rely on a check-then-reopen path or only on metadata size. Require SHA-256 and, for inclusive 1-based ranges, a valid range hash from the same bytes. Reject a missing range hash even if the file hash exists. Keep CLI/hook generic fail-open capture unchanged.

Only the normalized locator, line bounds and hashes cross the socket, never bytes or absolute root. Validate the required shape again at daemon admission. This is a recorded observation, not proof the file supports the decision. Retry from a changed file produces different arguments; a now-unreadable file fails locally. In that case inspect the key/history rather than silently issuing another write. A retry with the original valid payload still has normal receipt semantics.

### 4. Require a holder match inside the receipt transaction

Map to ordinary `architecture_decision`, claim as content, rationale as context, importance 5, ordinary confidence derivation. Reject unsupported fields rather than ignoring them. Preserve the write gate, embedding, channel provenance and agent-attested default; never fill unknown identity from cwd or let the caller claim curation, measurement or confirmation. This path never overrides curated records; existing deliberate human operations are separate.

Use a distinct canonical operation tag and every caller field except the ID itself in `RequestKey`, including normalized key, expected UUID (or creation), claim, rationale and normalized anchor with hashes. Do not change existing remember digests. A shared request ID with different intent fails even if the note would look identical. The 30-day namespace receipt, not the MCP call ID, defines replay. Reuse the early ledger check before composition and recheck under the serialized writer's immediate transaction before holder validation. Replay returns the original ID, not today's holder or an assertion that it still exists.

Pass strict intent explicitly through the engine and writer, not via memory type, tags, supplied key alone or MCP identity. Backends without the atomic primitive must refuse, not compose generic operations. Reuse the shared insert/transfer and ledger transaction with one additional strict precondition: resolve `(namespace, normalized key, archived_at IS NULL, superseded_by IS NULL)` under lock. Create requires no holder (`choice_key_conflict` with local ID otherwise). Replace requires the expected ID to equal that holder; otherwise `stale_plan` without probing a foreign ID. Reject protected state at commit, including raced curation, quarantine or exhausted confidence. A disputed but eligible decision remains explicitly replaceable; no automatic resolution or copied endorsement. The guard compares ownership at commit, not unrelated edits or a continuous ownership epoch.

Do not alter ordinary stale-fold success (`crates/rb-daemon/tests/daemon_e2e.rs:1975`, `store_handle.rs:4029`). A strict replacement must actually transfer the key and return the archive sequence or roll back. Existing writer publishes the committed creation/retirement once with their real positions. Do not publish, run link generation or grant access on rejection/replay. No new receipt or event schema.

### 5. Read the holder, history and impact for their distinct purposes

- **Current:** read the indexed holder, active contradictions, pending dependency status and latest recorded anchor drift together on one read-pool connection in a deferred transaction. No `get` access bump, ranking, embedding or best-effort false negatives. Return a scoped projection, not raw links. Show ID, normalized key, type, content, context, confidence, trust, curation, origin fields and session when known, anchors and observed warnings. Use the existing quarantine and recall-confidence predicates. A restricted slot remains occupied. Never imply unknown verification is current. An eligible disputed holder is visible with `contested=true` and explicit guidance to inspect history. Errors in required evidence fail the read. If detail exceeds the 1 MiB frame, return an explicit size error, not a partial claim.
- **History:** keep the existing per-UUID snapshot, predecessor/successor walk, active contradiction edges, direction and reasons, truncation and cycle flags. Include stored file/range hashes when hydrating target evidence instead of filling both with `None`. Do not resolve paths or upgrade `recorded_unverified`. Fetch A explicitly for its full rationale; B's history is not A's full content. Reaffirmation may have changed recorded hashes. A released/reclaimed key does not create a historical hop. Use `decision_get` again for ownership, not `HistoryEntry.current` alone.
- **Impact:** a filtered first page of `ReviewPlanned` could lose a dependency behind unrelated queue items or a member's first 20 events. Instead, reuse `store/review.rs` dependency predicates and reviewed sequence cutoff in a source-scoped projection over live links and purge markers. Scope both ends to the namespace (purge proof via the live dependent and its scoped marker). Return only dependent UUID, event kind, purge bit, sequence, timestamp and snooze status; never summaries. Deduplicate parallel edges, retain latest pending event per kind, group by dependent UUID. Order by UUID, exclusive `after`, default 50, valid 1–500, fetch one extra group and shrink whole groups to fit the wire. Continue after the last emitted ID only when more exist. Each page is a snapshot, not a multi-page lock; restart after concurrent edits. No source match gives an empty page, indistinguishable from foreign or absent. No review acknowledgements or batch actions.

### 6. Track only returned decisions

Extend the Claude result parser and OMP bridge together. Match the complete operation suffix including the underscore in `decision_get` across already supported server spellings, not a trailing `get` heuristic. Check wrapper errors and consistency of JSON views; accept only an available holder with matching normalized key and one valid `holder.id`. Ignore request IDs, quotes, conflict IDs, history, impact and receipts. OMP forwards a bounded successful response with empty tool input; neither hook stores its prose. Preserve ownership checks, 500-read/50-link limits, retry settlement and preexisting correction behavior. Summary links keep the UUID actually shown. Do not infer use from a shell command, replay or host silence.

## Risks / Trade-offs

- **Discoverability versus implicit permission:** agents must opt in and may need host approval. Document the CLI fallback; never suggest delete-and-recreate for a named correction. The existing full-toolset switch also advertises other tools; it is not a permission grant.
- **Scope versus freshness:** inspection is exact at a point, not a lease. Supply the expected ID; re-read on stale or contested state. A competing change after lookup must not silently create a new note.
- **Input sensitivity:** file hashes are not secrecy, authority or source validation. No file bytes, raw claim echoes in errors, or secret-bearing diagnostics. Explicit writes retain existing channel policy; do not promise automatic scrubbing of arbitrary authored text.
- **Read cost:** a page bound is not a bound on SQLite work. Check query plans with unrelated review pressure and high fanout; no unbounded client scan. If evidence demands schema changes, return to design review before implementing a migration.

## Migration Plan

Regenerate the contract snapshot through `rb-contract-guard` with additive wire intent, verify v5 interoperability, document downstream Rust enum match updates and restart the daemon and MCP server before enabling the tools. Test rollback to a previous v5 client: ordinary notes, anchors, receipts and supersession pointers remain readable without conversion. Disable the full toolset to withdraw new MCP operations; rolling back does not undo decisions already committed. Do not ship a permissive fallback for old peers.
