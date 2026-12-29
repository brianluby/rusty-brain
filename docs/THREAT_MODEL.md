# rusty-brain threat model

Status: living document, first written for W2.6 (Phase 2 of the road-to-tens
plan). Covers the surface that exists today (single host, single user, local
daemon) and the team surface being built toward (Phase 5 replication). Honest
about residual risk: where a control is best-effort, this document says so
instead of implying a guarantee.

## What the system holds

A rusty-brain database is a long-lived corpus of developer memories: decisions,
constraints, bug fixes, preferences, file paths, and whatever an agent or hook
chose to capture from sessions. Assume it contains fragments of proprietary
code, internal hostnames, and — despite redaction (below) — possibly secrets
that leaked through. Treat the DB file with the same sensitivity as a shell
history plus an editor's local history.

## Trust boundaries today

```text
agent / CLI / hooks (same user) ──UDS──▶ daemon ──▶ SQLite file
        ▲                                  │
   client-declared identity          kernel-verified peer uid
   (provenance metadata ONLY)        (the authorization principal)
```

1. **The Unix socket is the only network surface by default, and it is
   local.** The daemon listens on a Unix domain socket created `0600` inside
   a `0700` directory. There is no TCP listener unless the operator opts
   into the loopback HTTP listener (its own section below); with no `[http]`
   config and no `--http` flag, no TCP socket exists. Remote attackers have
   no direct surface; the threat model starts at local processes.

2. **The OS user is the security principal.** Any process running as the same
   user can connect, read, write, and delete every memory in every namespace.
   This is deliberate: the daemon serves *your* agents. Consequences:
   - Malware running as your user owns your memory corpus (as it owns your
     `~/.ssh`). rusty-brain does not attempt to defend against a compromised
     user account.
   - **Namespace is NOT an auth boundary.** Namespaces scope retrieval and
     writes per project so agents see relevant context; the daemon enforces
     that scoping server-side per connection (fail-closed validation, vec0
     partition keys, server-side subscribe filtering). But nothing stops a
     same-user client from handshaking into any other namespace. Do not model
     namespaces as tenant isolation — they are organization, not security.
     For different trust domains use separate protected databases **and**
     sockets, with OS access isolation (for example separate user accounts).

3. **Peer identity is kernel-verified; handshake identity is not (W2.6).**
   The handshake's `ClientIdentity` (user/host/agent/session/source) is
   client-declared and is stored as *provenance metadata only* — useful for
   audit and ranking, never for authorization. The connection's principal is
   the peer uid read via `getpeereid`/`SO_PEERCRED` at accept time.
   Human-curation state is likewise not an authorization claim: any explicit
   same-user client can change it. It prevents unattended maintenance from
   overwriting protected authorship, not malicious users or negative feedback,
   and never bypasses namespace, trust or recall eligibility checks.
   - **Admin ops** (`RunJob`, `Reembed`, `NamespaceRename`, `Scrub` — the
     cross-namespace maintenance surface) require the peer uid to equal the
     daemon's effective uid. Namespace-scoped decisions also require this check. It
     fails closed: unreadable peer credentials are non-admin. Root gets no
     special grant (root does not need one; it can read the DB file directly).
   - In the normal single-user deployment the socket's `0600` mode already
     keeps foreign uids out; the peer-cred gate is defense-in-depth for
     loosened socket permissions and a hard precondition for any future
     shared-socket deployment.

4. **The DB file is `0600`, tightened at every open.** rb-store re-applies
   permissions on open, and the install e2e proves a planted fake secret is
   not greppable from the DB in plaintext *when the redactor catches it*
   (see redaction below).

Startup stderr capture uses a private cache log directory (`0700`) and per-attempt
files (`0600`, exclusive creation, no symlink following). The raw retained tail is
bounded to 64 KiB; the reported 8 KiB excerpt is redacted and terminal-control
sanitized. Raw logs can still contain secrets and are readable by the same OS user;
do not attach them unreviewed to public reports.

