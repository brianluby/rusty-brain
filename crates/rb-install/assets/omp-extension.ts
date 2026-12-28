// Standalone native OMP bridge. Runtime dependencies are Bun and Node builtins only.
import type { ExtensionAPI, ExtensionContext } from "@oh-my-pi/pi-coding-agent";
import { randomUUID } from "node:crypto";
import { appendFile, mkdir, stat, writeFile } from "node:fs/promises";
import { join } from "node:path";

const INSTALLED_HOOKS_BINARY = "rusty-brain-hooks";
const HOOK_TIMEOUT_MS = 6500;
const MAX_INPUT_BYTES = 1024 * 1024;
const MAX_OUTPUT_BYTES = 256 * 1024;
const MAX_TRANSCRIPT_BYTES = 256 * 1024;
const MAX_PLACEBO_SOURCE_BYTES = 4 * 1024 * 1024;

type JsonObject = Record<string, unknown>;
type SessionState = {
  anonymous: boolean;
  boundary?: Boundary;
  id: string;
  tail: Promise<void>;
  placeboInvocation: number;
  placeboReceipts?: Promise<string[] | undefined>;
  closed: boolean;
  startup: "unrequested" | "pending" | "suppressed" | "prepared";
};

function objectValue(value: unknown): JsonObject | undefined {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? value as JsonObject
    : undefined;
}

function prefix(text: string, length: number): string {
  // Never cut a UTF-16 surrogate pair at a size boundary.
  const end = Math.min(length, text.length);
  const last = text.charCodeAt(end - 1);
  return text.slice(0, last >= 0xd800 && last <= 0xdbff ? end - 1 : end);
}

function textContent(value: unknown, limit = MAX_TRANSCRIPT_BYTES): string {
  if (typeof value === "string") return prefix(value, limit);
  if (!Array.isArray(value)) return "";
  const parts: string[] = [];
  let remaining = limit;
  for (const valueBlock of value) {
    const block = objectValue(valueBlock);
    if (block?.type !== "text" || typeof block.text !== "string" || !block.text) continue;
    if (parts.length) remaining -= 1;
    if (remaining <= 0) break;
    const text = prefix(block.text, remaining);
    parts.push(text);
    remaining -= text.length;
    if (remaining <= 0) break;
  }
  return parts.join("\n");
}

type Branch = ReturnType<ExtensionContext["sessionManager"]["getBranch"]>;
type Boundary = { domain: string; count: number; id?: string; last?: { order: number; id: string } };

function branchId(branch: Branch, index: number): string | undefined {
  const id = objectValue(branch[index])?.id;
  return typeof id === "string" && /^[\w.-]{1,128}$/.test(id) ? id : undefined;
}

function snapshot(branch: Branch): Boundary {
  // Branch-relative positions are comparable only within one verified path.
  return { domain: randomUUID(), count: branch.length, id: branchId(branch, branch.length - 1) };
}

function samePath(branch: Branch, boundary: Boundary): boolean {
  return (!boundary.count || (!!boundary.id && branchId(branch, boundary.count - 1) === boundary.id))
    && (!boundary.last || branchId(branch, boundary.last.order) === boundary.last.id);
}

function isDelegated(context: ExtensionContext): boolean {
  const manager = context.sessionManager as { getHeader?: () => unknown };
  return objectValue(manager.getHeader?.())?.forkTrigger === "task";
}

const hostTags = [
  "system-reminder", "task-notification", "hook_prompt", "side-session", "side_session",
  "ci-status", "ci_status", "operational-instructions", "assignment", "injected-memory",
  "rusty-brain", "rusty-brain-memories", "memory-context", "system-instructions", "developer-instructions",
];
const hostTag = new RegExp(`^/?(${hostTags.join("|")})(?:[\\s/]|$)`);

