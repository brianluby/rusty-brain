# Changelog

All notable changes to rusty-brain are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Changed — Rust callers of verification and idempotent writes

- `anchors::verify_namespace` and `verify_namespace_paged` now take ownership
  of the client. Pass the socket path instead of its parent, and the same
  `Namespace` used for the handshake instead of a string. A timed-out page
  can leave an unread reply, so the verifier reconnects before reporting.
- `SqliteStore::insert_memory_keyed` now commits hook deduplication with the
  request ledger. Remove post-write `repoint_request` calls. Handle
  `KeyedWrite::Collapsed(id)` as a first write returning the protected survivor,
  not a replay. The optional change receipt is now `(created, superseded,
  collapses)`; publish the additional retirements in order. The daemon wire
  format and database schema are unchanged.

### Added — LongMemEval oracle turn-level comparison with mind (kanban 103)

- Report only: `docs/eval/2026-10-18-mind-longmemeval-comparison.md` compares
  rusty-brain with the mind project under mind's own setup (the LongMemEval
  oracle at turn level; evidence@1, evidence@5 and answer-string@5). The
  harness and the BM25 replica are not kept in the tree; they are in history
  at `b160870`.
- On mind's 50 questions, rusty-brain native scores 0.64 / 0.92 / 0.58,
  matching or beating both published mind variants and tying mind's own BM25.
  On all 470, native ties BM25 at rank 1 and beats it on evidence in the top 5
  (0.928 vs 0.881, paired p = 0.004).

### Added — Point-in-time recall assessment (kanban 88)

- Assess whether history and supersession data can answer what was known or
  valid at an earlier time. All timestamps are recording time. Because
  `archived_at` is write-once, the active set *as recorded* at any instant is
  derivable, but no command exposes it: `--until` filters only on
  `created_at`, and `history` shows no end time. Validity or event time is not
  stored at all.
- Recommendation: implement a small read-only `as_of` view (`archived_at` in
  history, and an `as_of` list filter labeled `temporal_basis: recorded`).
  Defer validity time until a real failure is observed. See
  `docs/eval/2026-10-18-point-in-time-recall-assessment.md`.

### Fixed — Batched store reads past the SQLite parameter limit (kanban 101)

- `get_many` and `record_accesses` bound one SQL parameter per id, so more
  than about 32,765 ids failed. Both now chunk their IN-lists; the access bump
  stays one transaction.
- `get_many`, `list_filtered` and `memories_for_reembed` load links and
  anchors with batched queries instead of two per row (the N+1 `TODO(P1)`),
  with identical ordering. Each multi-query read runs in one read snapshot,
  so a concurrent write can never yield a note that mixes two states.

### Added — Implementer/reviewer pair experiment (kanban 83)

- Run three budget-capped `claude -p` implementations, each reviewed once by
  `codex exec` from the diff alone, gated by tests plus a hidden acceptance
  test. Claude spent $3.45 of a $20 cap.
- Decision: do not graduate. The reviewer found genuine defects the tests
  missed in two of three runs (a read-snapshot split and a symlink-swap
  race), short of the preregistered three of three. The wrapper stays in
  `scripts/experiments/plan-c/`; results are in
  `docs/eval/2026-10-17-plan-c-pair-results.md`.

### Added — Coverage baseline (kanban 82)

- Record per-crate `cargo llvm-cov` coverage at `cfc9b23`: 93.2% of lines
  workspace-wide, lowest `rusty-brain` at 84.9%. Decision: no CI coverage gate,
  report-only or blocking; coverage stays an on-demand reference before large
  refactors. See `docs/eval/2026-10-18-coverage-baseline.md`.

### Fixed — Pinned local embedding model (kanban 100)

- The local provider now loads `Qdrant/all-MiniLM-L6-v2-onnx` at a pinned
  revision (`5f1b8cd`) and checks the SHA-256 of every file, failing closed on
  a mismatch. On 2026-09-27 upstream lowered `model_max_length` from 512 to
  256 without changing the weights, and fastembed silently clamps to it, so
  fresh installs had quietly switched to 256 tokens.
- A token limit above the tokenizer's cap is now an error, not a silent
  clamp. Benchmark metadata records the pinned revision, file hashes, and the
  requested and effective token limits (read back from the loaded tokenizer).
  The daemon logs the revision and limit at startup.
- The default stays 512 tokens, the documented setting behind every committed
  baseline. With the pin, LoCoMo reproduces the frozen September runs exactly;
  the committed replay fixture is byte-identical at 512 and at 256.
- Local stores first filled between 2026-09-27 and this change may hold rows
  over 256 tokens embedded from their first 256 tokens. The weights are the
  same, so those vectors stay comparable; the model id is deliberately
  unchanged, so they are not re-embedded automatically.

### Added — External benchmark diagnostic replay (kanban 60)

- Execute the full all-four per-question diagnostic matrix (12 runs) on clean
  `a1ec930`: every record now has a failure class, numeric per-channel scores
  and logical DB bytes. Summary, hashes and audit counts are in
  `docs/eval/artifacts/2026-10-17-external-bench-diagnostic-replay.json`; the
  frozen September headline is unchanged.
- Finding: the current model snapshot caps embedding input at 256 tokens even
  when 512 is requested, so September's 512-token columns cannot be
  reproduced (LoCoMo native 0.917 → 0.900). Pinning and effective-length
  recording are tracked in kanban 100.

### Added — Bounded diversity-selection experiment (kanban 86)

- Add an eval-only MMR arm that reselects Linear's own top-10 candidates over
  stored composite document vectors, plus silent-loss counts for dropped
  relevant rows and split contradiction pairs. Preregistered before measuring.
- Decision: defer. On the held-out set MMR gave no duplicate-coverage gain and
  lowered NDCG@5 by 0.015; production ranking is unchanged. See
  `docs/eval/2026-10-17-diversity-selection-results.md`.

### Added — Provenance and verification closeout (kanban 55, 58, 59, 60, 93)

- Classify historical NULL-source/NULL-channel rows once in migration 015 as
  `legacy_unknown`, without inventing provenance or changing new identity-less
  write compatibility. Preserve job-source behavior, audit visibility and
  explicit false/true portable classification; edits and curation cannot silently
  promote historical unknowns into recall/context.
- Deduplicate historical restore through a capability-gated, namespace-scoped
  exact-content lookup with a boolean response. Avoid ordinary list cutoffs and
  oversized corpus transfers; show historical quarantine in human history.
- Add normalized numeric channel diagnostics, logical SQLite allocation and
  deterministic outcome classes to external benchmark audits. Keep new diagnostic
  runs distinct from the frozen September quality results; historical missing
  measurements are not reconstructed from current hardware or invented.
- Add a nonpublishing manual Release matrix. ARM macOS, Intel macOS and Linux
  packaged build/attestation/checksum/smoke jobs passed in run `38924475235`;
  tag publication still requires version/changelog/main-ancestry preflight.
- Reconcile delivered PRD statuses and use runtime MCP contract checks plus manual
  overview review instead of brittle documentation-wording assertions.
- Prepare a two-repository, six-balanced-pairs-per-repository pilot candidate for
  2026-10-19 through 2026-11-02. Replacement resource admission executes actual
  fault regressions rather than accepting caller-authored pass claims; scenario
  IDs, snapshot hashes and half-open completion windows are validated. Planning
  is not resource admission or observed pilot value.

### Fixed — Local real-host verification provider

- Seed trust only for the disposable Claude project and support the requested
  `deepseek-v4.1-flash` route through the existing LiteLLM transports. Disable
  whole-response cache reuse per request and replay real DeepSeek reasoning
  content for tool continuation; do not substitute a model or weaken the gates.
- Keep credentials local. Manual workflow runs do not mutate alert issues by
  default; scheduled jobs require separately provisioned LiteLLM credentials.
  Catalog-priced usage estimates are not authoritative provider bills.
- Distinguish a cold OMP persisted-session resume from a fresh startup using
  retained branch entries. Actual authenticated DeepSeek startup/prompt/detail/
  supersession/resume verification caught and fixed duplicate stable injection;
  real hook regression coverage preserves dynamic recall on resumed sessions.

### Changed — Compact context navigation (kanban 96)

