# Design

## Context

See proposal.md for motivation. The current state that shapes the approach:

- **Anchors** (`crates/rb-types/src/anchor.rs`, migration `009_memory_anchors.sql`): a memory has zero or more anchors of kind file (path, optional 1-based line range), commit or symbol. No content hash is stored.
- **Staleness** (`crates/rb-types/src/staleness.rs`, `crates/rb-engine/src/repo_state.rs`): a memory with a commit anchor is stale unless every commit anchor equals HEAD and the worktree is clean. The engine gets HEAD through a `RepoStateProvider` wired by the daemon over its own working directory; the engine itself is repo-agnostic.
- **Review queue** (`crates/rb-types/src/review.rs`, migration `010_review_state.sql`): reasons are contradiction, near-duplicate, low-confidence and stale-never-recalled. Actions are keep, merge, archive, demote and snooze. Items are keyed by reason plus sorted member ids.
- **Links** (`crates/rb-types/src/link_type.rs`): extends, contradicts, implements, references, supersedes, enforced by a SQL CHECK constraint. Graph proximity is one of the three recall channels.
- **Namespaces**: a connection is bound to one namespace at handshake, and a memory in another namespace is `NotFound` to that engine.
- **One user, one machine** (stated 2026-11-30): the daemon and every client are built from the same checkout. The design originally protected peers built before a change (optional fields gated by capability flags, opt-in review reasons). That protection has been removed; see D16.
- **Hooks** (`crates/rb-hooks/src/capture.rs`): `session_start`, `user_prompt_submit`, `post_tool_use` and `session_end` exist; per-session state lives in a local scratch file that is preserved when the SessionEnd write is degraded; the summary is already auto-anchored to touched files.

## Goals / Non-Goals

**Goals:**

- Each of the five capabilities can be built, shipped and reverted on its own.
- Reject incompatible peers at handshake (D16); no backfill of existing rows.
- The daemon stays unable to read project files; namespace isolation in the daemon is unchanged.
- Recall ranking on the golden and held-out eval sets does not move.

**Non-Goals:**

- Hashing or backfilling the file anchors of existing memories. A hash asserts "this memory was true of this content", which nobody verified for old rows.
- Exposing request ids, choice keys or anchor verification in the default MCP toolset. The token budget for the default tools stays as it is.
- Symbol-level or AST-level anchoring.
- Conflict listing across project namespaces or across users. That belongs to team mode.
- Tasks, steps or resumable work logs.

## Decisions

### D1. Clients hash and verify; the daemon only stores and compares

Hashes are computed in the hooks and CLI, which run in the project directory. Verification is a client pass that reads the namespace's hashed anchors, checks the working tree, and sends observations in one new additive request. The daemon persists the latest observation per anchor.

- **Why**: the daemon is one process serving several namespaces and cannot map a repo-relative path to a checkout. Its `RepoStateProvider` covers only its own working directory.
- **Alternative — extend `RepoStateProvider` to hash files**: rejected. It would make the daemon read project files and would only work for the one repo the daemon was started in.

### D2. SHA-256 of file bytes, not git blob ids

- **Why**: works for uncommitted and untracked files and outside git, and needs no `git` subprocess in the hook's time budget.
- **Alternative — git blob id**: cheaper when the index is warm, but wrong for a dirty worktree, which is the normal state at SessionEnd.
- Files over 5 MB are anchored unhashed.

### D3. Ranged anchors survive unrelated edits by a verbatim-text check

A ranged anchor stores the file hash and a hash of the range text. Verification reports `unchanged` if the file hash matches, or if the range text still appears verbatim anywhere in the file (the client holds the file, so it compares by hashing candidate windows of the same line count).

- **Why**: line numbers shift on almost every edit; a pure range hash would flag constantly, and a pure file hash would make the range pointless.
- **Alternative — store the range text**: rejected. It duplicates source into the memory store and widens the redaction surface.

### D4. Observations are trusted only at the state they were taken

Each observation carries the HEAD commit and worktree cleanliness at verification time. Recall uses observations only when they match the provider's current snapshot; otherwise it falls back to today's commit rule.

- **Why**: without this, an "unchanged" observation from yesterday would suppress a real staleness signal today.
- **Consequence**: when the daemon has no repo-state provider (engine-only callers, daemon started outside the repo), staleness behaves exactly as today. The review queue does not depend on the provider and works regardless.

