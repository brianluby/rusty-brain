# Design

## Context

Milestone 1, 0.3. Source inspection at `b5a63ac` (paths under `crates/` unless noted); the behavioral baseline below is to be measured, not a claim of test results.

```text
user config.toml → rb-config::EffectiveConfig::resolve → rusty-brain run → serve
                  → DaemonConfig → bind_inner → UDS connection / HTTP request
                  → MemoryEngine → shared dispatch → Response::Recalled
```

- `rb-config/src/file.rs:107-123,241-302` defaults the key to `None`; `src/lib.rs:577-613` checks finite `[0,1]` overrides. Auto-start forwards configuration discovery paths, not a new threshold environment variable (`src/lib.rs:63-89`). `rusty-brain/src/run.rs:95-130` and `serve.rs:95-126,211-225` pass this option through.
- `rb-daemon/src/server.rs:145-155,207-229,340-350,409-424,1190-1198` and `http.rs:393-409` pass even `None` to the builder. `rb-engine/src/engine.rs:150-166,261-275` initializes `Some(rb_search::ABSTAIN_THRESHOLD)` but the builder treats `None` as **off**, also discarding non-finite input. Bind does not validate this field independently. Both transports can agree and both be wrong.
- `rb-search/src/rank.rs:39-75` defines the 0.18 admission floor and 0.22 top bar. `rb-engine/src/engine.rs:874-1066` applies separate source-aware floors (including 0.15 for durable keyword evidence), then the Linear bar. A gate refusal sets `BelowThreshold` early, bypassing the later degraded-first choice promised in `rb-types/src/abstention.rs:35-38`.

### Hindsight evidence

Under `../hindsight/hindsight-api-slim/`, `hindsight_api/config.py:1606-1613` supplies 0.3 semantic and 0.0 keyword defaults. `hindsight_api/engine/memories/pg/recall.py:99-104` checks for absence explicitly; zero survives. `engine/memory_engine.py:10305-10316,11480-11510` rejects inappropriate rank-position floors, skips them after incompatible failover, and intentionally has no default final floor on uncalibrated scores. `tests/test_recall_min_score.py:55-85,121-153,188-209` contrasts real seeded retrieval with absence, a mid-cut, total rejection and provider changes. Adopt the distinction and contrasting outcomes. Those are per-arm or per-hit filters, not a calibrated whole-answer refusal; importing their numbers, no-default policy or failover logic would change Rusty Brain's ranking contract.

## Goals / Non-Goals

**Goals:** Make a missing user setting equivalent to constructing a default engine; accept deliberate enable/disable, reject invalid values before side effects, and keep refusal meaning consistent through the consuming clients.

**Non-goals:** No recalibration, retrieval improvements, changed fusion defaults, remote inference, new runtime dependency, environment option, HTTP request override, storage change or new wire field. Do not change the direct engine setter used by experiments, or require HTTP to adopt UDS-only repository probing.

## Decisions

1. **Validate before narrowing and before admission.** Keep `SearchFileConfig`, `EffectiveConfig` and `DaemonConfig` as `Option<f32>`. Extract `rb_config::validate_abstain_threshold(value: f64) -> rb_types::Result<()>` beside `validate_http_bind`. Reject non-finite, outside `[0,1]` and positive values narrowing to zero; error names `[search] abstain_threshold`. Check numeric values in the already parsed TOML table before conversion to the typed config (e.g. `1.00000001` must not round to 1.0). Preserve normal parsing errors and file context for wrong types or malformed TOML. Reuse the validator on supplied typed values in `EffectiveConfig::resolve` and at the start of `Daemon::bind_inner`, before preparing paths, accepting a model change or binding either socket. Never rely on builder sanitization or unknown-key warnings for validation. No new config representation or parser.
2. **Resolve the meaning of absence once.** In `rb-daemon/src/server.rs`, add a crate-private `configured_engine(store: StoreHandle, embedder: SharedEmbedder, namespace: Namespace, fusion: rb_engine::FusionMode, threshold: Option<f32>, gate: rb_types::WriteGateConfig) -> MemoryEngine<StoreHandle, SharedEmbedder>`. Construct the base with fusion and write gate. For `None`, return it untouched; for `Some(0.0)` call `with_abstain_threshold(None)`; otherwise call it with the validated positive override. Use this one constructor from `handle_connection` and HTTP `process_request`; keep per-connection Git provider, optional enrichment, namespace resolution, peer identity and HTTP write quarantine in their current callers. This avoids a second threshold constant or importing `rb-search` into the daemon. Changing the low-level builder's `None` semantics would silently enable the gate for existing direct callers. Duplicating conditional logic in both transports invites drift.
3. **Choose the empty reason after gating.** Keep the existing strict `<` comparison, top-only scaling, ordering, all-or-nothing clear, selection, annotation and access tracking. If empty and degraded, always assign `DegradedBackend`, including after a gate clear. Otherwise retain the existing healthy gate, filter, no-candidate and floor outcomes. A served fallback keeps `degraded=true`, no abstention. Never change scores or invent a second retrieval attempt.
4. **Use the existing response.** `rb-daemon/src/server.rs:2250-2271`, `rb-proto/src/messages.rs:553-576` and `client.rs:734-742` already carry results, degradation, reason and optional audit. CLI `rusty-brain/src/run.rs:572-588` and `output.rs:12-44` use reason-specific text or `{abstained,results:[]}` versus a hit array. MCP `rb-mcp/src/proxy.rs:570-639` carries structured reason and warning. `rb-agents/src/daemon.rs:413-430` retains the reason but drops the flag. In `rb-hooks/src/capture.rs:1044-1069` avoid the contradictory blanket instruction to treat the corpus as not covering the topic after `degraded_backend`; retain untrusted framing, no invented matches and retry advice. Preserve current corrections, access semantics and evidence disclosures on served results.

