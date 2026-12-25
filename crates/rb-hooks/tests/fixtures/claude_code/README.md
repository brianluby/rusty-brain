# Real Claude Code hook-event payload fixtures (W0.7 carryover / C3)

These are REAL hook-event payloads as Claude Code delivered them on a hook's
stdin — not hand-authored approximations. They are the ground truth the
`ClaudeCodeCli` adapter and the rb-hooks lifecycle tests parse, and the seed
set the W3.4 fixture harness expands on.

## Provenance

- **Claude Code version:** `2.1.175 (Claude Code)` (`claude --version`)
- **Captured:** 2026-06-12, macOS (Darwin 25.5.0)
- **Recording recipe:** a throwaway project under `/tmp/rb-w07-capture/proj`
  with a `.claude/settings.json` registering one `type: "command"` hook per
  event (`SessionStart`, `UserPromptSubmit`, `PostToolUse` matcher `*`,
  `Stop`, `SessionEnd`, `PreCompact`), each appending its raw stdin JSON plus
  a trailing newline to a per-event file (`cat >> $f; printf '\n' >> $f`).
  Then one short headless session from that directory:

  ```sh
  claude -p "Create a file named hello.txt containing exactly: hi" \
    --allowedTools "Write" --permission-mode acceptEdits \
    --setting-sources project --model haiku --max-budget-usd 1
  ```

  Each event fired exactly once; every file below is the verbatim single
  line captured for that event (plus the sanitization noted next).

## Sanitization (the ONLY edits)

| What | Recorded value | Committed value |
|---|---|---|
| Recording user's home dir inside `transcript_path` | `/Users/<real-username>` | `/Users/user` |

Everything else — field names, key order, incidental fields, the session
UUID, `tool_use_id`, `cwd` (a non-identifying `/tmp` path), timings — is
byte-faithful to what Claude Code emitted.

## Files

| File | Event | Notes |
|---|---|---|
| `session_start.json` | `SessionStart` | `source: "startup"`; no `permission_mode` field on this event |
| `user_prompt_submit.json` | `UserPromptSubmit` | carries `prompt`; unmodeled today (parses as `HookEvent::Other`) — W3.2 consumes it |
| `post_tool_use_write.json` | `PostToolUse` (Write) | `tool_response` is an OBJECT (`{"type":"create","filePath":...}`), not a string; also carries `tool_use_id`, `duration_ms` |
| `post_tool_use_mcp_recall.json`, `post_tool_use_mcp_get.json` | `PostToolUse` (MCP tool) | `tool_response` is a STRING of JSON; see the section below for the recording and the edits |
| `stop.json` | `Stop` | carries `stop_hook_active`, `last_assistant_message`, `background_tasks`, `session_crons` |
| `session_end.json` | `SessionEnd` | `reason: "other"` in `-p` (print) mode; unmodeled today (parses as `HookEvent::Other`) — W3.1 consumes it |

## Known absences

- **PreCompact:** did not fire — it needs a transcript long enough to
  trigger compaction, which a one-prompt headless session never reaches.
  Recording it stays open (W3.4); note the plan already records that
  auto-compact PreCompact arrives with empty `custom_instructions`.

## Ownership v1 (synthetic; not a recording)

`ownership-v1.synthetic.jsonl` is a hand-authored negative/positive parser
matrix, distinct from the recorded hook events above. Session `child` inherits
through the last foreign request marker. Its trailing ambiguous parent is
excluded until an explicit child request. Only the human queued task, local
storage decision and later local correction are owned. The correction alone
survives as a fact. Sidechain, meta, compact, attachment and foreign-session
records are synthetic controls, not proof of host delivery. Recorded Write
`tool_use_id` is now mapped to the bounded call handle, not a message ID.

## Fields present in real payloads that the adapter intentionally drops

`permission_mode`, `duration_ms`, `background_tasks`,
`session_crons` have no consumer in the plan and are not mapped onto
`HookContext`/`HookEvent`. `transcript_path` (every event) and
`stop_hook_active` (Stop) ARE parsed since W0.7-carryover landed, for W3.1.

## `post_tool_use_mcp_recall.json` and `post_tool_use_mcp_get.json`

Recorded separately from the files above, and edited more than they are.

- **Claude Code version:** `2.1.332`, the desktop app's session, 2026-11-30.
- **Recipe:** a temporary `PostToolUse` hook (matcher
  `mcp__rusty-brain__.*`) in `.claude/settings.local.json` appending its
  stdin to a file, added while a session was running in this repository; the
  session then called the rusty-brain MCP `recall`, `get` and `context`
  tools. The hook took effect without a restart and was removed afterwards.
  A headless `claude -p` run against a throwaway daemon, as in the recipe
  above, would give the same payloads from seeded data.
- **What they show:** for an MCP tool, `tool_response` is ONE STRING holding
  the tool's JSON text. It is not an object (as for `Write`) and not a list
  of `{"type":"text"}` blocks. The envelope also carries `mcp_server`,
  `prompt_id`, `effort` and `scratchpad_dir`, which the Write capture from
  2.1.175 does not have.

The session ran against a real store, so these are NOT byte-faithful. Edits:

| What | Committed value |
|---|---|
| Each memory's `content` and `summary` | one of two placeholder sentences |
| Each memory's `anchors` (7 to 10 real paths) | one entry, `src/ledger.rs` |
| Each memory's `keywords`, `origin_host`, `origin_user`, `namespace` | placeholders |
| `tool_input.query` of the recall | `billing ledger` |
| User name and repository name in `transcript_path`, `cwd`, `scratchpad_dir` | `user`, `example` |

Field names, key order, ids, timestamps, scores and every other value are as
recorded. Both payloads re-serialize byte-for-byte from their parsed form, so
the edits changed values only.

**`context` was not captured in a usable form.** Its result in that session
was 264,142 characters, over Claude Code's limit for a tool result, and the
hook received what the model received: a string starting `Error: result
(264,142 characters) exceeds maximum allowed tokens. Output has been saved
to ...`, with no memory ids in it. So an oversized result records no reads.
A `context` result under the limit has not been recorded; it is expected to
be the same string-of-JSON shape, and
`lookup_results_are_read_in_every_shape_a_harness_may_report` covers that
shape with an assembled value.