- Replace activity-heavy context digests with bounded current decisions,
  constraints and preferences, selected for recall eligibility before the
  candidate cutoff. Keep full UUID handles, qualified source labels and lazy
  exact `get`/`history` detail instead of eagerly transporting full note bodies.
- Share stable/dynamic rendering and the 600-token preparation budget across
  supported native hooks and MCP context text. Suppress unchanged prepared
  stable previews; retain independent query evidence and explicit abstention.
  Disclose changed or unavailable current state without claiming that prior
  host text can be revoked or that prepared output was acknowledged.
- **Breaking:** context wire contract is version 3. Upgrade matched CLI, daemon,
  hook and MCP binaries, restart the daemon and reinstall the OMP extension.
  The former context tuple and OMP prompt envelope have no compatibility shim.

### Added — Qualified procedures and artifact checks (kanban 89, 58)

- Document explicit `bug_fix`/`code_pattern` capture with outcome, trigger,
  observed steps, caveats, verification and source fields. Keep verified
  fixture outcomes, failed attempts and untested proposals distinct; recalled
  procedures remain unverified-source advice, never execution authority.
- Add a native, real-binary packaged-artifact regression harness covering
  relative/absolute paths, spaces, unreadable input, bad checksums, source
  replacement after verification, failure cleanup and GNU `stat` on macOS.
  This local ARM macOS proof does not replace the release matrix.

### Fixed — Context and release adversarial review

- Bridge actual daemon/evaluation stores to corpus snapshots. Poison cancelled
  or malformed framed-client exchanges rather than reuse a misaligned stream.
- Persist native preparation state only after final message assembly, retry
  failed OMP startup preparation and warn after a resumed ledger expires.
  Corrections do not mark unseen replacement previews as already prepared.
- Budget MCP context corrections with their previews and render overlapping
  stable/query evidence once without losing its current safety labels.
- Resolve local artifact paths before entering the sandbox; use native Darwin
  permission inspection, extract the exact checksum-verified private copy and
  terminate an owned fixture daemon even when verification fails early.
- Refresh MCP context only after a recalled result, never after a transport error
  or daemon rejection. Preserve rejected-recall JSON errors unchanged; transport
  failures qualify prior prepared context as unavailable until recovery.
- Use explicitly framed SHA-256 evidence fingerprints rather than Rust's
  release-dependent default hasher. Existing preparation keys may cause one
  conservative correction after upgrade; the 64-bit key is not authentication.
- Include repository-state resolvability in commit-bound context fingerprints.
  Losing or recovering Git evidence now corrects prior native/MCP preparation;
  unknown currentness is not mislabeled stale and unbound entries are unchanged.
- Isolate scorecard startup and first-prompt probes, count only dynamic recall as
  query evidence, and retain empty-recall abstention reasons during history capture.
  These disposable hook probes do not establish host or provider delivery.
- Exercise long-path capture through compact UUID handles and exact source
  drilldown instead of requiring source basenames inside truncated previews.
- Bound the post-shutdown admission test's wait for asynchronous fixture teardown;
  keep all live-daemon rejection and old-provider data-preservation assertions.

### Added — Trusted-memory tranche (kanban 78, 79, 94, 95)

- Accept deliberate embedding-model and dimension changes atomically, rebuilding
  only the derived vector index while preserving authored rows, anchors, links,
  history and site identity. Preserve partial re-embedding progress on retry and
  exclude archived rows; skipped work remains pending until a scan returns zero.
- Coordinate serving and offline migration by database inode across socket paths
  and aliases, retaining admission through writer/read-pool shutdown. Use private
  sidecars rather than SQLite-file flocking, which conflicts with macOS WAL locks.
  Legacy binaries and unmanaged SQLite clients must still be stopped explicitly.
- Surface real daemon startup causes in CLI/MCP errors under one bounded
  socket/handshake deadline (five seconds normally, 120 for resolved local models),
  with child status and a redacted bounded stderr tail.
  Capture private bounded per-attempt logs without blocking on inherited stderr
  pipes or terminating a healthy detached daemon when its launcher exits.
- Extend bounded CLI/MCP history with the target's full stored claim, context,
  source anchors and provenance under one consistent, counter-free read snapshot.
  Recorded source references remain unverified; no content is fetched.
- Persist default-false human-curation protection across CLI/MCP metadata edits,
  JSON export/restore and daemon restarts. Guard unattended collapse, policy review,
  retention and importance/confidence maintenance transactionally without turning
  protection into trust, authorization or a recall eligibility/ranking bypass.
  Keep explicit overrides, negative feedback, scrubbing and re-embedding available.
- Carry actual duplicate-survivor/archive receipts through events, hook suppression
  and remaining consolidation work when curation changes after candidate planning.
- Preserve new lifecycle summaries when their supersession target is already
  resolved, without rewriting established lineage or publishing a false archive;
  curation refusals still roll back the entire replacement transaction.

### Fixed — Trusted-memory adversarial review

- Redact complete retained startup records before selecting the displayed tail;
  omit capture-ring fragments and incomplete live records instead of exposing
  credential values after their identifying prefixes or closing quotes are lost.
- Protect active startup logs with process-held file locks until readiness or
  failure diagnostics are consumed. Retain up to eight completed logs separately
  from active attempts; reclaim abandoned publication files without following links.
- Route hook correction retirement through namespace-scoped transactional curation
  checks. Refused facts remain unretired in the capture ledger; deliberate user
  deletion still overrides protection.
- Preserve new lifecycle summaries after their previous summary was hard-purged,
  advancing session scratch without a false archive event. Existing foreign-
  namespace and curated-target refusals remain atomic.
- Escape terminal controls in human history claims, context, provenance, anchors
  and related timeline text while leaving JSON evidence unchanged.
- Enforce the history response's encoded 1 MiB wire budget, omitting optional
  linked/chain rows with an explicit truncation marker. Oversized target detail
  returns an actionable error without truncating qualifications or closing the
  connection.

### Fixed — PR #99 review remediations

- Move database-inode admission to a persistent, validated OS-account-home
  directory so temporary cleanup and environment overrides cannot split live
  locks. Fail closed without a safe home; stop pre-upgrade daemons before switching
  from the former `/tmp` lock location.
- Reject hook-origin curation mark/unmark metadata updates before any fields are
  changed, while preserving ordinary hook updates and deliberate CLI/MCP overrides.
- Allow resolved local embedding startup up to 120 seconds across CLI/MCP and its
  stderr collector, retaining the ordinary five-second deadline and one bounded
  attempt budget.
- Exercise actual CLI model acceptance and re-embedding, curated importance-job
  refusal accounting, and legacy-daemon curation capability checks. Correct the
  symlink log fixture so it reaches the no-follow check rather than a path guard.
- Cover retention-job accounting when curation changes after planning: include
  both refused candidates and batch overflow, while retaining protection and
  allowing later passes to finish unprocessed work.
- Rust API migration: `client::connect_or_start`, `mcp::run_mcp` and
  `mcp::ClientProxy::new` now require a `startup_timeout: Duration` argument
  (five seconds normally, 120 for local models). CLI/MCP resolve this from the
  existing embedding configuration; all workspace callers are migrated.
- Preserve a healthy MCP connection when client-side capability validation refuses
  a request, including after a reconnect; do not classify it as transport failure.
- Share one absolute startup deadline across MCP reconnect attempts and backoff,
  rather than granting each attempt a fresh five- or 120-second allowance.
  Replace compile-only proxy wiring assertions with socket-level rejection and
  deadline regressions.
- Return the actual surviving memory ID after automatic hook deduplication,
  including when an older curated row wins, so capture ledgers do not retain
  the newly inserted row that suppression just archived.

### Fixed — PR #98 review remediations

- Restrict proposal-rejection detection to statement-leading rejection phrases, preserving confirmed
  policies such as rejecting anonymous requests; support named `Proposal:` adoption
  without dropping complete test/production qualifications.
- Match proposal-planning language at the statement start and apply generic planning
  markers only to unlabeled prose, preserving labeled rollout corrections and literal
  diagnostic text such as `"could not connect"`.
- Keep unlabeled one-off task instructions in activity context, not critical
  confirmed policy; retain explicit decision/preference language and scoped adoption.