### D5. Review queue priority

`anchor_changed` and `dependency_changed` are listed in every review request that does not name a policy.

- Queue priority: contradiction, anchor_changed, dependency_changed, near_duplicate, low_confidence, stale_never_recalled. The two evidence reasons point at something specific that changed, so they outrank heuristics.
- A request that names a policy does not list them: no policy acts on them, and they would take the queue slots the pass needs.
- Originally these reasons were opt-in on the wire to protect older clients. That flag was removed (D16).

### D6. Keep carries observations instead of a separate reaffirm action

`ReviewAction::Keep` gains an optional list of anchor observations. For `anchor_changed` items the daemon requires them and re-stamps the hashes in the same transaction as the review-state write.

- **Why**: one action name for "still true" across every reason, and the under-specified-frame safety default is preserved (a bare `keep` on a drift item is refused, not silently applied).
- **Alternative — new `Reaffirm` action**: rejected as a second way to say keep.

### D7. Dependency flags are computed, not stored, and do not cascade

The sweep derives `dependency_changed` items from links plus the oplog and feedback log: a dependent is listed when a dependency has a supersede, archive or `wrong`-feedback event newer than the dependent's `reviewed_at` for that dependency. `keep` writes that timestamp into `review_state`.

- **Why**: no new flag column to keep consistent, and the existing snooze and key machinery is reused.
- **No cascade**: agentic-graphrag propagates a flag to dependents of a flagged decision. Here a flag alone never propagates; only an actual supersede, archive or wrong mark does. Session summaries will have many `derived_from` links, and transitive flagging would flood the queue.

### D8. `derived_from` is a new link type, excluded from ranking

- **Why not reuse `references`**: `references` feeds graph proximity and is produced by the similarity linker. Read-set links are provenance, not topical relatedness, and one summary may link to 50 memories; letting them into the graph channel would boost summaries for any query that hits something they read.
- Requires a table-rebuild migration, because SQLite cannot alter a CHECK constraint.

### D9. Choice-key uniqueness is a partial unique index

A nullable `choice_key` column on `memories` with a unique index over `(namespace, choice_key)` restricted to active rows. A conflicting write fails inside the single writer and is mapped to `choice_key_conflict` with the holder's id.

- **Why**: the single writer already serializes writes, and the index makes the invariant hold for every path including restore and namespace rename.
- Supersede writes the replacement first today and archives the old row in a second transaction. With a key, both must happen in one transaction, or the replacement would collide with the still-active holder. This is the one place the existing supersede sequence changes.
- Namespace rename must fail closed if it would merge two holders of the same key.

### D10. Conflict listing is done by the client over two connections

The CLI opens one connection bound to the project namespace and one bound to global, lists keyed holders from each, and compares.

- **Why**: the daemon's isolation rule (a connection sees one namespace) stays intact, and no new cross-namespace read path is added.

### D11. Read set lives in session scratch; linking is best-effort after the summary write

`session_start` and `user_prompt_submit` append injected ids; `post_tool_use` appends ids parsed from rusty-brain tool results when the harness supplies them. `session_end` stores the summary, then issues link requests.

- **Why**: reuses the scratch lifecycle, including preservation on a degraded write.
- Harnesses that do not report tool results to hooks record injected ids only. That is acceptable: the read set is a lower bound.

### D12. Request-id ledger keyed by namespace and id

A ledger table maps `(namespace, request_id)` to the stored memory id and a SHA-256 digest of the canonicalized caller-supplied arguments. The ledger row is written in the same transaction as the memory. Rows older than 30 days are pruned by an existing maintenance job.

- **Why a digest**: detects reuse with different arguments without storing a second copy of the content.
- The SessionEnd id is derived from the harness session id, the capture kind and a per-session fold counter kept in the scratch file. The counter was added during implementation: a session can end, resume and end again, and without it the second, legitimately new summary would collide with the first id and be dropped as "already captured". The counter advances only when a fold is settled (stored, replayed, or rejected as reused), so retries of one fold still share an id.
- Review follow-ups (2026-11-29):
  - `request_id_reused` now carries the id of the memory the first request stored. The hook uses it to supersede a summary whose response was lost, instead of treating the changed retry as already captured: the earlier rule dropped whatever the session observed between the two attempts and left the next fold pointing at the wrong predecessor.
  - A fold is settled only if the scratch is still at the generation that was folded, so a late response cannot clear observations recorded after another hook run settled the same fold.
  - For hook writes with a request id, duplicate suppression and insertion of the final survivor's id into the ledger commit together. Concurrent replays cannot see a provisional id.
  - Lookup applies the 30-day cutoff itself, so an expired id is forgotten even when no prune has run.
