# OpenCode fixture status

## Evidence inventory

**OpenCode 1.17.5**, headless `run --format json`, Darwin 25.5.0, 2026-06-23. The historical recorder explicitly referenced `.opencode/plugin/fixture-logger.mjs` from `opencode.json`. It used the operator's real configuration and history. This is **not** an isolated producer recipe, proof of standalone plugin discovery, or an installer. The old sanitizer replaced home paths (including slash-stripped forms) with `/Users/user` or `Users/user` and scrubbed known secret patterns.

| File | Source and limitations |
|---|---|
| `session_created.json` | Logger projection of a generic event. `properties` retained, `sessionID` and `directory` lifted to the top level. Not the original callback argument. |
| `session_idle.json` | First flattened idle only. Session ID but no directory. Repeated arguments and ordering relative to tools were not retained. |
| `tool_execute_after.json` | First dedicated tool-after projection: Bash input and output **merged**. `args.workdir` is not an authoritative host project directory. |
| `tool_execute_after_apply_patch.json` | **Derived from `result.jsonl:10`**, not a captured tool-after callback. Exercises V4A parsing only. No project directory. |
| `result.jsonl` | Historical sanitized CLI output, including a non-JSON first line, steps, tool results and text. Not a callback log or user-turn stream. |
| `terminus.json` | Legacy `fired: 2`, `turns: 14`, verdict **ambiguous**. Fourteen output lines are not fourteen turns. No terminal event proven. |

No complete original argument stream, verified project binding across callbacks, deletion, compaction, session exit, prompt consumption or complete lookup result was recorded. Offline directory-bound adapter replay can exercise idle as a retaining checkpoint; it is not a native bridge. No demonstrated standalone load-once, unload, restart, removal or model-context delivery. Installation remains deferred. Do not register the offline collector as an integration.

## Offline staging

Accept only externally supplied reviewed and sanitized exports from an authorized, isolated synthetic project: no inference, personal profile, credentials, trust bypass, telemetry or real history. Use the [export format and review procedure](../../../../../scripts/fixtures/opencode-logger/README.md). Supply original argument arrays, not the historical projections. Use a fresh external destination:

```sh
bash scripts/record-agent-fixtures.sh --stage "$EXPORT" --agent opencode --out-dir "$SCRATCH/opencode-v1"
```

Before qualifying a build and mode, verify the exact discovery path and configuration, single load, unload and restart, and session/project ownership throughout. Review at least **two independent complete native sessions** with multiple actual user turns each, repeated idle, later tool activity, natural exit, resume and cancellation controls. Verify a separate independently triggered compaction trace with timing and continued work; `session.compacted` alone is not pre-compaction proof. Require offline replay through the shipping path and independent observation of an attributable prompt and its consumption in model context for retrieval. Missing or contradictory evidence keeps the respective operation blocked.