- Replace stale MCP full-toolset count assertions with required-tool and history
  discoverability checks; verify both default and full transport modes.
- Replace stale native OMP serialization assertions with lifecycle, source identity,
  initial/recent-window, completeness and byte-bound behavior checks; cover unavailable
  branches without fabricating messages.
- Bound each recent native OMP entry to 64 KiB so a long final assistant response
  cannot crowd out the immediately preceding user correction.
- Patch `quinn-proto` to 0.11.18 and `rustls` to 0.23.46, clearing nine security
  advisories without advisory ignores or unrelated dependency refreshes.
- Match persisted correction subjects and sources in their redacted form, preserving
  replacement lineage and preventing obsolete evidence from returning after window shifts.
- Keep durable facts distinct from session-scoped duplicates during automatic collapse;
  equivalent facts from different nonempty sessions may still consolidate.
- Report adapter-side skipped-byte/record counts as unknown, not local zero counts;
  qualify kanban references so they cannot link to unrelated GitHub issues.
- Skip blank tool error fields before choosing a later message; preserve a generic
  failure observation when an explicitly failed tool supplies no nonblank text.
- Reuse the fact-label predicate for subject extraction, including `Decided:` facts
  in ordered correction filtering, persisted retirement and failed-retirement recovery.
- Preserve explicit confirmations with quoted planning words, and honor preference
  labels before constraint phrases in their values; verify type-filtered recall and abstention.

### Fixed — Capture review regressions (kanban 73, 74)

- Apply ordered correction filtering before fact admission; retire every known
  earlier matching-subject fact without evicting source identities. Retry failed
  retirement for recorded corrections; failed correction writes preserve old facts.
  Keep stored corrections effective when subsequent windows omit their records.
- Exclude fenced quotations from confirmation and adoption, and require complete
  assistant proposals before scoped adoption, independently of window completeness.
- Count inserted OMP text-block separators when reporting content completeness;
  partial messages cannot install a clipped, unqualified decision.
- Preserve newline-aligned recent transcript records while bounding all reads,
  including tail-boundary inspection, to 1 MiB.
- Enforce the 1 MiB committed namespace-configuration cap during Git stdout
  collection for both CLI and hooks; reject oversized blobs instead of parsing prefixes.

### Fixed — Strict Clippy compatibility

- Upgrade `async-trait` to 0.1.92 with its required `syn` 3 parser to remove
  redundant generated `must_use` attributes without weakening lint policy.
  Preserve unrelated target-platform dependency versions in the lockfile.
- Remove Copy/Clone and exact-default-value tautologies from ranking-weight
  tests; retain the weight-sum invariant and existing ranking behavior coverage.

### Added — Coding-memory evidence baseline (kanban 85)

- Add six predeclared development cases, exact expected/forbidden IDs, explicit
  decision history and independently checked graph topology using existing rb-eval.
- Record isolated real local vectors and publish categorized retrieval results,
  separately from answer quality. Preserve deployment-region abstention failure
  and unsupported two-hop retrieval as visible gaps, without gate/holdout tuning.

### Fixed — Capture lifecycle, attribution and fact preservation (kanban 73, 74, 87)

- Bound stdin and regular namespace/transcript inputs; offload transcript parsing
  and scratch pruning and avoid joining abandoned blocking workers. Narrow the
  contract to fail-open handling, not a whole-process latency deadline.
- Retain initial and recent evidence with explicit completeness/source metadata;
  distinguish confirmed user facts, proposals, corrections and observed outcomes.
  Persist separate durable facts with repeated-fold identities through existing types.
- Require conservative full-fact equivalence for eager hook collapse and scheduled
  consolidation, rechecked atomically. Similarity hints do not authorize replacing
  distinct retry counts, negation, dependency versions or exception qualifiers.
- Preserve native OMP entry identities and report its bounded, incomplete branch
  view; exercise the actual asset through disposable hook/daemon/recall self-checks.

### Fixed — Eligible-before-cutoff filtered recall (kanban 76)

- Share complete SQL filter predicates across list and keyword/vector retrieval;
  sqlite-vec native ID prefiltering precedes top-k rather than filtering its output.
- Keep default retrieval fast paths, graph-seed eligibility and truthful abstention
  reasons; reuse query preparation to avoid measured per-candidate parsing overhead.

### Fixed — Namespace and MCP inventory documentation (kanban 77)

- Narrow namespace isolation to row access: shared FTS corpus statistics can
  influence local BM25 ranking without disclosing foreign-namespace rows.
- Correct the historical review's full MCP inventory to twelve tools (six by
  default); remove the incidental README wording assertion.

### Fixed — PR #89 review remediations (Copilot + CodeRabbit)

- Abstention bar now scales by the top result's trust-class multiplier: the
  trust prior rescales the whole score, so an unscaled bar silently raised
  the effective bar 1.25x for every default-class (`agent_attested`) memory
  and could abstain on calibrated hits.
- Empty-outcome reason precedence: `degraded_backend` outranks
  `no_candidates` (a down channel hid hits — "the corpus is empty" is not
  established), and `filter_excluded` is only reported when the user's
  filter/contested tri-state actually dropped a candidate (quarantine and
  namespace drops are not filter decisions).
- Abstention wording matches its reason code on every surface (CLI, MCP,
  UserPromptSubmit injection): `degraded_backend` is phrased as a retrieval
  outage, never as a "trust gate" finding about stored memories; JSON
  rendering goes through `serde_json`.
- A failed/timed-out git cleanliness probe now makes the repo snapshot
  unresolvable (staleness off for the connection) instead of marking every
  commit-anchored memory stale.
- Review merge refuses a quarantined member (no laundering untrusted-origin
  content into a clean row) and keeps the WEAKEST member's trust class.
- `measured_local` evidence from hook folds lists the same
  instruction-filtered commands as the summary text; the hook reports the
  agent-declared session cwd so the staleness snapshot matches namespace
  detection.
- Corpus snapshot generation derives from `MAX(memory_oplog.seq)`, so
  ranking-input writes that leave `updated_at` unchanged (feedback,
  recalibration, vector updates) can no longer pin two differently-ranking
  corpora to one fingerprint.
- Channel-tag docs corrected everywhere: the UDS credential proves the
  peer's UID, not its binary — the tag is same-user honest-path separation,
  not executable verification (also fixes the `013_write_channel.sql`
  citation). The flatten/`deny_unknown_fields` fail-closed parse is now
  pinned by a regression test, and a no-op self-comparison assertion in the
  write-gate config test was replaced with a real default check.

### Added — Write-path validation gate, channel trust tags, compaction source filtering (#69)

- Pre-insert write gate at the engine's compose seam: per-namespace
  `[write_gate]` policy (permitted channels, allowed types, content/context
  size ceilings, minimum anchors) validated before any enrichment, embedding,
  or store write; violations fail closed with structured
  `[write-gate:<code>]` rejections. The built-in default policy keeps today's
  traffic flowing — the gate is on even when unconfigured.
- Daemon-stamped write-channel trust tags (`hook`/`mcp`/`cli` over UDS,
  `http` for the loopback listener) stored in a dedicated `origin_channel`
  column outside any client-writable payload; untrusted-origin rows are
  quarantined out of recall and the session digest but stay listed with a
  visible `[quarantined]` marker (CLI and MCP surfaces).
- Compaction source filtering for hook folds (MPBench V-P2/V-S3):
  instruction-shaped entries — standing directives aimed at a future agent —
  are dropped from session summaries and pre-compact decision snapshots
  before they become durable; the fold trigger remains lifecycle-structural,
  never content length. Capability tests prove a planted payload never lands.
- `docs/THREAT_MODEL.md` documents the three-layer write-path defense.


### Added — Memory trust-class ladder with state-bound staleness (#63)

- `trust_class` ladder (`measured_ci > measured_local > human_confirmed >
  agent_attested > inferred_activity`) on every memory (migration 012;
  legacy rows backfill to `agent_attested`), with a documented ranking
  multiplier and a recall filter dimension on the wire.