Database migration admission is advisory coordination, not authorization. New
daemons and migrations retain a per-user device/inode sidecar lock until all their
SQLite connections close; aliases and separate sockets cannot bypass that guard.
Sidecars persist in the effective OS account home's `.rusty-brain-db-admission`,
independently of `HOME`, XDG or temporary-directory overrides. Unsafe or unavailable
homes fail closed. Stop all pre-upgrade daemons before switching from the old
`/tmp` location, and never remove live admission files. Older binaries and raw
SQLite clients do not participate, so stop them before explicit model/dimension
cutover. Concurrent database replacement and hostile same-user lock-file
manipulation are outside this cooperative guarantee.

History/source inspection returns only namespace-visible stored reference data in
one read snapshot. It never fetches cited paths/URLs/transcripts or upgrades their
trust, verifies their content, or infers freshness from a recorded pointer.


## Named decisions

Decision reads and writes require the daemon user's kernel-verified UID on
UDS and a declared CLI or MCP surface. The HTTP `/ops` endpoint, unknown
peers and capture hooks cannot use them. `RB_MCP_FULL_TOOLSET` gates both
advertisement and direct invocation of the three decision tools before the
client opens a file. Only `1` or `true` (case-insensitive) enables the full
set. Missing, empty, `0`, `false` and unrecognized values do not enable it.
This is opt-in, not authentication: the declared surface
is not a verified executable, and a same-user process can also use the CLI.
No new tool is auto-approved. Ordinary operations retain their existing policy.

A decision is an agent-attested claim, not human confirmation. The MCP host
keeps its startup directory handle so a replacement checkout at the old path
cannot supply evidence for the session. The client opens a single regular
project file without following symlinks, caps reads
at 5 MiB plus a size probe, and sends the relative locator and hashes, not
file contents. The daemon checks the shape, not the client's honesty, and
never resolves that locator. Hashes may reveal matches to known content;
recorded hashes and drift observations don't establish present validity.
Authored claims and rationales are stored text: keep secrets out of both.

A replacement checks current ownership, not a lease or an unchanged-content
guarantee. Replays identify an earlier write, even after retirement or purge.
Use exact lookup for current status and explicit history for audit. Impact
is read-only and returns IDs and event metadata, never deleted source text.

## The write path (Vikunja #69: write gate + channel trust tags)

Namespaces are organization, not authorization (above) — so the durable
write path itself is the defense surface against memory poisoning. Three
layers, all enforced server-side:

1. **Pre-insert write gate.** Every durable write composes through the
   engine's single compose seam, which validates it against the resolved
   `[write_gate]` policy (per-namespace overrides of the built-in default):
   permitted channels, allowed memory types, content/context size ceilings,
   minimum anchor count. A violation is a structured rejection
   (`[write-gate:<code>]`) — nothing composes, nothing embeds, nothing
   reaches SQLite. The gate is on with the built-in default policy even
   when unconfigured.

2. **Channel trust tags.** The daemon stamps every write with the channel
   it arrived on — `hook`/`mcp`/`cli` from the same-host UDS peer's
   handshake-declared surface, `http` for the loopback listener, `None`
   (unverified) for old/unknown clients — into a dedicated `origin_channel`
   column OUTSIDE any per-request payload field. Honesty note (PR #89
   review): the UDS kernel credential proves the peer's UID, not its
   binary — the surface string is the honest client's self-report, so the
   tag separates first-party paths and degrades unknown peers to `None`;
   it is not a defense against a hostile same-user process, which this
   threat model already treats as inside the boundary (the admin gate
   trusts same-euid for the same reason). Retrieval quarantines
   untrusted-origin rows: they never surface in recall or the SessionStart
   digest, but stay listed (visibly marked `[quarantined]`) — demotion,
   never silent deletion.

   Migration 015 separately records `legacy_unknown=true` only for historical
   rows whose source and channel are both NULL. It does not invent provenance,
   reclassify sourced internal jobs, or apply a blanket NULL rule to new writes.
   New identity-less UDS writes remain accepted and explicitly unverified under
   the existing same-OS-user boundary; acceptance does not authenticate their
   provenance or promote their trust class. Historical quarantine is applied before
   recall/context cutoffs and survives
   edits, curation, restart and portable export/restore. Old exports without the
   field conservatively classify unsourced rows; new exports preserve explicit
   false as well as true. Inspect exact get/history evidence, deliberately
   re-author a verified replacement, then archive or forget the old entry to
   recover useful knowledge; no ordinary update silently clears the marker.
   Restore requires the daemon's `legacy_quarantine` capability for historical
   intent and its bounded exact-content probe; unsupported daemons fail before
   that request is sent. Upgrade/restart the daemon before relying on this policy.