- A write-path prune runs inside each keyed write as well as in the maintenance jobs, because every job is opt-in and the ledger must stay bounded without them.
- A changed retry supersedes the known predecessor under the next id. If that attempt also collides, keep the latest known predecessor and buffered observations for the next fold. After 24 hours of inactivity, prune payloads but retain fold generation and predecessor through the 30-day ledger window.

### D13. Verify at injection, sweep in the background

Two verification paths, decided 2026-11-28:

- **At injection**: `session_start` and `user_prompt_submit` already hold the memories they are about to inject, with their anchors. The hook hashes only those files, capped at 100 ms, labels staleness in the injected text itself, and sends the observations without awaiting the reply.
- **Background sweep**: `session_start` spawns a detached `rusty-brain anchors verify` for the namespace, longest-unverified anchors first (most recently recalled memories first among equals; the work list is paged, so its size is not capped), self-limited to 10 seconds and guarded by a per-namespace lock file.

- **Why**: an observation counts only at the commit it was taken on (D4), so a start-of-session sweep goes out of date at the next commit. Checking at the moment of use keeps the label right on what the agent reads; the sweep exists to feed the review queue for memories that are not being surfaced.
- **Alternatives — inline sweep with a 250 ms or 1–2 s budget**: rejected. The small budget covers too little on a large store, and the large one eats into the 5-second hook budget that the injection itself needs (`crates/rb-hooks/src/main.rs`).
- The 100 ms cap was confirmed by measurement on 2026-11-28 (`injection_verification_timing_on_this_repository` in `crates/rb-hooks/src/drift.rs`): 45 hashed anchors over the 45 largest Rust files in this repository (2.9 MB), including the git call for the worktree root, took 22.0 ms at the median and 22.5 ms at the 95th percentile, in both release and debug builds. That set is heavier than a real injection (at most 15 memories), so the cap stands with about four times headroom.
- Implementation notes (2026-11-28):
  - The injection check is all-or-nothing. If it does not finish inside the budget the hook keeps the daemon's verdicts and reports nothing, rather than applying a partial result.
  - Stable context entries carry no anchors, so at session start the hook fetches the hashed anchors of exactly the entries it is about to inject with one extra request (`HashedAnchors` restricted by memory id).
  - The observations sent from the injection path carry no HEAD and no clean-worktree claim. The hook does not read the repository state at the moment it compares the files, and the daemon's snapshot from the earlier context reply could describe a different checkout. They feed the review queue; the background pass supplies the state-bound observations that recall staleness may trust.
  - The background pass labels its observations with a repository state only when that state is the same before and after the scan.
  - An injected entry whose label the check changed is left out of the delivery ledger, because its fingerprint encodes the daemon's verdict, not the label the host saw.
  - The pass lock is an OS file lock held for the whole pass, so a crashed pass leaves nothing stale and two starters cannot both take over.
  - The search for a moved line range is bounded at 64 MiB of hashing per anchor. Past that the anchor is reported changed.
  - When every hashed anchor of an injected memory is read and unchanged, the hook removes a `[stale]` label the daemon's commit rule had set. A memory with an unreadable anchor keeps the daemon's verdict.
  - The hook launches the background pass only after reaching the daemon. The pass reserves time for comparisons and reports. If a page stalls, it discards that connection and reports the fetched prefix over a fresh connection bound to the same namespace.
  - The hard purge now deletes a memory's anchors and observations first. Before this change it deleted the memory row while anchor rows still referenced it.

### D14. Implementation notes for drift staleness and review (2026-11-29)