## Risks / Trade-offs

- **Accidental broad disablement in tests** → `rb-daemon/tests/daemon_e2e.rs:29-56` intentionally sets zero. Leave that mechanics fixture explicit; parameterize the real `http_e2e.rs:43-94,296-345` harness for the production matrix, not a second mock daemon. A healthy strong-only parity test cannot detect two disabled listeners.
- **Weak fixture filtered by another rule** → seed exactly one fresh eligible insight, importance 5, confidence 1.0, no lexical match, no neighbors. Use UDS `Remember` (HTTP writes are quarantined), controlled unit query/document vectors of cosine similarity 0.20. Before source priors the score is about `0.45 × 0.20 + 0.10 × 0.5 + 0.05 = 0.19` (`rb-search/src/weights.rs`, `rank.rs:148-190`); compare with scaled bars, not raw 0.22. Prove the same ID is served at zero and 0.18. Use similarity 1.0 for a strong vector-only control and similarity 0 for the floor control. A strict 1.0 bar rejects the strong vector-only hit. During outage use a keyword hit with 1.0 configured to force the overlap, then default to prove service.
- **Existing default fixtures may rely on the bug** → preserve strong positives and blocked negatives. For a mechanics-only consumer use a clearly eligible positive fixture rather than globally disabling the gate, removing evidence assertions or editing holdout labels.

## Migration Plan

Deploy by replacing and restarting the daemon. No migration or protocol bump. Explain omission, valid range and deliberate `0.0` opt-out in the existing README configuration example, `docs/ARCHITECTURE.md` and `docs/THREAT_MODEL.md`; distinguish a top-bar opt-out from the remaining floors. Downgrading restores the old omitted-setting bug; configure an explicit calibrated threshold before using an older daemon. Config changes do not update running connections automatically.

## Evaluation and acceptance

Before implementation record the real matrix on isolated SQLite, deterministic provider, fixed inputs and explicit namespace. In `rusty-brain/tests/config_e2e.rs` reuse isolated XDG and auto-start cleanup; for `serve` use the subprocess lifecycle of `tests/end_to_end.rs:37-64`. Seed a closed temporary store at offline dimension 512 with a known vector: obtain the real deterministic query unit vector `q`, normalize an orthogonal component `u` of a basis vector not parallel to `q`, store `0.2q + sqrt(0.96)u`. Use current model/input stamps, no jobs or credentials, no lexical overlap. This exercises actual config resolution without guessing hash similarity or replacing production ranking. Clear inherited selection, fusion, model-change and enrichment overrides; bound startup, reap each private daemon and isolate each case.

Record default vs explicit 0.22 vs zero vs positive low/high, invalid, RRF, filter, restricted and provider-fault controls per route. Require all spec scenarios, exact expected IDs/order/reasons and no access on rejection. At a fixed clock compare scores and annotations for served controls. Preserve the `rb-eval/tests/filtered_recall.rs` offline eligibility and reason checks and the existing direct engine controls; compare before/after abstention counts, false positives and strong misses, cold bind and warm p50/p95 on identical runs. No tuning on outcomes, no quality claim from synthetic vectors, no benchmark claim until measured.