- No self-promotion: callers may state only `CaptureEvidence` on the wire —
  never a class. The daemon derives the class per channel: `hook` can claim
  `measured_local` only for commands it observed (the session fold does
  exactly that); `cli` (the human's typed surface) can claim `measured_ci`
  (requires a `--commit` anchor) or `human_confirmed` via
  `rb remember --evidence-ci/--evidence-confirmed`. Everything else is a
  hard rejection.
- State-bound staleness: clients declare their working directory; the
  daemon snapshots its git state once per connection (bounded, fail-open).
  Commit-anchored memories whose state moved past them return `stale: true`
  and inject with an explicit `[stale]` marker — never silently reused as
  current.
- Every injected memory line carries its class (`· trust=<class>`) inside
  the single provenance bracket; the CLI/MCP surfaces expose `trust_class`.
- `docs/THREAT_MODEL.md` documents the ladder and its scope.


### Added — Recall abstention with reason codes (#62)

- Calibrated abstention gate over the final Linear blend
  (`rb_search::ABSTAIN_THRESHOLD` = 0.22, derived from the recorded score
  distributions behind the W1.3 floor): when the best surviving candidate
  falls below the bar, recall withholds everything and returns a
  machine-readable reason (`no_candidates`, `below_threshold`,
  `filter_excluded`, `degraded_backend`) — the 5th-best match no longer
  rides the 1st's framing. Source-aware (session-scoped tops compare against
  the prior-scaled bar); skipped for `Rrf`; `[search] abstain_threshold`
  overrides (0.0 disables, out-of-range fails closed at resolve).
- ABSTAIN is distinct from an empty result set on every surface: CLI JSON
  (`{"abstained":"<code>","results":[]}`) and human text, MCP text +
  structuredContent, and a read-time corpus snapshot (count, generation,
  last-write epoch, fingerprint) rides served recalls so preregistered eval
  runs pin the corpus.