- Recall and `context` share one rule (`rb_types::staleness_reason`). The observations decide only when every hashed anchor of the memory has one taken at the current HEAD with a clean worktree, and the worktree is still clean now. Recall results carry the reason (`anchor_changed` or `repo_state_changed`) in an optional field.
- A review request that names a policy does not list drift items. A policy pass plans and applies over the queue it always did, so drift items cannot take its queue slots, and the preview and the apply pass still see the same items.
- A reaffirm (`keep` with observations) re-stamps a hash only for an anchor freshly observed `changed`. An anchor freshly observed `unchanged` (the file went back) keeps its hashes. Either way the stored observation becomes `unchanged`.
- `keep` also carries the repository state the files were read in (decided 2026-11-29), and the reaffirmed observation is stored at that state, so recall trusts the memory at once. Without it the anchor would wait for the next verification pass, at the back of the longest-unverified-first work list. The CLI sends a state only when it was the same before and after reading the files. A `keep` without a state claims none and the commit rule decides until the next pass.
- The reviewer and the replaced observations are recorded in the `review_resolve` audit row, written in the same transaction as the re-stamp.
- `keep` is refused with the new error kind `cannot_reaffirm`. The interactive CLI computes the fresh observations itself and stops earlier, with the same guidance, when a file is missing or unreadable.
- Review follow-ups (PR #119, 2026-11-30):
  - A repository state covers tracked files only: an untracked or ignored file can change while HEAD and the worktree status stay the same. The verification pass and the reaffirm therefore label an observation with a state only when git tracks its file (`git ls-files`); the rest are reported with no state and never decide recall staleness. A memory with such an anchor stays on the commit rule.
  - A reaffirm refuses an `unchanged` observation of a whole-file anchor whose hash is not the stored one. That observation was taken against an older baseline, and accepting it would clear drift nobody looked at. A ranged anchor can be unchanged at a different file hash, which only the client holding the file can tell, so it is accepted.
  - `keep --bump` on a drift item applies the bump after the reaffirm has committed. If the bump fails it is logged and left out of the reply; the keep is not reported as failed, because it happened and a retry would only get `stale_plan`.
  - `context` loads the observations before its closing repository read, so a HEAD that moves meanwhile triggers the existing retry.
- Found while verifying task 2.8: the session-start hook launched the background pass with the namespace in its stored form (`project:name`), which the CLI reads as a project literally named `project:name`, so the pass verified an empty namespace. The launcher now passes the bare project name and does nothing for a non-project namespace.
- Skipping the global namespace in the background pass is deliberate (decided 2026-11-29): outside a repository anchor paths are relative to the capture directory, the global namespace is shared by every such directory, and a pass from one would report the others' files as missing. What a fix needs is written up in `docs/follow-ups/2026-11-29-global-namespace-anchor-verification.md`.

### D15. Implementation notes for dependency review (2026-11-30)

- "Newer than the dependent's last review" is decided by oplog sequence number, not by time. Timestamps are whole seconds, and a review and an event one after the other often share a second. `review_state` gains a `reviewed_seq` column (migration 018) holding the oplog position of the last real resolution. A snooze does not set it, so a snoozed item comes back when the snooze ends.
- Events are read from the oplog rows the existing primitives already write: `supersede` and `archive` on the dependency (counted only while it is still archived, so a restored memory stops flagging), and `feedback` rows whose kind is `wrong`. Migration 018 adds an index on `memory_oplog(memory_id, seq)`; none existed.
- An event from before the link existed does not count. A memory that deliberately links to an already-retired memory was written knowing it. "Before" is decided by oplog position against the `link` row written with the edge, not by timestamps, which are whole seconds and often equal. An edge with no `link` row (copied onto a merged memory) falls back to comparing timestamps.
- Review follow-ups (PR #120, 2026-11-30):
  - A resolution acknowledges only the events it was shown. Each listed event carries its oplog position, the client sends the highest one back with the resolution (`Resolve.reviewed_seq`), and the daemon records that position instead of the end of the log. An event that arrives while the reviewer is deciding is therefore listed again, not cleared unseen. The daemon refuses a keep or demote of a dependency item that names no position, so no caller can acknowledge events without having listed them. `--since` selects which items are listed but never which of an item's events: every pending event of a listed item is shown, because one left out would be acknowledged unseen by the position of a newer one.
  - One item lists at most 20 dependency events, oldest first, and counts the rest. With the rule above, resolving the item acknowledges the 20 shown and the next 20 are listed. Without a bound, a queue of summaries that each read many memories would not fit in one reply.
  - The whole queue is read inside one read transaction, so a tier's count, ids and per-item detail agree. An item with no events is still left out of the listing as a second guard.
  - A review plan is fitted to one frame before it is sent. The summary carried with each dependency event is cut to 200 characters, and if the reply is still too large, whole items are dropped from the low-priority end and the plan is marked truncated. Items are never cut down, so what a reviewer resolves is exactly what was listed. The preview and the policy apply pass prepare the plan with the same function, so a pass acts only on the items its preview lists. Member summaries are cut to 400 characters; an item that still cannot be sent alone is an error naming it, never an empty plan.
  - A namespace rename forgets the reviewed position of every dependency item in the target namespace. A merge can bring in a dependency that was retired at a position below what its dependent was reviewed up to; the dependents are listed again with all their events. One case is left open: a reviewer who keeps an item from a listing taken BEFORE the merge still acknowledges up to that listing's position.
  - Not changed, by decision: the daemon does not check that a resolution's position is one its own listing showed (clients are local and trusted, and it keeps no record of issued plans), and a demote of a dependency item is still two writes (the confidence change, then the acknowledgement), as it is for every other review reason.
  - A recall result and the stable context entry for the same memory compute their fingerprint through one function that includes the dependency-review mark. Before, the entry's fingerprint included the mark and the consumers' recomputed one did not, so a marked entry was never recognised as already delivered.
- The dependency must be in the same namespace as the dependent, like both ends of a contradiction item. Links can cross namespaces, but a namespace's queue does not report on another namespace's memories.
- One review item per dependent, keyed `dependency_changed:<id>`, listing each affected dependency with its latest event of each kind.
- The recall marker is fetched after ranking and selection and applied to the finished result list, so it cannot move or remove a result. Recall fails open (unmarked) if it cannot be read; `context` fails closed like its other reads. A marked context entry gets its own fingerprint, so a consumer that already saw the unmarked entry sees the marked one as new; unmarked entries keep the fingerprint they had.
- The marker is still shown while the review item is snoozed: a snooze hides the item from the queue but resolves nothing.
- `derived_from` is excluded from ranking in one place, the store's graph walk, which never follows it in either position of a path. The model-backed linker also refuses the type; the similarity linker only ever creates `references`.
- `derived_from` is a new enum variant in replies, so a client built before it cannot decode a reply that carries one. No compatibility layer was added for that (decided 2026-11-30): there is one user on one machine and every client is built from the same checkout. After an upgrade, restart long-running clients (an MCP server left open in a session) along with the daemon.
- The MCP `link` tool's schema still lists the four original types, so the default tool definitions and their token count are unchanged. The tool accepts `derived_from` if given it.

### D16. No compatibility with older clients or daemons (2026-11-30)

There is one user on one machine, and the daemon and every client are built from the same checkout. Protection for a peer built before a change guarded against something that does not exist, so it was removed and will not be added for the remaining groups.

- Removed: the `request_ids` and `anchor_hashes` daemon capability flags and the client code that withheld request ids, anchor hashes and observation requests from a daemon without them; the `extended_reasons` flag on review requests; the `review_plan_extended` client call.
- Not built: a capability flag for choice keys (task 6.2) and the cross-version check (task 7.3, dropped).
- Kept: fields that are omitted from the wire when empty. They cost nothing and keep frames small.
- Kept: capability flags that predate this change (`anchors`, `human_curation`, `legacy_quarantine`). They were out of scope here.
- `CONTRACT_VERSION` was bumped to 4 for dependency review. The new link type and review reasons are enum variants an older peer cannot decode, so the change is recorded as breaking, and a client and daemon from different builds now fail at the handshake with a version message instead of failing later on a reply.
- Choice keys bump `CONTRACT_VERSION` to 5. A v4 daemon would ignore an unknown key and acknowledge an unkeyed write. Reject mismatched clients and daemons at handshake rather than adding a capability flag. Upgrade and restart both together.

### D17. Implementation notes for the session read set (2026-11-30)

- The read set is a field of the per-session scratch: memory id, channel (`injected` or `recalled`) and an order-of-surfacing counter. A memory is held once; surfacing it again refreshes its position, and a recalled memory stays recalled if it is later injected. It keeps the top 500 members by link priority: recalled before injected, then most recently surfaced.
- Injected ids are read from the text the hook actually delivers, not from what it fetched, because rendering is cut to a token budget.
- Looked-up ids come from the tool result the harness hands the post-tool-use hook. Harnesses differ in that shape, so the reader first unwraps what the harness added (a string of JSON, a list of text blocks, an MCP `content` wrapper, or the rendered text listing) and then reads the result itself: a record's own id, without descending into the record, into `links` or `anchors`, or into any string. A memory whose content quotes another memory's id or JSON is therefore one read. A failed call contributes nothing, and neither does a `get` that found nothing: the id that was asked for is not recorded.
- The archived-target rule for `derived_from` is enforced in the store, in the transaction that inserts the link; the engine's check is only the early error. An archive that lands between the two still refuses the edge.
- A session end keeps a read recorded after the fold took its snapshot (another hook process, no generation change): it was not linked, so it waits for the session's next fold. Files and commands observed in that window are dropped with the buffer, which is accepted. A session end with nothing to summarise settles the same way.
- Every scratch writer does its read-modify-write under one advisory file lock shared by the scratch directory, so overlapping hook processes cannot overwrite each other's updates. The lock is held only for local file I/O, never across a daemon call, and is best-effort: writers retry contention for 100 ms. If the session scratch changed during that interval, they retry for another 100 ms, up to 500 ms total. Without progress or at the cap they skip the update rather than write unlocked.
- Linking runs after the summary is stored and before the scratch is settled, from the same scratch snapshot that was folded. It is bounded at two seconds in total. A target the daemon refuses is skipped; a transport failure or timeout stops the run. Either way the fold is settled: the summary is stored, and a missing provenance link is not worth re-folding the session for.
- A replayed fold links again; existing links are refused as duplicates and skipped.
- The daemon refuses a `derived_from` link to an archived memory. Other link types to an archived memory are still accepted, as before. This is what makes "an archived member is skipped" true without the hook fetching each member first, and such a link could never lead to a review item anyway, because the retirement predates it.
- Recorded on 2026-11-30 (Claude Code 2.1.332): a hook receives an MCP tool result as one string holding the tool's JSON. The `recall` and `get` fixtures are those recordings with memory text and identifying paths replaced. Not recorded: a `context` result under the size limit. The one captured was 264,142 characters, and Claude Code handed the hook its over-limit error text instead of the result, so an oversized lookup result records no reads.

## Risks / Trade-offs

- **Review-queue volume from `anchor_changed`** → hashed anchors exist only on memories captured after this ships, and D3 suppresses unrelated edits. The CLI shows the reason by default, so measure items per week on the dogfood store after it ships and tighten D3 if the volume is high.
- **Hook latency from verification** → only injected memories are checked inline, under a 100 ms cap with fallback to the daemon's verdict; the full sweep is detached (D13).
- **Detached sweep outlives or piles up across sessions** → 10-second self-limit and a per-namespace lock file that a stale holder cannot keep past the limit.
- **A reaffirm can be rubber-stamped** → the reviewer identity and time are recorded, and the next change to the file flags the memory again.
- **Client-reported observations can be wrong or forged** → clients are local and already trusted to write memories; an observation can restrict trust (flag) or restore it only through an explicit keep, never raise a trust class.
- **`derived_from` links leak into ranking through an unfiltered graph query** → add a ranking-invariance test and run the golden and held-out replays as a gate.
- **Link-type migration rebuilds `memory_links`** → run inside one transaction with a row-count check; the migration is checksummed and CI rebuilds a fresh database from SQL.
- **Supersede becomes single-transaction for keyed memories** → keep the two-step path for unkeyed memories so existing behavior and its failure semantics are untouched.

## Migration Plan

1. Ship `idempotent-writes` (smallest, independent), then `anchor-drift`, then `dependency-review` with `derived_from`, then `session-read-set`, then `choice-keys`.
2. After each upgrade, restart the daemon and any long-running client (an MCP server left open in a session). A client built before a change may fail to decode replies that use a new enum variant.
3. There is no downgrade path and none is planned. New columns and tables are additive; the `derived_from` CHECK change means an older binary rejects those rows on read.