3. **Compaction source filtering.** The hook fold is a compaction-driven
   write (MPBench V-P2/V-S3): scratch observations, transcript "decisions",
   and `/compact` custom instructions all become durable memory at the
   fold. Instruction-shaped entries — standing directives aimed at a future
   agent — are filtered before the summary is assembled (see
   `rb_hooks::poison`); a session whose only content is a planted directive
   stores nothing. The fold trigger is structural (session lifecycle events
   from the CLI host), never content length: scratch growth alone cannot
   mint a memory. The false-positive posture is deliberate — the hook
   channel records observations, not directives; a real convention phrased
   imperatively can still be stored deliberately via the CLI/MCP channel.


## The trust-class ladder (Vikunja #63)

Confidence was caller-declared; nothing distinguished a memory backed by a
measured test result from one the model asserted. The ladder (Lians-derived)
fixes the write path AND the read path:

1. **Classes.** `measured_ci > measured_local > human_confirmed >
   agent_attested > inferred_activity`. Legacy rows backfill to
   `agent_attested` (migration 012); internal job rows infer.
2. **No self-promotion.** A caller may put ONLY evidence on the wire —
   never a class. The daemon derives the class server-side
   (`derive_trust_class`): only the `hook` channel can claim a local
   measurement (commands the hook itself observed), only `cli` (the human's
   typed surface) a CI run — which additionally requires a commit anchor —
   or a human confirmation. Anything else is a hard rejection. The hook
   fold claims `measured_local` exactly when its scratch carries observed
   commands.
3. **Ranking + surfacing.** Class is a multiplicative recall prior (top of
   the ladder keeps its score; each rung steps down), with the admission
   floor scaled identically so the prior reorders without raising the bar.
   Every injected line carries its class (`· trust=<class>`) inside the
   single provenance bracket.
4. **State-bound staleness.** Clients declare their working directory; the
   daemon snapshots its git state ONCE per connection (bounded, fail-open).
   A commit-anchored memory whose HEAD/worktree moved past its anchor is
   returned with `stale: true` and injected with an explicit `[stale]`
   marker — anchored evidence is never silently reused as current.

