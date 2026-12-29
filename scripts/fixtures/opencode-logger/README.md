# Offline fixture staging (Codex and OpenCode)

`plugin.js` is an **offline** OpenCode callback collector, not a production plugin or a host launcher. Its default export takes `{emit}` from a disposable harness. Provide a synchronous in-memory sink that immediately snapshots each row in order, e.g. `emit: row => rows.push(JSON.stringify(row))`. Supply only reviewed synthetic-project inputs. It does not load itself, register a host path, read history or write logs. Running the collector on synthetic inputs cannot establish native provenance.

The collector forwards only `session.created`, `session.idle`, `session.compacted` and `session.deleted` from the generic `event` stream. It skips unrelated or malformed event envelopes before they reach the sink. It keeps the entire original `event` argument and both dedicated `tool.execute.after` arguments in arrival order, including repetitions. Staging still validates every exported row.

## Stage one session

Use `bash scripts/record-agent-fixtures.sh --stage "$EXPORT" --agent opencode --out-dir "$SCRATCH/opencode-v1"` (or `--agent codex` with its own directory). Supply a regular UTF-8 JSON file, at most 8 MiB and 10,000 records. Choose a **new** directory under a private existing parent outside the checkout. Never point the recorder at personal data or an installed host. The former live and trust modes are unavailable. `--self-test` and `--dry-run --agent all` exercise only offline layouts.

Example **synthetic control**, not a recording:

```json
{
  "fixture_version": 1, "agent": "opencode", "host_version": "1.2.3",
  "mode": "headless", "date": "2026-12-01", "platform": "Darwin-25.5.0",
  "configuration": "fixture-config-1", "reproduction": "fixture-case-1",
  "source": "synthetic", "authorized": true, "isolated": true,
  "reviewed": true, "sanitized": true, "producer_exit": 0,
  "consumer": "unobserved", "missing": ["prompt", "compaction"],
  "records": [
    {"marker":"user_turn","session":"s","turn":"t1"},
    {"callback":"tool.execute.after","args":[{"tool":"bash","sessionID":"s","args":{}},{"output":"<redacted>"}]},
    {"callback":"event","args":[{"event":{"type":"session.idle","properties":{"sessionID":"s"}}}]},
    {"marker":"exit","session":"s"}
  ]
}
```

- Keep `source: "synthetic"` for simulations. `native` requires original callback argument shapes from an **authorized, isolated** producer on a synthetic project, without credentials, personal history, model calls, trust bypass or telemetry. Never reconstruct callbacks from projections or CLI output. Only attest to actual review and successful production. Use non-sensitive, stable identifiers for metadata, sessions and turns. Record the exact build, hook/plugin configuration, consumer observations, missing events, sanitization and reproduction notes under the matching labels in the reviewed fixture README.
- Keep one session per export in original arrival order. Include every repetition. Codex rows use `{"callback":"stdin","args":[<original hook object>]}`. Include `start`, `resume`, `cancel`, `exit`, `compaction` markers with `session` only where observed. Assign a unique `turn` per observed user submission, not per tool, output line or idle. Optional `{"result":<CLI output object>}` rows stay distinct from callbacks; unknown or failed results are rejected. Missing markers stay unknown.
- Sanitize **before** export, including object keys, identifiers and metadata. Substitute stable `/fixture/...` project paths. No private prompts, successful tool bodies, reasoning, transcript text or secrets. The additional staging scrub retains structure, scalar identifiers and synthetic project roots, replacing other strings. Review the staged values again; do not use redacted leaves as replay proof.

`timeline.jsonl` preserves ordered argument shapes, results and markers. `projections.jsonl` holds only callback projections in callback order. `terminus.json` counts observed Stop or idle and explicit user markers only (`null` if absent); verdict stays `ambiguous`. `manifest.json` contains the supplied provenance, not an authenticity check. On any failure discard the incomplete staging directory; never merge it into an existing version.

Staging does **not** publish or qualify anything. Review independently against the [Codex](../../../crates/rb-hooks/tests/fixtures/codex/README.md) or [OpenCode](../../../crates/rb-hooks/tests/fixtures/opencode/README.md) evidence gates, then replay through the shipping path before accepting a new version. If any required observation is unavailable, leave that operation blocked.
