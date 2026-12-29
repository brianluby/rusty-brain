# Codex fixture status

## Evidence inventory

| Evidence | Producer and transformation | What the consumer can tell |
|---|---|---|
| `post_tool_use_apply_patch.json` | Native `PostToolUse` stdin, **codex-cli 0.144.1**, headless `exec --json`, workspace-write, Darwin 25.5.0, 2026-07-12. Targeted scratch-project `.codex/hooks.json` stdin dump; recorder path replaced by `/private/tmp/rb-codex-capture`. | One `apply_patch` call. V4A is in `tool_input.command`; `tool_response` is plain text, not a structured success receipt. |
| `post_tool_use_apply_patch_multifile.json` | Same run, session and `turn_id`, distinct `tool_use_id`. Same native shape and path substitution. | One call adds `alpha.txt` **and** `beta.txt`. Offline patch parsing can recover both paths. Two calls do not prove two turns or a durable fold. |
| Failed lifecycle attempt (**0.142.0**, headless, Darwin 25.5.0, date not recorded) | Legacy recorder hit the trust gate. No callback captured; no result or terminus file in this set. | No cadence, successful run or absence of a particular subscribed callback can be inferred. |

The targeted run used a copied credential and a hook-trust bypass. These are **historical parser samples**, not a recipe or a qualifying new lifecycle set. The payloads also include `cwd`, model, permission mode and a transcript path; the path is not a grant to read history. There is no model-context observation, verified lookup, startup, shell, prompt, Stop, exit or PreCompact trace here. Stop remains a no-op. Conditional PreCompact routing does not prove delivery, timing or ordinary shutdown coverage.

## Offline staging

Use only a separately supplied **reviewed, sanitized** export from an authorized, isolated producer operating on a synthetic project. No inference, personal profile, credential copying, trust bypass, telemetry or real history. Do not repeat the historical recording. For the [export format and review procedure](../../../../../scripts/fixtures/opencode-logger/README.md), use `callback: "stdin"` and a one-element `args` array containing the complete hook JSON. The destination must be a new directory outside the checkout:

```sh
bash scripts/record-agent-fixtures.sh --stage "$EXPORT" --agent codex --out-dir "$SCRATCH/codex-v1"
```

Before qualifying Stop for any build and mode, review at least **two independent complete native sessions** with multiple actual user turns each, all repeated callbacks interleaved with explicit turn markers, later tools after candidate boundaries, natural exit, resume and cancellation controls. Distinguish a repeatable safe checkpoint from a once-only terminal signal with no later work. Require a separate independently triggered compaction trace with before/after timing and continued work. Check the exact hook configuration and replay the reviewed set through the shipping path. Require separate attributable prompt input and observed model-context consumption for retrieval; neither output lines nor displayed text qualify. Missing, conflicting or indistinguishable evidence leaves the operation blocked.