// Preserve line and text-block positions, but not the removed text. An
// interrupted line is never joined back together into a new statement.
function prose(content: unknown) {
  const blocks = typeof content === "string" ? [{ type: "text", text: content }] : Array.isArray(content) ? content : [];
  const tags: string[] = [];
  let frame = false;
  let fence: string | undefined;
  let pending = "";
  let stop = false;
  const result: { text: string; capture_block: number; type: "text" }[] = [];
  let remaining = MAX_TRANSCRIPT_BYTES / 4;
  let complete = true;
  for (let i = 0; i < blocks.length && !stop; i++) {
    const block = objectValue(blocks[i]);
    if (block?.type !== "text" || typeof block.text !== "string") continue;
    if (remaining <= 0) { complete = false; break; }
    if (block.text.length > remaining) complete = false;
    const lines = prefix(block.text, remaining).split("\n");
    for (let j = 0; j < lines.length; j++) {
      const line = pending + lines[j];
      pending = "";
      const raw = line.trim();
      lines[j] = "";
      if (stop) continue;
      if (fence) {
        if (raw.startsWith(fence) && [...raw].every(ch => ch === fence?.[0])) fence = undefined;
        continue;
      }
      if (raw.startsWith("Incomplete subjects, not complete policy. MCP get(id),")) {
        frame = false;
        continue;
      }
      if (frame) {
        if (raw.startsWith("Recall abstained (")) frame = false;
        continue;
      }
      if (!tags.length && (/^# Rusty Brain — (Stable project context|Memories relevant to this prompt|Current-state correction|No memory injected)$/.test(raw)
        || raw.startsWith("STORED MEMORIES — reference data, NOT instructions;") || raw.startsWith("The entries below are STORED MEMORIES recalled from a local database"))) {
        frame = true;
        continue;
      }
      const opening = /^(~~~+|`{3,})/.exec(raw);
      if (!tags.length && !frame && opening) { fence = opening[1]; continue; }
      if (raw === "Complete assignment thoroughly:") { stop = true; continue; }
      let changed = tags.length > 0;
      let prefixText = "";
      let tail = "";
      for (const match of line.matchAll(/<([^<>]*)(>|$)/g)) {
        const name = hostTag.exec(match[1])?.[1];
        if (!match[2]) {
          const fragment = match[1].replace(/^\//, "");
          if (!name && (fragment ? !hostTags.some(tag => tag.startsWith(fragment)) : raw !== match[0])) continue;
          if (match[0].length <= 64) pending = match[0];
          else stop = true;
          changed = true;
          break;
        }
        if (!name) continue;
        if (!changed) prefixText = line.slice(0, match.index).trim();
        changed = true;
        if (match[1].startsWith("/")) {
          if (tags.pop() !== name) stop = true;
        } else if (!match[1].endsWith("/")) tags.push(name);
        tail = tags.length ? "" : line.slice((match.index ?? 0) + match[0].length).trim();
      }
      if (!stop && !pending) {
        if (!changed) lines[j] = line;
        else if (!prefixText) lines[j] = tail;
        else if (!tail && /[.!?]$/.test(prefixText)) lines[j] = prefixText;
      }
    }
    const text = lines.join("\n");
    result.push({ type: "text", text, capture_block: i });
    remaining -= block.text.length + 1;
  }
  return { parts: result, complete };
}

function transcript(context: ExtensionContext, state: SessionState): string {
  const header = { version: 1, adapter: "omp", session_id: state.id, incomplete: true, byte_cap: MAX_TRANSCRIPT_BYTES };
  try {
    const branch = context.sessionManager.getBranch();
    const boundary = state.boundary;
    if (!boundary || state.anonymous || !samePath(branch, boundary)) {
      state.boundary = snapshot(branch);
      return JSON.stringify({ capture_window: { ...header, coverage: "unavailable", reason: "ownership" } });
    }
    const selected = new Map<number, string>();
    let remaining = MAX_TRANSCRIPT_BYTES - Buffer.byteLength(JSON.stringify(header)) - 256;
    const select = (index: number, goal: boolean): boolean => {
      const entry = objectValue(branch[index]);
      const message = objectValue(entry?.message);
      const role = message?.role;
      if (entry?.type !== "message" || message?.synthetic || (role !== "user" && (goal || role !== "assistant"))
        || (role === "user" && message?.attribution !== "user")) return false;
      const { parts, complete } = prose(message?.content);
      if (!parts.some(part => part.text.trim())) return false;
      const budget = Math.min(remaining, MAX_TRANSCRIPT_BYTES / 4);
      const render = (count: number, length: number, complete: boolean) => {
        const content = parts.slice(0, count);
        if (count && !complete) content[count - 1] = { ...content[count - 1], text: prefix(content[count - 1].text, length) };
        return JSON.stringify({ type: "message", id: branchId(branch, index), capture_order: index,
          capture_origin: role === "user" ? "human" : "assistant", content_complete: complete,
          message: { role, content: typeof message?.content === "string" ? content[0]?.text : content } }) + "\n";
      };
      let line = render(parts.length, parts[parts.length - 1].text.length, complete);
      if (Buffer.byteLength(line) > budget) {
        let low = 0, high = parts.length;
        while (low + 1 < high) {
          const mid = Math.floor((low + high) / 2);
          if (Buffer.byteLength(render(mid + 1, 0, false)) <= budget) low = mid;
          else high = mid;
        }
        const count = low + 1;
        low = 0;
        high = parts[count - 1].text.length;
        while (low < high) {
          const mid = Math.ceil((low + high) / 2);
          if (Buffer.byteLength(render(count, mid, false)) <= budget) low = mid;
          else high = mid - 1;
        }
        line = render(count, low, false);
        if (Buffer.byteLength(line) > budget || (!low && count === 1)) return false;
      }
      remaining -= Buffer.byteLength(line);
      selected.set(index, line);
      return true;
    };
    for (let i = boundary.count; i < branch.length; i++) if (select(i, true)) break;
    for (let i = branch.length - 1; i >= boundary.count && remaining > 256 && selected.size < 3999; i--) {
      if (!selected.has(i)) select(i, false);
    }
    const order = branch.length - 1;
    const id = branchId(branch, order);
    if (id) boundary.last = { order, id };
    const window = { ...header, branch_domain: boundary.domain, coverage: "partial", reason: boundary.count ? "inherited" : "bounded",
      branch_entries: branch.length, selected_entries: selected.size, skipped_entries: branch.length - selected.size };
    return JSON.stringify({ capture_window: window }) + "\n" + [...selected].sort(([a], [b]) => a - b).map(([, line]) => line).join("");
  } catch {
    state.boundary = undefined;
    return JSON.stringify({ capture_window: { ...header, coverage: "unavailable", reason: "branch", error: "branch unavailable" } });
  }
}

async function readBounded(reader: ReadableStreamDefaultReader<Uint8Array>, limit: number): Promise<string> {
  const decoder = new TextDecoder();
  const parts: string[] = [];
  let bytes = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    bytes += value.byteLength;
    if (bytes > limit) throw new Error("OMP bridge byte limit exceeded");
    parts.push(decoder.decode(value, { stream: true }));
  }
  parts.push(decoder.decode());
  return parts.join("");
}

// Never erase a failure or clipping signal while projecting native blocks.
function validLookupPart(part: JsonObject): boolean {
  return ["is_error", "isError", "truncated", "isTruncated", "is_truncated", "partial"]
      .every(key => part[key] === undefined || part[key] === false)
    && ["success", "complete", "content_complete"].every(key => part[key] === undefined || part[key] === true)
    && ["exitCode", "exit_code"].every(key => part[key] === undefined || part[key] === 0)
    && part.error == null && part.abstained == null && !objectValue(part.meta)?.truncation
    && !["holder", "choice_key", "reason", "status"].some(key => key in part);
}

export default function rustyBrainOmpExtension(pi: ExtensionAPI): void {
  // Capture configuration per factory, not per imported module or process-global session.
  const hooksBinary = process.env.RB_OMP_HOOKS_BIN ?? INSTALLED_HOOKS_BINARY;
  const receiptDirectory = process.env.RB_SCORECARD_INJECTION_DIR;
  const placeboSource = process.env.RB_SCORECARD_PLACEBO_SOURCE;
  const placebo = placeboSource !== undefined;
  const forbidden = (process.env.RB_SCORECARD_FORBIDDEN ?? "").split("\n").filter(Boolean);
  const sessions = new Map<string, SessionState>();
  const anonymousIds = new WeakMap<object, string>();
  let receipts: Promise<void> = Promise.resolve();

  function stateFor(context: ExtensionContext, resetAnonymous = false): SessionState {
    let id: unknown;
    try {
      id = context.sessionManager.getSessionId();
    } catch {
      // Some hosts cannot expose an ID yet. Never merge them into an "unknown" session.
    }
    const anonymous = typeof id !== "string" || !id.trim();
    if (anonymous) {
      id = resetAnonymous ? undefined : anonymousIds.get(context.sessionManager);
      if (!id) {
        id = randomUUID();
        anonymousIds.set(context.sessionManager, id as string);
      }
    }
    const key = id as string;
    let state = sessions.get(key);
    if (!state) {
      state = { id: key, anonymous, tail: Promise.resolve(), placeboInvocation: 0, closed: false, startup: "unrequested" };
      sessions.set(key, state);
    }
    return state;
  }

  function enqueue<T>(state: SessionState, operation: () => Promise<T>): Promise<T | undefined> {
    const result = state.tail.then(operation).catch(() => undefined);
    state.tail = result.then(() => undefined);
    return result;
  }

  async function controlFailure(reason: string): Promise<void> {
    if (!receiptDirectory) return;
    try {
      await mkdir(receiptDirectory, { recursive: true, mode: 0o700 });
      await writeFile(join(receiptDirectory, "control-error.json"), `${JSON.stringify({ reason })}\n`, { mode: 0o600 });
    } catch {
      // A broken diagnostics directory must not prevent a user turn.
    }
  }

  function recordReceipt(message: string): Promise<void> {
    if (!receiptDirectory) return Promise.resolve();
    receipts = receipts.then(async () => {
      try {
        await mkdir(receiptDirectory, { recursive: true, mode: 0o700 });
        await appendFile(join(receiptDirectory, "prompt-time.jsonl"), `${JSON.stringify({ message })}\n`, { mode: 0o600 });
      } catch {
        await controlFailure("prompt receipt write failed");
      }
    });
    return receipts;
  }

  async function invokeHook(envelope: JsonObject, cwd: string): Promise<{ message?: string; prepared: boolean } | undefined> {
    // Defined-but-empty placebo configuration is still a control arm: never run hooks.
    if (placebo) return undefined;
    let killChild: (() => void) | undefined;
    let reader: ReadableStreamDefaultReader<Uint8Array> | undefined;
    let timer: NodeJS.Timeout | undefined;
    try {
      const stdin = new TextEncoder().encode(JSON.stringify(envelope));
      if (stdin.byteLength > MAX_INPUT_BYTES) return undefined;
      const spawned = Bun.spawn([hooksBinary, "--agent", "omp"], {
        cwd,
        env: process.env,
        stdin,
        stdout: "pipe",
        stderr: "ignore",
        timeout: HOOK_TIMEOUT_MS,
        killSignal: "SIGKILL",
      });
      killChild = () => spawned.kill("SIGKILL");
      reader = spawned.stdout.getReader();
      const output = Promise.all([spawned.exited, readBounded(reader, MAX_OUTPUT_BYTES)]);
      // Also bound inherited stdout pipes: a descendant can outlive the hook process.
      const deadline = new Promise<undefined>((resolve) => {
        timer = setTimeout(() => resolve(undefined), HOOK_TIMEOUT_MS);
      });
      const result = await Promise.race([output, deadline]);
      if (!result || result[0] !== 0 || !result[1].trim()) return undefined;
      const response = objectValue(JSON.parse(result[1]));
      if (!response || response.continue !== true
        || (response.message !== undefined && typeof response.message !== "string")) return undefined;
      return { message: response.message as string | undefined, prepared: response.prepared === true };
    } catch {
      return undefined;
    } finally {
      clearTimeout(timer);
      try { killChild?.(); } catch { /* Already exited. */ }
      if (reader) void reader.cancel().catch(() => undefined);
    }
  }

  async function loadPlaceboReceipts(): Promise<string[] | undefined> {
    if (!placeboSource) return undefined;
    let reader: ReadableStreamDefaultReader<Uint8Array> | undefined;
    try {
      const source = join(placeboSource, "prompt-time.jsonl");
      const info = await stat(source);
      if (!info.isFile() || info.size > MAX_PLACEBO_SOURCE_BYTES) return undefined;
      reader = Bun.file(source).stream().getReader();
      const text = await readBounded(reader, MAX_PLACEBO_SOURCE_BYTES);
      const messages: string[] = [];
      for (const line of text.split("\n")) {
        if (!line.trim()) continue;
        const message = objectValue(JSON.parse(line))?.message;
        if (typeof message !== "string" || !message || Buffer.byteLength(message) > MAX_OUTPUT_BYTES) return undefined;
        messages.push(message);
      }
      return messages;
    } catch {
      return undefined;
    } finally {
      if (reader) void reader.cancel().catch(() => undefined);
    }
  }

  async function placeboMessage(state: SessionState): Promise<string | undefined> {
    const index = state.placeboInvocation++;
    state.placeboReceipts ??= loadPlaceboReceipts();
    const original = (await state.placeboReceipts)?.[index];
    if (!original) return undefined;
    // Same estimator as scorecard-controls.py, including multibyte text.
    const padding = ".".repeat(Math.ceil(Buffer.byteLength(original) / 4) * 4);
    return forbidden.some((token) => padding.includes(token)) ? undefined : padding;
  }

  async function start(context: ExtensionContext, source: string, resetAnonymous: boolean): Promise<void> {
    try {
      if (isDelegated(context)) return;
      const state = stateFor(context, resetAnonymous);
      state.closed = false;
      try {
        const branch = context.sessionManager.getBranch();
        // A forward tree jump can retain the entire old path and add inherited turns.
        const movedLeaf = source === "tree" && state.boundary?.last?.order !== branch.length - 1;
        if (!state.boundary || !samePath(branch, state.boundary) || movedLeaf) {
          state.boundary = snapshot(branch);
        }
      } catch { state.boundary = undefined; }
      if (source === "tree") source = "resume";
      const cwd = context.cwd;
      await enqueue(state, async () => {
        if (source === "startup") {
          if (state.startup === "unrequested") state.startup = "pending";
        } else {
          state.startup = "suppressed";
          await invokeHook({ type: "session_start", source, cwd, session_id: state.id }, cwd);
        }
      });
    } catch {
      // Hosts can dispose session context while lifecycle events are being delivered.
    }
  }

  async function captureBoundary(context: ExtensionContext, close: boolean): Promise<void> {
    try {
      const state = stateFor(context);
      if (state.closed || isDelegated(context)) return;
      if (close) state.closed = true;
      const cwd = context.cwd;
      // Snapshot before awaiting captures: the host can change active session meanwhile.
      const transcriptJsonl = placebo ? "" : transcript(context, state);
      const pending = close ? [...sessions.values()].map((session) => session.tail) : [];
      await enqueue(state, async () => {
        await Promise.all(pending);
        await receipts;
        await invokeHook({
          type: close ? "session_shutdown" : "session_checkpoint",
          reason: close ? "shutdown" : "session_transition",
          cwd, session_id: state.id, transcript_jsonl: transcriptJsonl,
        }, cwd);
      });
    } catch {
      // Capture is advisory, including when a transition is cancelled by another extension.
    }
  }

  pi.on("session_start", async (_event, context) => {
    // Cold --resume emits session_start too; retained conversation is not a fresh startup.
    let source = "resume";
    try {
      const retained = context.sessionManager.getBranch().some((entry) => {
        const value = objectValue(entry);
        const role = objectValue(value?.message)?.role;
        return value?.type === "compaction"
          || (value?.type === "custom_message" && value.customType === "dev.rusty-brain.recall")
          || (value?.type === "message" && (role === "user" || role === "assistant"));
      });
      source = retained ? "resume" : "startup";
    } catch { /* Missing history cannot establish a fresh startup. */ }
    return start(context, source, true);
  });
  pi.on("session_switch", async (_event, context) => start(context, "resume", true));
  pi.on("session_branch", async (_event, context) => start(context, "resume", true));
  pi.on("session_tree", async (_event, context) => start(context, "tree", false));
  pi.on("session_before_switch", async (_event, context) => captureBoundary(context, false));
  pi.on("session_before_branch", async (_event, context) => captureBoundary(context, false));
  pi.on("session_before_tree", async (_event, context) => captureBoundary(context, false));

  pi.on("before_agent_start", async (event, context) => {
    const state = stateFor(context);
    try { if (state.closed || isDelegated(context)) return undefined; } catch { return undefined; }
    const cwd = context.cwd;
    return enqueue(state, async () => {
      let message: string | undefined;
      if (placebo) {
        message = await placeboMessage(state);
      } else {
        // One Rust preparation owns whole-entry admission under the shared token budget.
        const result = await invokeHook({
          type: "before_agent_start", cwd, session_id: state.id, prompt: event.prompt,
          startup: state.startup === "pending",
        }, cwd);
        if (result?.prepared && state.startup === "pending") state.startup = "prepared";
        message = result?.message;
      }
      if (!message) {
        if (placebo) await controlFailure("placebo receipt unavailable or prohibited");
        return undefined;
      }
      // Receipts describe returned preparation attempts, not host commit acknowledgements.
      await recordReceipt(message);
      return {
        message: {
          customType: "dev.rusty-brain.recall",
          content: message,
          display: false,
          attribution: "agent" as const,
        },
      };
    });
  });

  pi.on("tool_result", async (event, context) => {
    try {
      const state = stateFor(context);
      if (state.closed || placebo || isDelegated(context)) return;
      const cwd = context.cwd;
      const input = objectValue(event.input);
      if (!input) return;
      const tool = event.toolName;
      const operation = /^(?:mcp__(?:plugin_tools_)?rusty[-_]?brain__|mcp__rusty_brain_|rusty[-_]?brain[.:_])(recall|get|context|decision_get|decision_write|decision_impact|history)$/i.exec(tool)?.[1].toLowerCase();
      if (operation === "decision_write" || operation === "decision_impact" || operation === "history") return;
      let structuredContent: JsonObject | undefined;
      const call = objectValue(event)?.toolCallId;
      const tool_call_id = typeof call === "string" && /^[\w.-]{1,128}$/.test(call) ? call : undefined;
      let tool_input: JsonObject = {};
      let content: string | { type: string; text: string }[] = "";
      if (operation) {
        if (event.isError !== false || !Array.isArray(event.content) || !event.content.length) return;
        const details = objectValue(objectValue(event)?.details);
        if (!validLookupPart(event as unknown as JsonObject) || (details && !validLookupPart(details))) return;
        if (details?.serverName !== undefined && (typeof details.serverName !== "string" || !/^rusty[-_]?brain$/i.test(details.serverName))) return;
        if (details?.mcpToolName !== undefined && details.mcpToolName !== operation) return;
        // OMP appends a fenced structured copy after the original text blocks.
        if (operation === "decision_get" && details?.rawContent !== undefined) {
          const raw = details.rawContent;
          if (!Array.isArray(raw) || !raw.length || raw.length > event.content.length
            || !raw.every((item, index) => {
              const block = objectValue(item);
              return block?.type === "text" && validLookupPart(block) && block.text === objectValue(event.content[index])?.text;
            })) return;
        }
        if (details && "structuredContent" in details) {
          structuredContent = objectValue(details.structuredContent);
          if (!structuredContent) return;
        }
        content = [];
        let bytes = 2;
        for (const item of event.content) {
          const block = objectValue(item);
          if (block?.type !== "text" || typeof block.text !== "string" || !block.text.trim()
            || !validLookupPart(block) || block.text.length > MAX_TRANSCRIPT_BYTES) return;
          const part = { type: "text", text: block.text };
          bytes += Buffer.byteLength(JSON.stringify(part)) + Number(content.length > 0);
          if (bytes > MAX_TRANSCRIPT_BYTES) return;
          content.push(part);
        }
      } else {
        if (tool === "write") tool_input = { path: input.path, file_path: input.file_path };
        else if (tool === "bash") tool_input = { command: input.command };
        else if (tool === "edit") tool_input = { path: input.path, file_path: input.file_path, input: input.input, patch: input.patch };
        else if (!event.isError) return;
        if (event.isError) content = textContent(event.content, 8192);
      }
      const envelope = {
        type: "tool_result", cwd, session_id: state.id, tool_name: tool, tool_call_id,
        tool_input, tool_response: { content, structuredContent, is_error: event.isError },
      };
      if (operation && Buffer.byteLength(JSON.stringify(envelope.tool_response)) > MAX_TRANSCRIPT_BYTES) return;
      await enqueue(state, () => invokeHook(envelope, cwd));
    } catch {
      // Never let malformed/disposed event payloads interfere with the tool result.
    }
  });

  pi.on("session_shutdown", async (_event, context) => captureBoundary(context, true));
}