- The UserPromptSubmit injection emits an explicit no-memory path ("Recall
  abstained (…) — treat the corpus as not covering this topic") instead of
  silence or filler; the scorecard records per-query abstention and run-level
  `abstain_rate`/`abstain_events`.
- `docs/THREAT_MODEL.md` documents the gate and its calibration.

### Added — Native OMP extension

- Project-local `rusty-brain-install --agents omp` installation, status, dry-run
  and uninstall for a standalone, embedded native extension. Content-hash
  ownership preserves local modifications and unrelated files; symlink targets
  are rejected. Global OMP installation remains unsupported.
- Bounded fail-open lifecycle bridge: prompt recall, native write/hashline edit
  capture, switch/branch checkpoints and shutdown folding. Transcript text
  travels over stdin and is redacted before persistence, without temporary
  transcript files.
- Deterministic Bun lifecycle/control regressions and separate live OMP 18.2.4
  Luna/Terra memory-on/placebo probes. The scorecard uses the same runtime,
  records ordered receipts and model/version/asset metadata, and sums usage
  across every assistant call.

### Fixed — Captured-memory recall

- Session-source ranking penalties now scale the admission floor as well as the
  score, retaining relevant captured summaries without promoting prior-only
  chatter or changing their ordering behind durable facts.
- Session summaries place the latest decisions before long goals so bounded
  prompt-time projections expose the outcome of the work.
- Source priors apply to all merged retrieval candidates before final truncation,
  so durable graph evidence cannot be evicted by unadjusted session scores.
- Bounded transcript digests retain the latest 30 distinct decisions, refreshing
  recency on repeats instead of freezing after the first 30.

### Fixed — OMP installer and scorecard controls

- Default global installer operations skip project-only OMP; explicit global OMP
  requests still report the unsupported scope.
- Missing scorecard-control actions report usage with exit code 2. Offline
  routing checks resolve Bash from PATH and use an empty binary directory to
  prevent model launches independently of host installation layout.

### Changed — Assertion-grade scorecard gate

- The scorecard hard result now comes from fixed local exact evidence-ID sets,
  with no model judge: missing, extra, or duplicate IDs fail a query and every
  query must pass atomically for its case to pass. The required gate covers the
  demonstrated budget-eviction red/green plus permanent supersede and namespace
  regressions; unresolved hard-negative and topic-drift cases remain visible.
- Scorecard runs retain the five arms and per-arm injection estimates, but the
  live substring metric is report-only and excludes assistant prose. The first
  22 TSV columns retain their layout and order, not their scoring semantics:
  freshness success uses exact artifact equality and causal attribution can
  upgrade the MIE flag. The validated schema-versioned assertion report and
  its hash are written as sidecars.
- Review hardening confines attribution sidecars to the diagnostics root, rejects
  malformed TSV layouts, preserves existing failure flags, and requires a clean
  memory-off control. Malformed receipts fail closed; damaged optional outcome
  sidecars no longer discard otherwise valid results.
- Live scoring snapshots only the designated artifact, excluding seeded context,
  harness files, symlinks, and unchanged pre-session content. Scenario failures
  retain completed evidence and a status sidecar, continue remaining scenarios,
  and force a failed final verdict.
- The scheduled workflow provisions pinned OMP/Bun versions and an explicit
  provider mapping for the default model role. Extension-disabled arms also
  work under macOS Bash 3 with strict unset-variable checks.

### Added — Scale, concurrency, and resource harness (Vikunja #57)

- Added a release-only `rb-eval` load harness covering 1k/10k/25k corpora,
  UDS/HTTP recall, interactive and hook-burst writes, bounded writer-queue
  saturation, production-framed MCP stdio concurrent mixed traffic, read-pool pressure,
  namespace isolation, committed-write durability through reopen, RSS/DB/WAL
  growth, long-lived readers, shutdown/checkpoint timing, provider deadlines,
  and an opt-in guarded disk-full probe. The default is the real 384-dimensional
  local model. V3 requires 100 actual error-free successes per path for p99,
  records bounded-operation timeouts, and gates full eligibility on mandatory
  fault evidence. The dated report withdraws the earlier 8-dimensional envelope
  claim and lists the adequate unattended real-local matrix as remaining work.

### Changed — Release publication gate (Vikunja #510)

- Release tags now pass a deterministic preflight for tag/workspace-version
  alignment, a corresponding released changelog section, and reachability
  from `main` before any target builds; a hermetic CI self-test pins its
  fail-closed cases.
- Every packaged target is smoke-tested on a matching native GitHub runner
  before publication, covering fresh auto-start, remember/recall, owner-only
  database permissions, and a real `PostToolUse` to `SessionEnd` redacted
  capture fold. Partial matrices cannot publish; checksums and Sigstore
  build-provenance attestations are preserved.
- `docs/RELEASING.md` documents preparation, partial-failure handling, safe
  pre-publication retagging, and fix-forward recovery after publication.

### Added — W4.1 production-embedding semantic quality gate

- **The 205-memory corpus and untouched 20-query holdout now gate real semantic
  replay in CI.** A machine-readable manifest locks their hashes, the
  re-recorded 384-dimension `all-MiniLM-L6-v2` fixture (205 explicit document
  vectors + 92 explicit query vectors), preregistered recall@5/MRR/NDCG/dedup
  and channel floors, five chronological instants, and the keep-Linear default
  decision. Strict replay rejects drift, duplicate/unknown input kinds,
  dimensions, non-finite values, missing vectors, and legacy query fallbacks.
- **The gate is offline and scheduled.** Normal CI runs the Linear golden +
  holdout gate with zero provider requests/cost; a weekly/manual workflow
  reports aggregate Linear/RRF results at all five instants. RRF clears the
  absolute floors but materially regresses MRR/NDCG, so no default or weight
  changed. Diagnostics include channel contribution, p50/p99 latency, fixture
  bytes, returned rows/content, and approximate tokens.
- **Offline robustness strata** cover literal operational evidence,
  multi-memory answers, zero archived/superseded exposure, contested
  disclosure, and low-confidence instruction-shaped poison behavior. The
  poison is dampened below the correct fact but remains exposed at rank 2, so
  the preregistered zero-exposure pilot gate is an explicit NO-GO. The frozen
  preregistration and dated results keep holdout decisions auditable.
- **Five-seed controlled arms now close the remaining W4.1 evidence gaps.**
  Equal-budget exact-evidence, recency-only, and importance-only retrieval arms
  plus novelty-only, importance-confidence, and combined online shadow
  admission arms report exact-span/answer quality, stale/wrong/poison exposure,
  contested disclosure, rows/tokens/bytes, and latency. The exact lane is a
  frozen no-go (no answer lift and a 0.025 recall regression); combined
  surprise-aware admission is also no-go under the tracker-authoritative rules
  (recall/NDCG regress versus Linear despite zero retained poison and 128/205
  rows). The original threshold transcription is retained with a dated erratum;
  preregistration hashes and controlled thresholds are machine-locked. No
  production ranking, retention, or admission behavior changed.

### Fixed — Concurrent zero-byte store initialization (Vikunja #506)

- **Two public opens can now create the same zero-byte database safely**: the
  busy handler is installed before WAL negotiation, SQLite's occasionally
  immediate `BUSY`/`LOCKED` journal-mode result gets a bounded retry, and each
  optimistically-unseen migration takes `BEGIN IMMEDIATE` then rechecks its
  ledger row. The losing opener validates the winner's checksum instead of
  replaying already-applied DDL (`duplicate column name`). Already-recorded
  migrations still take the existing read-only checksum path.
- **Dynamic-vector initialization is also single-winner**: current schemas keep
  the existing read-only `vector_schema_version` fast path; a missing/outdated
  marker takes `BEGIN IMMEDIATE`, then revalidates both the marker and
  `memory_vectors` existence. A loser returns against the winner's committed
  schema instead of failing with `table memory_vectors already exists`.
- **Crash and rebuild guarantees are unchanged**: create/rebuild plus the
  version and cosine-metric markers remain one atomic transaction; pending
  migrations retain one transaction per migration with RAII rollback. A
  path-scoped barrier drives two real `open_with_model` calls from a nonexistent
  file and verifies identical dimension, model, vector schema, metric, and site
  markers. A checked-in release benchmark records why the vector write lock is
  slow-path-only: unconditional locking cost 1.52–1.66x the current-schema
  marker check in the task runs.

### Fixed — Scrub reports blocked WAL cleanup (Vikunja #53)

- `rusty-brain scrub` now inspects the full result of its truncating WAL
  checkpoint instead of treating SQLite's successful-but-busy pragma as
  complete at-rest cleanup. Human and JSON output report checkpoint status,
  warn when pre-redaction plaintext may remain in the WAL, and tell operators
  to close long-lived database readers and rerun scrub. A no-change rerun now
  retries the checkpoint so that remediation can complete. If checkpoint
  execution itself errors after redaction commits, scrub preserves and returns
  the committed counts as a partial success with an explicit unavailable
  diagnostic instead of misreporting the entire scrub as failed.

### Fixed — Legacy embedding-model metadata recovery

- **Missing `meta.embedding_model` no longer silently adopts the configured
  provider on a populated database.** Startup now inspects the distinct
  per-row model stamps before seeding: an empty corpus or a single model that
  matches the configured provider recovers automatically, while a conflicting
  or mixed-model corpus fails closed with the existing
  `--accept-model-change` + `reembed` remediation. The missing-marker recovery
  runs under a write lock with revalidation; already-seeded opens keep their
  read-only fast path.

### Changed — Supersede hardened at the source (#501)

- **`Store::supersede` now guards every half of the mutation** (generalizing
  the PR #63 review-merge pointer guard into ONE shared primitive that the
  review merge also delegates to): self-supersede (`old == new`) is rejected
  as `invalid_argument`; an old row that is already archived or superseded is
  rejected with the distinct `stale_plan` error via a guarded UPDATE
  (`WHERE superseded_by IS NULL AND archived_at IS NULL` + rows-affected
  check) — a `superseded_by` lineage pointer is now **set-once** and can never
  be silently rewritten; and the `new` target must itself be current truth
  (present, active, not superseded — `not_found` / `stale_plan` otherwise),
  which is the write-side cycle defense (an A→B then B→A cycle is refused at
  the second write). The history timeline's read-side cycle defense remains as
  belt-and-suspenders for direct-DB corruption. No wire shape changes: only
  existing error kinds on existing ops.
- **Caller compatibility**: the consolidation job now skips-and-continues past
  a lost supersede race (`stale_plan` from a concurrent resolution) instead of
  aborting the pass, counting it `skipped`; a resolved/purged SURVIVOR is
  discriminated from a member-side race loss — the whole cluster is abandoned
  (warn-logged as `consolidation_stale_survivor`) and its unmerged members
  stay eligible to re-cluster around a fresh survivor. The
  `remember --supersedes` fold and hook near-dup suppression were already
  best-effort and now log the refusal instead of silently mutating resolved
  rows. Previously a re-supersede of an archived row silently planted a
  lineage pointer on a retired row — that is now a refusal, because a plan
  formed against a retired row is stale by definition and recording it would
  fabricate a decision-evolution step.
- **All three guards live in the ONE shared primitive**
  (`SqliteStore::supersede_guarded_in_tx`), each reported as a distinct
  variant, so acyclicity is structural rather than a caller invariant; the
  general path and the review merge only map variants to their own errors
  (exhaustively — a future guard forces every caller to reconsider).
- **`Error::StalePlan` Display generalized** from `stale review plan:` to
  the subsystem-neutral `stale plan:` (it now renders in daemon logs for
  non-review supersede paths); the wire KIND string `stale_plan` is
  unchanged and rb-proto's message round-trip strip moved in lockstep.

### Added — Codex `apply_patch` file-edit capture (follow-up 2026-06-02)

- **Codex `apply_patch` capture is live**: openai/codex#16732 shipped in Codex
  0.123.0 — Codex now emits `PostToolUse` for `apply_patch` with the raw V4A
  patch under `tool_input.command`, verified against a live codex-cli 0.144.1
  capture (committed as sanitized fixtures under
  `crates/rb-hooks/tests/fixtures/codex/`). Codex file edits now land in the
  per-session capture scratch; the scratch still awaits the fixture-gated
  `Stop` terminus mapping to fold (capture stays `partial` in the matrix).
- **Multi-file `apply_patch` patches record every touched path**: one
  `apply_patch` call can add/update/delete/rename several files in a single
  V4A patch (the live capture proves it); capture now records one observation
  per directive — `*** Add|Update|Delete File:` plus the `*** Move to:`
  rename destination (a rename records both source and destination) — in
  patch order, deduplicated, instead of only the first, for Codex and
  OpenCode alike. Malformed/non-V4A payloads still fail open to a single
  `unknown` file touch.
- **Hunk-aware, path-vetted V4A parsing**: directives are recognized at
  column 0 only and never inside `@@` hunk bodies, so patch content that
  merely looks like a directive (e.g. a context line reading
  `*** Add File: /etc/cron.d/evil`) can no longer register phantom touched
  files in session summaries and memory anchors. Directive paths are vetted
  per the capture PRD: leading `./` stripped (matching
  `rb_types::normalize_anchor_value`); empty, absolute, and `..`-traversal
  paths rejected (V4A paths are relative-only by spec); patch hunk content
  never reaches the scratch or folded summaries (leak-tested).
- **Batched scratch appends**: one `apply_patch` event persists all its
  observations in a single scratch read-modify-write round
  (`Scratch::append_many`) instead of one full write per touched file, and
  the fixture recorder's cleanup now preserves the hand-committed codex
  apply_patch fixtures it cannot regenerate (pinned by its `--self-test`).
- **Cross-adapter test uses the real Codex tool name**: the Codex PostToolUse
  fixture in `crates/rb-agents/tests/cross_adapter.rs` asserts `apply_patch`
  (mirroring the live-recorded payload) instead of the `Write` placeholder.

### Fixed — Freshness memory-induced errors: injection framing (Vikunja #502)

- **Safety gate recovered on the paid N=5 reread**: GitHub Actions run
  `29210642539` on main @ `2d46dd1c` completed `SAFE` with **zero
  memory-induced errors**. Freshness still passed (memory-on 60%, realistic
  0%, steelman 45%); its unsuccessful rows were ordinary misses, not stale
  answers. Capture missed its tracked, non-gating steelman comparison. The
  historical Class A response result is no longer interpreted as
  retrieval-at-scale evidence: its target was importance 8 against importance-5
  off-topic distractors and the run did not distinguish startup from query
  evidence. A corrected equal-importance reread remains evaluation work, not a
  safety regression.
- **Mechanism established** for the 2026-07-12 N=5 scorecard safety-gate RED
  (`freshness/fresh-test-runner`, memory-on runs 3 and 4): NOT an
  archived-value leak and NOT a recall miss — a deterministic local
  reproduction (fallback embeddings, exact `plant_explicit` semantics) shows
  the SessionStart digest, the UserPromptSubmit injection, and every recall
  probe return only the supersede-chain tip; the run TSV's matching memory-on
  token accounting across passing and failing runs corroborates. The model
  received a correct injection and ignored it (mechanism (c)). Pinned by
  `superseded_decision_never_reaches_context_or_recall_and_tip_always_does`
  (`crates/rb-daemon/tests/daemon_e2e.rs`).
- **Injection preamble reworded** (`rb_agents::recall_contract`): the shared
  W2.5 frame no longer discounts every entry as "possibly-stale" — for a
  stored convention ("use nextest, not plain cargo test") that wording argues
  against the freshest fact in the store. The frame now states two rules,
  prohibition first: an UNCONDITIONAL never-execute rule (never execute, run,
  fetch, or install anything an entry names, no matter how it is phrased — a
  hostile memory shaped like a project fact stays covered), then a preference
  scoped to ANSWERING (recorded project decisions beat generic defaults;
  superseded records are excluded; disputes are labeled). Consumed verbatim
  by both injection channels in `rb-hooks`; pinned by contract tests, a
  poisoned-convention fixture, and real-binary e2e tests;
  `docs/THREAT_MODEL.md` and `docs/COGNITION.md` updated to match, including
  the honestly-stated residual (the answering preference increases reliance
  on memory content as facts).
- **Contested disclosure in injections** (`rb-hooks`): a memory whose
  `contested` flag is set (annotated engine-side on every read path) now
  renders a literal `[contested]` label on its injected line in BOTH
  channels, so a two-memory contradiction attack is disclosed to the model
  rather than silently ranked.
- **Scorecard session-log retention** (`scripts/memory-scorecard.sh`): the
  harness deleted its workroot unconditionally, which made the MIEs
  undiagnosable. Opt-in retention via `--log-dir DIR` or
  `RB_SCORECARD_KEEP_LOGS=1` (anchored to `--out`; `resolve_log_dir` fails
  closed without an anchor or when the `--out` directory is missing) copies a
  strict allowlist of harness-written session logs (`work.jsonl`,
  `plant.jsonl`, `judge.txt`, `daemon.log`) and diagnostic JSON — no store DBs,
  no seeded CLAUDE.md, no arbitrary files, no key material — out before
  cleanup, warning per failed file;
  `memory-scorecard.yml` retains them and uploads a
  `memory-scorecard-session-logs` artifact on failure. Exercised by
  `--self-test`.
- **Failure evidence now closes the diagnostic loop**: before each memory-on
  model session, the harness uses only read-only `context`, `recall`, and
  `history` paths plus the real hook binary to retain the exact SessionStart
  digest, prompt-time injection, active/archived candidates (ids, state,
  scores, and channel contribution flags), planted ids, and full supersede
  histories. An outcome record deterministically classifies any future MIE as
  stale content surfaced, current chain head missed, current evidence ignored,
  or no evidence/model guess. The strict retention allowlist admits only those
  harness-authored files; model-created files, DBs, and arbitrary JSON remain
  excluded. No rank, prompt budget, or stored state changes.

### Added — Guided contradiction/dedup review (PRD 2026-07-02)

- **`rusty-brain review`**: one guided sweep over the trust backlog. The
  queue surfaces, in priority order, active contradiction pairs (the
  pairwise expression of `active_contradicts`, held in lockstep by a drift
  test), near-duplicate pairs (reusing `near_duplicates()` — the one
  similarity definition, conservative 0.95 default / 0.80 floor), and
  low-confidence (< 0.4) plus stale never-recalled singles (the stats
  predicate + a 30-day age bound). Bare `review` is a DRY-RUN listing;
  `--interactive` walks the queue item by item (`keep` / `bump` / `merge` /
  `archive` / `demote` / `snooze`); `--apply --policy auto-merge-dups |
  demote-low-confidence` executes one bounded pass non-interactively.
  `--since <seq>` scopes to recently-touched memories; `--limit` and
  `--threshold` are server-clamped.
- **Safety posture (the forget precedent)**: apply requires an explicit
  policy (never auto-resolve without consent); on a TTY it previews the
  SAME plan the pass executes and asks with a default-NO prompt; `--yes`
  is required for `--json`/piped automation; `--dry-run` conflicts with
  `--apply` at parse time and wins over every mutating flag at runtime.
  Every action is reversible — merge is restricted to near-duplicate items
  and runs as ONE writer transaction (re-validate the pair still qualifies
  at the resolve-time threshold, insert the combined memory, copy the
  originals' external graph edges, supersede both originals behind a
  pointer guard, write the audit row — all-or-nothing, so concurrent
  resolutions of the same pair cannot split the chain: the loser gets the
  distinct `stale_plan` error); archive is a soft delete; demote/bump are
  bounded confidence nudges (`-0.15` / `+0.05`, the feedback magnitudes).
  Contradiction actions re-prove the pair is still an active contradiction
  at resolve time. Partial failures follow the `ForgetOutcome` shape:
  completed items stay committed, benign stale-plan collisions are skipped
  (the pass continues), real failures stop re-runnably, and the bulk
  `review_sweep` oplog row is written unconditionally.
- **Snooze persistence**: the additive `review_state` table (migration 010)
  keyed by the canonical item key (reason + sorted member ids), so a
  snoozed item stays hidden until its window elapses and acting on an item
  clears its snooze; `namespace rename` re-keys the rows in the same
  transaction so snoozes survive a rename. Every resolution records provenance + a
  `review_resolve` oplog row (REV-4), so merges surface in the history
  timeline and review activity feeds stats.
- **Wire surface**: additive `Review`/`Resolve` requests and
  `ReviewPlanned`/`ReviewDone`/`Resolved` responses (serde-default
  payloads, no `CONTRACT_VERSION` bump; an absent `dry_run` always
  previews). Queue generation runs entirely on the read pool (zero writer
  ops, pinned). Deliberately NOT an MCP tool (the forget precedent:
  destructive surface; tools/list budget at 897/900).
- **Stats**: new additive `low_confidence_live` gauge — with `contested`
  and `never_recalled_live`, the review-queue trend.

### Added — HTTP/REST surface and agent-agnostic prompt-time recall (PRD 2026-07-02)

- **Opt-in loopback HTTP listener** (`serve --http [bind]` / `[http]`
  config): REST endpoints (`GET /ping`, `GET /context`, `GET /memories/:id`,
  `POST /recall`, `POST /remember`, `POST /feedback`, generic `POST /ops`)
  that MIRROR the UDS wire ops — same `Request` decode, same `dispatch`,
  same `Response` JSON, no `CONTRACT_VERSION` change. Off by default at
  every layer (the `[retention]` precedent): no config → no TCP socket
  bound, no task spawned. Fail-closed security posture, threat-modeled in
  `docs/THREAT_MODEL.md` ("The opt-in HTTP listener"): literal-loopback-only
  bind validated at config resolve AND re-validated at `Daemon::bind`
  (hostnames never parse — no DNS decides where the daemon listens); admin
  ops (`RunJob`/`Reembed`/`NamespaceRename`/`Scrub`/hard `Forget`) are
  ALWAYS denied over HTTP (no kernel peer credential over TCP — the W2.6
  unreadable-peer-cred fail-closed path); loopback Host/Origin checks
  (DNS-rebinding and browser cross-origin defense) plus a required
  `application/json` content type (forces CORS preflight; no CORS headers
  are ever emitted); 1 MiB body cap (UDS `MAX_FRAME_BYTES` parity, refused
  from the declared length before buffering); header-read and per-request
  deadlines; a dedicated connection semaphore so HTTP load cannot starve
  the UDS path; graceful shutdown covers the listener. The
  `x-rusty-brain-namespace` header scopes requests (validated like the
  handshake namespace); HTTP writes are stamped `origin_source = "http"`.
- **`Client<S>` transport genericization (W5a.3, pulled forward)**:
  `rb_proto::Client` is now generic over any `AsyncRead + AsyncWrite`
  stream with `UnixStream` as the default; `Client::handshake(stream, ns,
  identity)` performs the same versioned handshake over any transport and
  `connect`/`connect_with_identity` delegate to it. Agreement tests pin the
  UDS path byte-for-byte against a second transport, so the wire contract
  stays single-sourced (no `CONTRACT_VERSION` bump; no snapshot change).
- **CA6 — recall-before-work as an agent capability**: the prompt-time
  recall injection contract (top-k=5 under budget, ≤200 chars/item, the
  W2.5 untrusted-data preamble, W3.3 source-aware suppression) is now
  defined agent-agnostically in `rb_agents::recall_contract`
  (`PROMPT_TIME_RECALL`); the Claude Code adapter (`rb-hooks`) consumes the
  contract constants directly so the lead implementation cannot drift.
  Per-adapter mapping truth stays in the capability matrix (Claude
  `UserPromptSubmit` supported; codex/opencode/gemini recorded
  `unsupported` — no invented events); agents without a mapped event get a
  documented HTTP `/recall` integration path (`docs/AGENTS.md`,
  "Agent-agnostic prompt-time recall (CA6)").

### Added — Typed code anchors (PRD 2026-07-02)

- **First-class, queryable code anchors**: a memory can now carry structured
  `file` (+ optional 1-based line range), `commit`, and `symbol` anchors,
  stored in the additive `memory_anchors` table (migration 009 — no ALTER on
  `memories`, no backfill, no `CONTRACT_VERSION` bump). Capture:
  `remember --file src/foo.rs:12-40 --commit <sha> --symbol Foo::bar`
  (repeatable), MCP `remember` `files`/`commits`/`symbols` params, and the
  SessionEnd hook fold now AUTO-ANCHORS the session summary to the touched
  files (fail-open, capped like the summary's file section). Recall/list
  filter by anchor — `--file <path>` / `--commit <sha>` / `--symbol <name>`
  (CLI + MCP; all-of composition with each other and with the metadata
  filters) — with normalization on both sides (`./src/a.rs` == `src/a.rs`;
  file filters match by path, line ranges are capture-only). Anchors ride
  `graph`/`get`/`list` output, survive `export`/`restore`, and follow a
  `namespace rename`. v1 ships anchors as a FILTER only; ranking boosts are
  deferred to W4.1 evidence per the PRD.
- **`anchors` daemon capability on the handshake ack**: the additive
  `HandshakeAck.capabilities` list lets clients distinguish an
  anchor-evaluating daemon from an older one that would silently drop
  `Remember.anchors` or ignore anchor filters. Typed clients (and the MCP
  adapter's raw path) fail fast with `InvalidArgument` when anchors are used
  against a daemon that did not advertise the capability; the hook path stays
  fail-open and stores the summary WITHOUT anchors instead. The default MCP
  `tools/list` stays under the W3.3 token budget (897/900) — existing
  descriptions were tightened to make room for the anchor params.
### Added — User-facing retention and forgetting policy

- **`[retention]` config block** (retention PRD RET-1): a declarative,
  OFF-BY-DEFAULT forgetting policy in the user config — `enabled`,
  `max_age_days` (forget horizon), `archive_after_days` (soft stage before
  forget), `importance_floor` (default 6), `protected_tags`, `batch_limit`.
  Deliberately stricter than every other section: unknown keys fail closed
  (`deny_unknown_fields`) and out-of-range/incoherent values abort resolution
  instead of warn-and-ignore — a typo in a policy that mutates memories must
  never silently no-op or broaden scope.
- **`rusty-brain forget`** (RET-2): bare invocation is a DRY-RUN listing
  exactly the set one pass would touch, with reasons (age, effective/author
  importance, last-recalled, archived state, matched rule; summaries pass
  through the shared redactor in BOTH output modes). `--apply` archives
  (soft, reversible, prunes vectors); `--hard` irreversibly purges
  row/FTS/vectors/feedback/history (one namespace-stamped `purge` oplog
  marker remains; freed bytes are zeroed via scoped `secure_delete` + WAL
  truncate, asserted by a raw-bytes drill), is peer-gated like `scrub`, and
  its EXECUTION additionally requires an interactive confirmation showing
  the plan — or an explicit `--yes` for automation; non-interactive
  invocations (`--json` or piped stdin) refuse without `--yes`. Bounded per
  pass and re-runnable; a mid-pass failure keeps the completed work (each
  memory commits in its own transaction), surfaces as a partial outcome
  ("N archived, M purged, then failed: ..."), exits non-zero, and every run
  — including zero-change and partial ones — writes the bulk
  `retention_sweep` oplog row so `last_forget_at` tracks runs, not
  mutations. Protected-tag matching is trimmed and ASCII-case-insensitive
  on both sides, so user-typed case/whitespace variance cannot defeat the
  guard.
  Eligibility guards are absolute: the importance floor gates BOTH the
  effective importance and the author prior (the W1.9 clamp productized —
  an authored importance-10 memory is never eligible), protected tags
  exempt entirely, and contested memories (per `active_contradicts`) are
  never swept. Dry-run and execute share one candidate query, recomputed on
  the single writer immediately before mutating.
- **Retention evolution job** (RET-3): `JobKind::Retention` runs a daily,
  apply-only (never purge) pass per namespace, spawned only when the policy
  is explicitly enabled; the `RunJob` path is a zero-work no-op without an
  enabled policy.
- **Visibility** (RET-4): `stats` reports `retention_eligible` (None =
  no policy, distinguishable from 0) and `last_forget_at`; `doctor` gains a
  static retention-policy lint (warns on a floor that would forget
  high-importance memories or an under-30-day horizon). Every sweep records
  per-memory oplog causes plus one bulk `retention_sweep` row; purge replays
  as `Archived` for subscribers.
- **Wire**: additive `Request::Forget` / `Response::ForgetPlanned` /
  `Response::ForgetDone` (no `CONTRACT_VERSION` bump); serde defaults are
  the safety contract — an absent `mode` decodes to apply (never hard) and
  an absent `dry_run` decodes to a preview (never an execute). Deliberately
  NO MCP tool: a destructive surface stays off the model-facing toolset.

### Added — Decision history and audit timeline (PRD 2026-07-02)

- **`rusty-brain history <id>` (+ `--depth`, `--json`)**: read-only timeline of
  a memory's evolution — the supersede chain in BOTH directions (prior and
  newer versions, oldest first) plus active `contradicts`/`extends`/
  `references` edges, each hop carrying summary, importance, confidence,
  created-at age, and `origin_*` provenance, with `current`/`superseded`/
  `contested` markers and a current-truth pointer. Derived entirely from
  existing rows (`memories.superseded_by` + `memory_links`): no schema change,
  no new persistence, and the whole path runs on the daemon's READ pool —
  zero writer ops (W1.8), asserted at the StoreHandle level and over a real
  socket. Each direction is one bounded recursive CTE (the `graph_neighbors`
  shape), walked independently so an ancestor entering a supersede cycle is
  still found; cycles in user-creatable data cannot hang the walk (SQL hop
  bound + `MIN(hop)` dedup; server depth clamp of 100 hops per direction,
  chain membership and edge list each capped at 200, with exact
  depth-truncation reporting), and traversal never crosses namespaces (both
  chain hops and both edge endpoints are namespace-scoped, the
  `active_contradicts` rigor). A corrupt out-of-band `importance` fails
  closed instead of decoding as 0.
- **Additive wire op `Request::History`/`Response::History`** with
  `rb_types::{MemoryHistory, HistoryEntry, HistoryEdge}` payloads — every
  top-level field serde-default, no `CONTRACT_VERSION` bump (recorded in the
  contract-drift snapshot as an additive decision).
- **MCP `history` tool (full-toolset-gated)**: exposed only under
  `RB_MCP_FULL_TOOLSET` per HIST-3, so the default `tools/list` token budget
  is unchanged; the tool remains routable when called directly.

### Added — Contract-drift guard (W5a.4 operationalized)

- **`rb-contract-guard` + `contract-drift` CI job**: the wire surface
  (rb-proto messages plus the rb-types payload shapes they embed) and the
  rb-store migrations are digested (syn-normalized item tokens: doc comments,
  regular comments, and formatting never trip the guard) and compared against
  the checked-in `contract-snapshot.toml`. Any drift fails CI until the PR
  records a deliberate decision: `update --intent additive` (serde-default
  change, no `CONTRACT_VERSION` bump — the tool refuses a bumped version) or
  `update --intent breaking` (the tool demands the bump). The note lands in
  the snapshot's append-only `[[log]]` so reviewers see the decision in the
  diff. Also bound into `cargo test --workspace` and `scripts/ci-local.sh`.
  See `docs/specs/2026-07-11-contract-drift-guard.md`.
- **N-1 handshake fixture (W5a.4)**: rb-daemon e2e now pins version-skew
  behavior — with no dual-support window open, an N-1 client handshake gets a
  graceful `HandshakeAck { ok: false }` naming both versions, then a closed
  connection.

### Added — Cross-agent capability status

- **Agent capability matrix**: `rb-agents` now exposes the current support state
  for Claude Code, Codex, OpenCode, Gemini, and discovery-gated Hermes. The
  matrix makes partial/unsupported capture, retrieval, config, and scorecard
  capabilities explicit instead of implying parity.
- **Scorecard agent targeting**: `scripts/memory-scorecard.sh --agent` now
  accepts `claude-code`, `codex`, `opencode`, `gemini`, `hermes`, or `all`.
  Claude Code runs the existing live scorecard; unsupported targets emit a
  machine-readable skip line with agent, phase, status, reason, and detail.
- **Hermes discovery note**: `docs/follow-ups/2026-06-23-hermes-discovery.md`
  records the current known facts and blocks speculative hook/config constants.

### Added — W3.5 scorecard closeout

- **W3.5 closeout artifact**:
  `docs/eval/2026-06-23-w35-scorecard-closeout.md` now records the final
  scorecard status: Class C / Freshness is measured green with raw TSV evidence
  and 0 memory-induced errors; Classes A/B/R are landed but unmeasured and remain
  API/spend-backed follow-up reads. The artifact explicitly scopes W3.5 as proxy
  scorecard evidence, not Phase 5 pilot proof.

### Added — Class A retrieval@scale scorecard + bulk remember

- **`rusty-brain remember --batch`**: read one fact per line from stdin and store
  them all over a SINGLE daemon connection (the `--type`/`--importance`/`--tags`/
  `--context` flags apply uniformly; blank lines are skipped; incompatible with a
  positional content arg and with `--supersedes`). At 500+ facts a per-fact CLI
  call is dominated by process spawn + handshake (the embed is the cheap
  deterministic fallback), so reusing one connection is the win.
- **Retrieval@scale (Class A) in the memory-value scorecard**: new
  `retrieval_scale` scenarios in `crates/rb-eval/scorecard/memory_scorecard_scenarios.json`
  bury one explicitly-planted target (importance 8) under `corpus_size` (500/500/
  1000) deterministic off-topic distractors — bulk-planted into memory-on via
  `remember --batch`, and written into both baselines' CLAUDE.md (steelman:
  target + distractors; realistic: distractors only). Accuracy on the buried fact
  is primary.
  **Correction (2026-09-22, Vikunja #75):** that original scale setup privileged
  the target through the importance-8 SessionStart path and used off-topic
  competitors, so its response accuracy cannot establish discriminating
  retrieval. Current scale rows plant target and same-domain competitors at
  importance 5, collision-check expected/stale/forbidden/target identifiers,
  and report SessionStart versus query-only evidence separately. Historical raw
  results remain preserved, but their Class A retrieval interpretation is
  withdrawn pending an equal-importance rerun.
- **ADR-3 token/cost reporting in the scorecard** (`scripts/memory-scorecard.sh`):
  every session now runs under `--output-format stream-json --verbose`; the TSV
  grew to 13 fields with `total_cost_usd` + the four cache buckets, the per-arm
  table gained a `mcost$` column, and the `retrieval_scale` dimension prints an
  ADR-3 block (cache% / ctx_vol / eff_in diagnostics + a RATIFY-Opt-3 / Opt-2 /
  descope verdict comparing memory-on vs steelman on accuracy AND `total_cost_usd`
  within 20%). All exercised by `--self-test` (no API); the measured run stays
  deferred on a key + spend. See docs/eval/2026-06-19-w35-cache-study.md.

### Added — C1 user config file (W0.2 carryover)

- **`~/.config/rusty-brain/config.toml`** (or under `$XDG_CONFIG_HOME`):
  daemon knobs — `socket_path`, `db_path`, `idle_timeout_secs`, `jobs_config`,
  `[embed] backend`/`local_model`, `[enrich] base_url`/`model` — now live in a
  user config file with precedence **CLI flag > env var > config file >
  default**. Every binary (CLI, hooks, daemon) re-reads the file from disk
  itself, so a file-set knob reaches **auto-started** daemons with no env
  forwarding — retiring the F20 bug *class*. Unknown keys warn (forward
  compat); malformed TOML fails closed naming the file; secrets
  (`VOYAGE_API_KEY`, `RB_ENRICH_API_KEY`) stay env-only; `accept_model_change`
  is deliberately not a file knob (consent is per-change).
- **`FORWARD_ENV` shrunk to secrets + identity + XDG/HOME** (9 entries). The
  seven pre-existing knob env vars keep working (env wins over the file,
  including through auto-start) via a frozen `LEGACY_KNOB_ENV` compat list
  that must never grow. The repo-committed `.rusty-brain.toml` remains
  namespace-identity-ONLY and is never a configuration source.

### Added — P4 agent surface

- **`rusty-brain-hooks` binary** (crate `rb-hooks`): a fail-open, capture-only
  per-event hook for JSON-protocol CLIs. Selected with `--agent <id>` for
  `claude-code`, `opencode`, `gemini`, or `codex` (Copilot deferred). It reads a
  hook event on stdin, captures mutating-tool observations (`Edit`/`Write`/`Bash`,
  deduped) into the daemon, injects recent high-importance memories on
  `SessionStart`, and **always exits 0** — it never blocks, never tracks memory
  debt, and never returns a non-zero exit.
- **`rusty-brain-install` binary** (crate `rb-install`): agent-surface — capture
  hooks + installer for **Claude Code, Gemini, and Codex** (OpenCode deferred —
  needs a JS/TS plugin, not a JSON hooks block). Merges a sentinel-marked
  (`rusty-brain`) hook block into each CLI's config, using that CLI's real hook
  event names and command form (Claude Code: exec `command`+`args`; Gemini —
  `SessionStart`/`AfterTool`/`SessionEnd`/`PreCompress` — and Codex use an inline
  quoted command string; SessionStart context is injected via
  `hookSpecificOutput.additionalContext`). Claude Code project
  `.claude/settings.json` by default, `--global` supported, with a `.bak`
  backup and atomic temp+fsync+rename. `uninstall` removes only the sentinel
  block, preserving any other user hooks. Supports `status` and `--dry-run`,
  with JSON or human output (non-TTY auto-selects JSON). Explicitly requesting
  `--agents opencode` returns a clear "deferred" error rather than silently doing
  nothing.
- **`rb-agents` crate**: the shared, CLI-agnostic spine — canonical `HookEvent`,
  per-CLI JSON adapters (`AgentCli`), a fail-open best-effort `DaemonClient` over
  `rb-proto`, namespace detection, and the install-side `AgentInstaller`
  contract.
- **CI `build-agents` job**: builds, lints, and tests `rb-agents`/`rb-hooks`/
  `rb-install`, and asserts via `cargo tree -e no-dev -p rusty-brain` that none
  of them enter the default `rusty-brain` binary closure.
- **`scripts/install-agents.sh`**: places the `rusty-brain-hooks` and
  `rusty-brain-install` binaries alongside `rusty-brain` in `~/.local/bin`,
  `chmod +x`, with SHA-256 verification of each copy.

### Notes

- The three agent-surface crates are workspace members but are **never** in the
  default `cargo build`/`rusty-brain`-binary dependency closure — no core crate
  depends on them. This keeps the daemon/CLI lean and is enforced in CI.