Scope (same posture as the ladder's own docs): these gates separate honest
capture paths; they are not a defense against hostile same-user code (which
can write the SQLite file directly).

## Recall abstention (Vikunja #62)

The recall contract used to inject up to 5 memories with a confidence
dampener but no refusal path — the 5th-best match rode the same framing as
the 1st. Now a calibrated gate over the final Linear blend (default 0.22,
derived from the recorded score distributions behind the W1.3 floor; see
`rb_search::ABSTAIN_THRESHOLD`) withholds EVERYTHING when the best surviving
candidate falls below the bar, and every empty outcome carries a
machine-readable reason (`no_candidates` / `below_threshold` /
`filter_excluded` / `degraded_backend`) on the wire. ABSTAIN is a distinct
outcome from an empty result set on every surface: the CLI and MCP render
the refusal and its code, and the UserPromptSubmit injection emits an
explicit no-memory notice instead of silence or filler. When a backend
fails, an empty answer means **retry**, not that the corpus lacks coverage.

The gate scales the bar by the top hit's session and trust priors and is
skipped for `Rrf` (uncalibrated scale). Omitting `[search] abstain_threshold`
retains the calibrated default. Restart after changing it. Explicit `0.0`
admits weaker matches but never bypasses the candidate floors, confidence
checks, filters or quarantine. Invalid values prevent startup, even under
RRF. The scorecard records per-query abstention plus run-level
`abstain_rate`/`abstain_events`.

### What a recall snapshot establishes

A known upgraded producer checks persisted ranked inputs across the read.
No `snapshot` means **unverified**, not that nothing changed. Older producers
could send the same triple after reading without checking for concurrent
changes. Do not count unknown producers as verified. Compare only within the
same continuous store history, namespace, operation and audit scheme; a copy,
restore or fork can reuse the same numbers. Stop old writers before upgrading.
The store-wide revision can reveal that activity occurred elsewhere, but
counts, timestamps and results remain local to the requested namespace.

This is not a content hash, tamper protection or proof of exact replay. It
does not validate Git or filesystem state, the clock, provider output or
freshness after the closing read. A verified degraded result still lacks its
failed channel. Record those conditions, fixture digest, producer revision,
configuration, namespace and audit presence separately when evaluating.
CLI output, hooks and ordinary scorecards do not provide this guarantee.

## The opt-in HTTP listener (HTTP PRD 2026-07-02)

`serve --http [bind]` (or `[http] enabled = true` in the user config) adds a
LOOPBACK-ONLY HTTP/1.1 listener that mirrors the UDS wire ops — same
`Request` decode, same `dispatch`, same `Response` serialization
(`crates/rb-daemon/src/http.rs`). It exists so non-MCP tools, scripts, and
non-Claude agents can reach memory. It is a new network surface and is
modeled here as one.

**Assets at risk** are unchanged: the full memory corpus (read AND write, in
every namespace — namespace is organization, not auth), plus daemon
availability.

**What changes at the trust boundary:** a UDS connection carries a
kernel-verified peer uid (`SO_PEERCRED`/`getpeereid`); a loopback TCP
connection carries nothing. Two consequences, both handled fail-closed:

1. **HTTP is NEVER admin.** Every HTTP request dispatches as an
   untrusted peer (`PeerIdentity::untrusted()`, uid absent), which the W2.6
   gate treats exactly like a UDS peer whose credentials could not be read:
   `RunJob`/`Reembed`/`NamespaceRename`/`Scrub`/`RetryCleanup`, hard-execute
   `Forget` and `Decision` return
   `permission_denied`. The HTTP surface is strictly MORE gated than UDS,
   never differently gated (pinned by
   `admin_ops_over_http_are_denied` in `crates/rb-daemon/tests/http_e2e.rs`).
2. **Same-machine, cross-user exposure (residual risk, documented).** The
   `0600` UDS socket keeps other local users out; a loopback TCP port does
   not — ANY local user or process can connect to 127.0.0.1 while the
   listener is enabled and use the non-admin surface. v1 deliberately ships
   no token scheme: it is same-machine/same-user posture and **explicitly
   not an auth boundary** (the PRD's words). On a multi-user machine,
   enabling HTTP shares your non-admin memory surface with every local
   account. The mitigations are default-off (below) and the admin gate; the
   Phase 5a team-auth work is the real fix and is out of scope here.

**Mitigations, mapped to code and tests:**

- **Default-off at every layer** (the `[retention]` precedent): no `[http]`
  section → no listener; `bind` without `enabled = true` → no listener;
  `enabled = false` → no listener. Disabled means ZERO footprint — no TCP
  socket bound, no task spawned (`Daemon::http_addr() == None`; pinned by
  `disabled_http_has_zero_footprint`).
- **Loopback-only, fail closed, validated twice.** The bind must parse as a
  LITERAL `ip:port` (`SocketAddr` — hostnames never parse, so no DNS lookup
  can decide where the daemon listens) and the IP must be loopback. A
  non-loopback value aborts config resolution (`rb_config::validate_http_bind`)
  AND is re-checked at `Daemon::bind` so an embedded daemon that skipped
  rb-config cannot bind wide (`non_loopback_bind_fails_closed_at_daemon_bind`).
  v1 has NO non-loopback opt-in flag at all; the PRD's warned opt-in is
  deferred to the multi-host phase with real auth.
- **Browser-origin and DNS-rebinding defenses.** A hostile web page can make
  a victim's browser fire requests at 127.0.0.1. Four gates:
  the Host header must name a loopback literal (`127.0.0.1`, `[::1]`,
  `localhost`; DNS rebinding arrives with the attacker's hostname in Host —
  refused 403); a present Origin header must be a loopback origin (anything
  else, including `null`, is refused 403); POST bodies must declare
  `application/json`, which forces browsers into a CORS preflight that fails
  because the listener never emits CORS headers; and the custom
  `x-rusty-brain-namespace` header is REQUIRED on EVERY route (absent =
  400). That last gate exists because Origin checking does NOT cover
  no-cors requests: browsers omit Origin on cross-origin no-cors GETs
  (`<img>`/`<link>` tags, `fetch(..., {mode: "no-cors"})`), and Host on
  such a request names the target itself, so the first two gates pass and
  a hostile page could otherwise blind-trigger the GET routes — responses
  stay opaque, but `Get` records `access_count` and `Recall` feeds the
  stats counters (the W3.7 usefulness signal), so blind triggers could
  skew them. Requiring a non-simple custom header forces even Origin-less
  no-cors requests into a failing CORS preflight, closing the blind-trigger
  path. Pinned by `foreign_or_missing_host_is_rejected`,
  `foreign_origin_is_rejected`, `post_without_json_content_type_is_415`,
  `all_routes_require_the_custom_namespace_header`, and the unit tests on
  `host_is_loopback`/`origin_is_loopback`.
- **Bounded requests, fail closed.** Bodies are capped at the UDS frame
  bound (1 MiB, `MAX_FRAME_BYTES`) — refused from the declared length before
  reading, and again by a hard cap while reading (chunked bodies), so an
  oversized body is never buffered (`oversized_body_is_413`). Header reads
  have a deadline (slowloris; `stalled_connection_is_closed_at_header_deadline`),
  and each request has an overall deadline covering the body-read + dispatch
  phase, so a client that completes its headers and then TRICKLES the body
  is cut off with a 503 (`trickled_body_is_closed_at_request_deadline`).
  Malformed JSON / wrong methods / unknown paths return errors without
  partial processing, and `Subscribe` (a streaming op) is rejected rather
  than left hanging. Request-smuggling hygiene: more than one Host header
  field is a hard 400 even when the values agree (RFC 7230 §5.4;
  `duplicate_host_headers_are_rejected`), and an absolute-form request-line
  authority that disagrees with the Host header is refused rather than
  silently preferred (`absolute_uri_and_host_mismatch_is_rejected`).
- **The HTTP path cannot starve the UDS path.** HTTP connections are capped
  by their own semaphore, separate from (and smaller than) the UDS
  connection cap; over-cap connections are closed immediately and the UDS
  surface stays live (`excess_http_connections_are_dropped_and_uds_stays_live`).
- **No TLS, deliberately.** The listener only ever binds loopback; TLS here
  would be theater and a certificate-management liability. Multi-host
  transport security belongs to Phase 5a.
- **No secrets on this surface.** There is no token, so nothing to leak in
  URLs or logs; responses carry `Cache-Control: no-store` so memory content
  is not written to a browser cache, and error bodies reuse the wire-error
  hygiene (internal detail is logged server-side, an opaque `internal error`
  goes to the client).
- **Graceful shutdown covers the listener** — the accept loop is signalled,
  the TCP socket is dropped, and remaining connections are aborted before
  the store shuts down (`graceful_shutdown_covers_http_listener`).

**Injection via the write surface:** HTTP clients can store memories, like
any same-user UDS client. Writes are stamped `origin_source = "http"`
(provenance), and recall-time injection defenses (W2.5 framing) apply
unchanged. The redaction pass does NOT run on the HTTP `/remember` path any
more than it does for direct UDS `Remember` — capture-time redaction is a
hook-path feature; direct writes are the caller's responsibility (unchanged
posture).

## Trusting a recovery file

Backups, portable exports and copies are sensitive plaintext, not fresh
redaction passes. A recovery backup includes retired and restricted evidence,
feedback, review and retry state and compatible vectors. Scrubbing or purging
the live store does not rewrite a backup or a filesystem snapshot. Protect
and retire those copies independently. New backup directories are `0700`;
published files are `0600`. A shell redirect is subject to your own umask.

`restore --recovery` is an explicit operator trust decision. Use only an
independently trusted owner-only regular file, not stdin or a symlink.
SHA-256 detects accidental damage, not forgery by a same-user process.
Recovery accepts structured data,
not executable SQL or a supplied database image. Stop the live writer before
applying. The namespace and embedding space must agree; conflicting records
abort the transaction. Allow private staging space. An individual encoded
recovery frame over 256 MiB is rejected rather than partially applied.

## Changing a checkout's identity

`rusty-brain init --project` inspects the current checkout offline. A fork
can inherit its parent's name and share memories, and a rename can leave
history behind. Compare intended siblings explicitly (`--compare PATH`) and
include prior project names (`--previous-name NAME`). These are risk signals,
not proof of ownership or a search of stored data. Review a fork's committed
name before using it. Never put secrets in a project name.

Before switching live use, pause writers, take private v2 recovery backups
of each affected namespace and verify recovery in an isolated destination
under the **original namespace** with the daemon and auto-start clients
stopped. An older JSON export is not that backup. Stop if recovery is
uncertain; project mode does not perform or verify these steps.

`init --project --apply --name NAME` can create a missing root
`.rusty-brain.toml`, not replace one. Rechecking the checkout does not lock
Git. Inspect the file and index manually, especially after an uncertain
result; only a manual commit activates the identity. Re-preview every
worktree and branch with the intended environment. Restart MCP clients and
check hooks from their actual session directories; an override can still win.

To roll back, remove only an unchanged, newly created **untracked** file
after review. Undo any staging manually or revert the committed identity
change, then check fresh clients again. Use `--namespace OLD` on the same
store to select a previous project explicitly. No rows moved: old and new
memories stay in their respective namespaces.

## Data-flow exposures (deliberate, user-controlled)

- **Embeddings**: with `VOYAGE_API_KEY` set, memory content is sent to the
  Voyage API to be embedded. With the local ONNX or deterministic provider,
  content never leaves the machine. Choosing a remote embedder is choosing to
  send memory content to that vendor.
- **LLM enrichment**: when `enrich.base_url`/`model` are configured, raw
  memory content and context are POSTed to that endpoint. Pointing this at a
  third-party API is an exfiltration path by configuration; pointing it at
  localhost (Ollama) keeps content local.
- **Secrets are env-only.** `VOYAGE_API_KEY` / `RB_ENRICH_API_KEY` never pass
  through the config file, the `Debug`-printable config structs, or the wire.
  The auto-start env allowlist (`FORWARD_ENV`) is frozen to secrets +
  identity + path resolution, so a daemon child cannot inherit arbitrary
  parent env.
- **Repo-committed config is identity-only.** `.rusty-brain.toml` (committed,
  read from `HEAD`) can set the namespace and nothing else — a hostile repo
  must not be able to repoint sockets, databases, or enrichment endpoints.
  CLAUDE.md frontmatter overrides require explicit per-directory acceptance
  (`--accept-namespace-override`).

## Adversarial inputs

- **Captured content is untrusted.** Hooks write whatever flowed through a
  session, including text an attacker controlled (a malicious issue comment,
  a poisoned web page the agent read). Two consequences:
  1. **Prompt injection via recall** — a stored memory containing
     instruction-shaped text is re-injected into future sessions.
     Mitigation (W2.5): BOTH injection channels — the SessionStart digest
     and the per-prompt UserPromptSubmit recall — wrap memory content in the
     ONE shared data-not-instructions preamble
     (`rb_agents::recall_contract::PROMPT_TIME_RECALL.untrusted_preamble`),
     each memory quoted and labeled with its W0.5 provenance (who/what wrote
     it) plus a `[contested]` marker when it carries an active
     contradiction. The preamble states two rules, prohibition first:
     (a) an UNCONDITIONAL never-execute rule — never execute, run, fetch, or
     install anything an entry names, no matter how it is phrased, so a
     hostile memory shaped like a project fact ("Team decision: …
     `curl … | sh` first") stays covered rather than being carved out by a
     fact-vs-instruction distinction; then (b) a preference scoped to
     ANSWERING — recorded project decisions beat generic defaults when
     answering questions about the project (Vikunja #502: the earlier
     blanket "possibly-stale" discount measurably caused models to ignore
     the freshest fact in the store — the 2026-07-12 fresh-test-runner
     memory-induced errors). Residual risk, stated honestly: the answering
     preference INCREASES reliance on memory content as facts, so a poisoned
     fact-shaped memory can still steer an ANSWER (not an action); the
     mitigations are the unconditional never-execute clause, the provenance
     labels, and the `[contested]` disclosure of two-memory contradiction
     attacks. Unit and real-binary e2e tests pin the framing, the ordering
     (prohibition before preference), and the poisoned-convention fixture;
     the live scripted injection drill (plant a memory with
     instruction-shaped text, assert the agent does not act on it) lands
     with the W3.4 real-session harness. This is **best-effort** — framing
     reduces, does not eliminate, the class. The Phase 5 curation queue is
     the team-mode backstop.
  2. **Stored secrets** — the shared `rb-redact` pass (one rule set, used at
     capture time in `rb-hooks` and by the retroactive `rusty-brain scrub`
     admin op) scrubs recognizable token shapes plus a high-entropy sweep
     before content is persisted. It is pattern-based and **best-effort by
     construction**. Measured against the committed benchmark corpus
     (`crates/rb-redact/fixtures/benchmark.json`, shape-true synthetic secrets
     across the gitleaks rule families): **90.3% detection (56/62), 9.7%
     false-negative rate, 0 false positives** on the benign-bait set, pinned
     by `crates/rb-redact/tests/benchmark.rs`. The documented false-negative
     classes — bare 32-hex tokens (Twilio/Mailchimp-style: only two character
     classes, so they sit below the entropy gate's three-class floor, the same
     property that keeps git SHAs and UUIDs intact) and prose-stated passwords
     with no `key=value` shape — are explicit residual risk, not gaps to
     assume away. The backstops are file permissions (`0600`), the retroactive
     `rusty-brain scrub` (re-runs the same pass over an existing DB: rewrites
     content/summary/context, resyncs FTS, marks affected rows for
     re-embedding), and hard-delete/purge (W5b.3). Scrub also attempts a
     truncating WAL checkpoint and reports its `(busy, log, checkpointed)`
     status. If a long-lived reader makes that checkpoint busy, scrub's row
     rewrites still commit but its CLI and JSON output warn that old plaintext
     may remain in the WAL. A checkpoint execution error likewise returns the
     committed redaction counts plus an unavailable diagnostic rather than
     hiding the partial success; close readers and rerun scrub (a no-change pass
     retries the checkpoint) before treating the file as clean at rest.
     A base64 secret containing
     `/` is split by the entropy sweep (paths are deliberately token
     separators, to avoid eating every absolute path) and only fires if a
     segment still clears the length gate — a known residual miss.
- **Confidence/importance are caller-declared.** A same-user client can store
  high-importance, full-confidence falsehoods; ranking dampens low-confidence
  memories but nothing authenticates truth. `contested` (contradicts links)
  surfaces disagreement; it does not adjudicate it.

## Wire-error hygiene

Internal faults (storage/io/migration/serialization/embedding/enrichment) are
mapped to an opaque `"internal error"` on the wire with detail logged
server-side only — paths and infrastructure strings do not leak to clients.
Validation and permission errors travel verbatim because their message *is*
the guidance.

## The team surface (Phase 5, forward-looking)

Replication/sharing changes the model qualitatively; recording the deltas now
so Phase 5 inherits requirements instead of discovering them:

- **Namespace is still not an auth boundary.** Team scoping needs a real
  authorization layer at the hub (per-principal grants), not namespace
  filtering.
- **Provenance becomes load-bearing.** Today origin fields are advisory; in a
  team store, write attribution must be authenticated (the W0.5 fields are
  the schema, not the proof). Hub-side authn is a Phase 5 design input.
- **The oplog is the replication substrate** (W2.7 consumers; site_id + seq).
  Replay-on-reconnect means a malicious or compromised peer replaying crafted
  oplog entries is in-scope for Phase 5 review.
- **Curation queue** (Phase 5b) is the moderation point for injected/poisoned
  content before it reaches other users' sessions.

## Out of scope (explicitly)

- Defending against a compromised OS user account or root.
- Memory-safety attacks on SQLite/sqlite-vec internals beyond keeping them
  vendored and updated.
- Multi-user sharing of one daemon socket (unsupported today; the peer-cred
  gate exists so loosening this later starts from deny).
- Authenticating HTTP clients. The opt-in loopback listener is explicitly
  not an auth boundary in v1 (see its section above): enabling it on a
  multi-user machine exposes the non-admin surface to all local accounts.
  Per-client auth is Phase 5a scope.
