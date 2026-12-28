import { afterEach, beforeEach, expect, test } from "bun:test";
import type { ExtensionAPI, ExtensionContext } from "@oh-my-pi/pi-coding-agent";
import { mkdtemp, mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import rustyBrainOmpExtension from "../scorecard-omp-extension.ts";

type JsonObject = Record<string, unknown>;
type Handler = (event: JsonObject, context: ExtensionContext) => unknown;
type FixtureRecord = { phase: string; envelope?: JsonObject; session_id?: string };
type CaptureWindow = {
  branch_domain?: string;
  incomplete: boolean;
  byte_cap: number;
  branch_entries?: number;
  selected_entries?: number;
  skipped_entries?: number;
  error?: string;
};
type CapturedMessage = {
  id?: string;
  capture_order: number;
  content_complete: boolean;
  message: { role: string; content: string };
};
const environmentKeys = [
  "RB_OMP_HOOKS_BIN", "RB_SCORECARD_INJECTION_DIR", "RB_SCORECARD_PLACEBO_SOURCE",
  "RB_SCORECARD_FORBIDDEN", "RB_OMP_FIXTURE_LOG",
  "RUSTY_BRAIN_NAMESPACE",
];
let directory: string;
let receipts: string;
let log: string;
let savedEnvironment: Record<string, string | undefined>;

beforeEach(async () => {
  savedEnvironment = Object.fromEntries(environmentKeys.map((key) => [key, process.env[key]]));
  for (const key of environmentKeys) delete process.env[key];
  directory = await mkdtemp(join(tmpdir(), "rb-omp-runtime-"));
  receipts = join(directory, "receipts");
  log = join(directory, "hook-events.jsonl");
  const fixture = await readFile(new URL("./fixtures/omp-hook.ts", import.meta.url), "utf8");
  const executable = join(directory, "fixture-hook.ts");
  await writeFile(executable, `#!${process.execPath}\n${fixture}`, { mode: 0o700 });
  process.env.RB_OMP_HOOKS_BIN = executable;
  process.env.RB_SCORECARD_INJECTION_DIR = receipts;
  process.env.RB_OMP_FIXTURE_LOG = log;
});

afterEach(async () => {
  for (const key of environmentKeys) {
    const value = savedEnvironment[key];
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  }
  await rm(directory, { recursive: true, force: true });
});

function host(initialId: unknown = "session-one", initialBranch: unknown[] = []) {
  const handlers = new Map<string, Handler>();
  let id = initialId;
  let branch = initialBranch;
  const context = {
    cwd: directory,
    sessionManager: { getSessionId: () => id, getBranch: () => branch },
  } as unknown as ExtensionContext;
  rustyBrainOmpExtension({
    on(name: string, handler: Handler) { handlers.set(name, handler); },
  } as unknown as ExtensionAPI);
  return {
    context,
    switchTo(nextId: unknown, nextBranch: unknown[] = []) { id = nextId; branch = nextBranch; },
    async emit(type: string, fields: JsonObject = {}) {
      const handler = handlers.get(type);
      if (!handler) throw new Error(`Missing OMP event handler: ${type}`);
      return await handler({ type, ...fields }, context);
    },
  };
}

function returnedMessage(result: unknown): string | undefined {
  if (typeof result !== "object" || result === null || !("message" in result)) return undefined;
  const message = result.message;
  if (typeof message !== "object" || message === null || !("content" in message)) return undefined;
  return typeof message.content === "string" ? message.content : undefined;
}

async function fixtureRecords(): Promise<FixtureRecord[]> {
  if (!await Bun.file(log).exists()) return [];
  return (await readFile(log, "utf8")).trim().split("\n").map((line) => JSON.parse(line) as FixtureRecord);
}

function capturedTranscript(value: unknown): { window: CaptureWindow; messages: CapturedMessage[] } {
  if (typeof value !== "string") throw new Error("Missing inline transcript");
  const [header, ...lines] = value.trim().split("\n");
  const record: { capture_window: CaptureWindow } = JSON.parse(header);
  return {
    window: record.capture_window,
    messages: lines.map((line) => JSON.parse(line) as CapturedMessage),
  };
}

async function receiptMessages(path = receipts): Promise<string[]> {
  const file = join(path, "prompt-time.jsonl");
  if (!await Bun.file(file).exists()) return [];
  return (await readFile(file, "utf8")).trim().split("\n")
    .map((line) => {
      const receipt: { message: string } = JSON.parse(line);
      return receipt.message;
    });
}

async function placeboSource(messages: string[]): Promise<string> {
  const source = join(directory, "source");
  await mkdir(source, { recursive: true });
  await writeFile(join(source, "prompt-time.jsonl"), messages.map((message) => `${JSON.stringify({ message })}\n`).join(""));
  return source;
}

const successfulTool = {
  toolName: "write", input: { path: "src/result.ts", content: "export const result = 1;" },
  content: [{ type: "text", text: "written" }], details: {}, isError: false,
};

test("returned prompt messages and appended receipts follow preparation order", async () => {
  const instance = host();
  await instance.emit("session_start");
  const returned: unknown[] = [];
  await Promise.all([
    instance.emit("before_agent_start", { prompt: "alpha" }).then((value) => returned.push(value)),
    instance.emit("before_agent_start", { prompt: "beta" }).then((value) => returned.push(value)),
  ]);
  const messages = returned.map(returnedMessage);
  expect(messages).toEqual(["Stored alpha decision", "Stored β decision 𐐀"]);
  expect(returned[0]).toEqual({ message: {
    customType: "dev.rusty-brain.recall", content: messages[0], display: false, attribution: "agent",
  } });
  expect(await receiptMessages()).toEqual(messages);
  expect((await fixtureRecords()).map((record) => record.envelope?.type)).toEqual(["before_agent_start", "before_agent_start"]);
});

test("deferred startup is returned once with dynamic recall and receipts replay the entire preparation", async () => {
  const instance = host("stable-session");
  await instance.emit("session_start");
  expect(await fixtureRecords()).toEqual([]);
  const first = returnedMessage(await instance.emit("before_agent_start", { prompt: "alpha" }));
  expect(first).toBe("Stored stable project decision\nStored alpha decision");
  await instance.emit("session_start");
  const second = returnedMessage(await instance.emit("before_agent_start", { prompt: "beta" }));
  expect(second).toBe("Stored β decision 𐐀");
  expect(await receiptMessages()).toEqual([first!, second!]);
  process.env.RB_SCORECARD_PLACEBO_SOURCE = receipts;
  process.env.RB_SCORECARD_INJECTION_DIR = join(directory, "placebo-receipts");
  const control = host("stable-session");
  await control.emit("session_start");
  for (const [index, prompt] of ["alpha", "beta"].entries()) {
    expect(returnedMessage(await control.emit("before_agent_start", { prompt })))
      .toBe(".".repeat(Math.ceil(Buffer.byteLength([first!, second!][index]) / 4) * 4));
  }
  expect((await fixtureRecords()).map((record) => record.envelope?.type))
    .toEqual(["before_agent_start", "before_agent_start"]);
});

test("placebo matches UTF-8 token estimates and never starts hooks across lifecycle", async () => {
  const sourceMessages = ["é𐐀a", "two independent source records"];
  process.env.RB_SCORECARD_PLACEBO_SOURCE = await placeboSource(sourceMessages);
  const instance = host();
  await instance.emit("session_start");
  const messages = [];
  for (const prompt of ["alpha", "beta"]) {
    messages.push(returnedMessage(await instance.emit("before_agent_start", { prompt })));
    await instance.emit("tool_result", successfulTool);
  }
  expect(messages).toEqual(sourceMessages.map((message) => ".".repeat(Math.ceil(Buffer.byteLength(message) / 4) * 4)));
  expect(await receiptMessages()).toEqual(messages);
  for (const event of ["session_before_switch", "session_switch", "session_before_branch", "session_branch", "session_before_tree", "session_tree"]) {
    await instance.emit(event);
  }
  await instance.emit("session_shutdown");
  expect(await fixtureRecords()).toEqual([]);
});

test("empty, missing, malformed, oversized, and prohibited placebo sources cannot fall back to memory", async () => {
  const source = await placeboSource(["example"]);
  const cases = ["", join(directory, "missing"), source];
  for (const path of cases) {
    process.env.RB_SCORECARD_PLACEBO_SOURCE = path;
    process.env.RB_SCORECARD_FORBIDDEN = path === source ? "." : "";
    const instance = host();
    await instance.emit("session_start");
    expect(await instance.emit("before_agent_start", { prompt: "alpha" })).toBeUndefined();
    await instance.emit("tool_result", successfulTool);
    await instance.emit("session_shutdown");
  }
  process.env.RB_SCORECARD_FORBIDDEN = "";
  for (const invalid of ["{broken\n", `${JSON.stringify({ message: 12 })}\n`, " ".repeat(4 * 1024 * 1024 + 1)]) {
    await writeFile(join(source, "prompt-time.jsonl"), invalid);
    const instance = host();
    expect(await instance.emit("before_agent_start", { prompt: "alpha" })).toBeUndefined();
  }
  expect(await receiptMessages()).toEqual([]);
  expect(await fixtureRecords()).toEqual([]);
  expect(JSON.parse(await readFile(join(receipts, "control-error.json"), "utf8"))).toEqual({
    reason: "placebo receipt unavailable or prohibited",
  });
});

test("placebo exhaustion, factories, session switching, and branch counters stay independent", async () => {
  process.env.RB_SCORECARD_PLACEBO_SOURCE = await placeboSource(["one", "second"]);
  const first = host("session-a");
  const second = host("session-a");
  const firstMessage = await first.emit("before_agent_start", { prompt: "alpha" });
  expect(returnedMessage(firstMessage)).toBe("....");
  expect(returnedMessage(await first.emit("before_agent_start", { prompt: "beta" }))).toBe("........");
  expect(await first.emit("before_agent_start", { prompt: "exhausted" })).toBeUndefined();
  expect(returnedMessage(await second.emit("before_agent_start", { prompt: "alpha" }))).toBe("....");
  first.switchTo("session-b");
  expect(returnedMessage(await first.emit("before_agent_start", { prompt: "alpha" }))).toBe("....");
  first.switchTo("session-c");
  await first.emit("session_branch");
  expect(returnedMessage(await first.emit("before_agent_start", { prompt: "alpha" }))).toBe("....");
  await first.emit("session_tree");
  expect(returnedMessage(await first.emit("before_agent_start", { prompt: "beta" }))).toBe("........");
  first.switchTo("session-a");
  await first.emit("session_switch");
  expect(await first.emit("before_agent_start", { prompt: "still exhausted" })).toBeUndefined();
  expect(await receiptMessages()).toEqual(["....", "........", "....", "....", "....", "........"]);
  expect(await fixtureRecords()).toEqual([]);
});

test("factory receipt destinations do not leak through module-global configuration", async () => {
  const first = host();
  const secondDirectory = join(directory, "second-receipts");
  process.env.RB_SCORECARD_INJECTION_DIR = secondDirectory;
  const second = host();
  await first.emit("before_agent_start", { prompt: "alpha" });
  await second.emit("before_agent_start", { prompt: "beta" });
  expect(await receiptMessages()).toEqual(["Stored alpha decision"]);
  expect(await receiptMessages(secondDirectory)).toEqual(["Stored β decision 𐐀"]);
});

test("nonzero exit, malformed response, missing message, and missing executable fail open without receipts", async () => {
  const instance = host();
  for (const mode of ["nonzero", "malformed", "no-message"]) {
    expect(await instance.emit("before_agent_start", { prompt: `fixture/${mode}` })).toBeUndefined();
  }
  process.env.RB_OMP_HOOKS_BIN = join(directory, "not-installed");
  expect(await host().emit("before_agent_start", { prompt: "alpha" })).toBeUndefined();
  expect(await receiptMessages()).toEqual([]);
  expect(returnedMessage(await instance.emit("before_agent_start", { prompt: "alpha" }))).toBe("Stored alpha decision");
  expect(await receiptMessages()).toEqual(["Stored alpha decision"]);
});

test("failed startup preparation remains pending until recovery and successful empty is final", async () => {
  for (const mode of ["nonzero", "malformed", "no-message", "oversize"]) {
    const instance = host("stable-session");
    await instance.emit("session_start");
    expect(await instance.emit("before_agent_start", { prompt: `fixture/${mode}` })).toBeUndefined();
    expect(returnedMessage(await instance.emit("before_agent_start", { prompt: "alpha" })))
      .toBe("Stored stable project decision\nStored alpha decision");
    expect(returnedMessage(await instance.emit("before_agent_start", { prompt: "beta" })))
      .toBe("Stored β decision 𐐀");
  }
  const empty = host("stable-session");
  await empty.emit("session_start");
  expect(await empty.emit("before_agent_start", { prompt: "fixture/empty" })).toBeUndefined();
  expect(returnedMessage(await empty.emit("before_agent_start", { prompt: "alpha" }))).toBe("Stored alpha decision");
  const executable = process.env.RB_OMP_HOOKS_BIN!;
  const source = await readFile(executable);
  await rm(executable);
  const missing = host("stable-session");
  await missing.emit("session_start");
  expect(await missing.emit("before_agent_start", { prompt: "alpha" })).toBeUndefined();
  await writeFile(executable, source, { mode: 0o700 });
  expect(returnedMessage(await missing.emit("before_agent_start", { prompt: "alpha" })))
    .toBe("Stored stable project decision\nStored alpha decision");
});

test("oversized hook output and stdin fail open and the next request still succeeds", async () => {
  const instance = host();
  expect(await instance.emit("before_agent_start", { prompt: "fixture/oversize" })).toBeUndefined();
  expect(await instance.emit("before_agent_start", { prompt: "x".repeat(1024 * 1024) })).toBeUndefined();
  expect(returnedMessage(await instance.emit("before_agent_start", { prompt: "alpha" }))).toBe("Stored alpha decision");
  expect((await fixtureRecords()).map((record) => record.envelope?.prompt)).toEqual(["fixture/oversize", "alpha"]);
  expect(await receiptMessages()).toEqual(["Stored alpha decision"]);
});

test("a hook ignoring SIGTERM is killed by the deadline without blocking subsequent work", async () => {
  const instance = host("stable-session");
  await instance.emit("session_start");
  const started = performance.now();
  expect(await instance.emit("before_agent_start", { prompt: "fixture/timeout" })).toBeUndefined();
  expect(performance.now() - started).toBeLessThan(10_000);
  expect(returnedMessage(await instance.emit("before_agent_start", { prompt: "alpha" }))).toBe("Stored stable project decision\nStored alpha decision");
  expect(await receiptMessages()).toEqual(["Stored stable project decision\nStored alpha decision"]);
}, 15_000);

test("receipt I/O failure is distinguishable from absent recall without blocking injection", async () => {
  await mkdir(join(receipts, "prompt-time.jsonl"), { recursive: true });
  const instance = host();
  expect(returnedMessage(await instance.emit("before_agent_start", { prompt: "alpha" }))).toBe("Stored alpha decision");
  expect(JSON.parse(await readFile(join(receipts, "control-error.json"), "utf8"))).toEqual({ reason: "prompt receipt write failed" });
  await rm(join(receipts, "prompt-time.jsonl"), { recursive: true });
  expect(returnedMessage(await instance.emit("before_agent_start", { prompt: "beta" }))).toBe("Stored β decision 𐐀");
  expect(await receiptMessages()).toEqual(["Stored β decision 𐐀"]);
});

// OMP 19.8.14, v1. Offline producer expressions with synthetic text/ids (docs/AGENTS.md).
const user = (id: string, text: string, attribution = "user") => ({
  type: "message", id, message: { role: "user", attribution, timestamp: 1, content: [{ type: "text", text }] },
});

test("ownership: cancellation, inherited prefix, changed path and known resume", async () => {
  const parent = [user("cold", "Decision: unverified")];
  const instance = host("parent", parent);
  await instance.emit("session_start");
  parent.push(user("owned", "Decision: local"));
  await instance.emit("session_before_branch", { reason: "fork", entryId: "owned" });
  parent.push(user("after-cancel", "Decision: still local"));
  await instance.emit("session_before_branch");
  const child = [...parent];
  instance.switchTo("child", child);
  await instance.emit("session_branch", { reason: "fork", previousSessionFile: "session.jsonl" });
  child.push(user("delegated", "Decision: same", "agent"), user("direct", "Decision: same"));
  await instance.emit("session_before_switch");
  child.splice(0, child.length, user("foreign", "Decision: tree"));
  await instance.emit("session_tree");
  child.push(user("tree-local", "Decision: new"));
  await instance.emit("session_before_switch");
  instance.switchTo("parent", parent);
  await instance.emit("session_switch");
  await instance.emit("session_shutdown");
  const ids = (await fixtureRecords()).filter(r => r.envelope?.transcript_jsonl)
    .map(r => capturedTranscript(r.envelope?.transcript_jsonl).messages.map(m => m.id));
  expect(ids).toEqual([["owned"], ["owned", "after-cancel"], ["direct"], ["tree-local"], ["owned", "after-cancel"]]);
  const domains = (await fixtureRecords()).filter(r => r.envelope?.transcript_jsonl)
    .map(r => capturedTranscript(r.envelope?.transcript_jsonl).window.branch_domain);
  expect(domains[0]).toBe(domains[1]);
  expect(domains[0]).toBe(domains[4]);
  expect(domains[2]).not.toBe(domains[3]);
});

test("ownership: tree checkpoints keep cancelled work and quarantine both rewinds and forward jumps", async () => {
  const branch: unknown[] = [];
  const instance = host("tree", branch);
  await instance.emit("session_start");
  branch.push(user("decision", "Decision: local"),
    { type: "message", id: "reply", message: { role: "assistant", content: "Noted" } },
    user("tail", "Explain the change"));
  await instance.emit("session_before_tree"); // cancelled; no session_tree
  branch.push(user("continued", "Decision: still local"));
  await instance.emit("session_before_tree");
  branch.length = 2;
  await instance.emit("session_tree");
  branch.push(user("after", "Decision: after rewind"));
  await instance.emit("session_before_tree");
  branch.push(user("inherited", "Decision: previously existing descendant"));
  await instance.emit("session_tree");
  branch.push(user("fresh", "Decision: after forward jump"));
  await instance.emit("session_shutdown");
  const folds = (await fixtureRecords()).filter(r => r.envelope?.transcript_jsonl)
    .map(r => capturedTranscript(r.envelope?.transcript_jsonl));
  expect(folds.map(fold => fold.messages.map(m => m.id))).toEqual([
    ["decision", "reply", "tail"], ["decision", "reply", "tail", "continued"], ["after"], ["fresh"],
  ]);
  expect(folds[0].window.branch_domain).toBe(folds[1].window.branch_domain);
  expect(folds[1].window.branch_domain).not.toBe(folds[2].window.branch_domain);
  expect(folds[2].window.branch_domain).not.toBe(folds[3].window.branch_domain);
});

test("ownership: anonymous and task sessions do not attribute history", async () => {
  const branch: unknown[] = [];
  const instance = host(null, branch);
  await instance.emit("session_start");
  branch.push(user("unknown", "Decision: anonymous"));
  await instance.emit("session_shutdown");
  const task = host("task");
  Object.assign(task.context.sessionManager, { getHeader: () => ({ id: "task", forkTrigger: "task" }) });
  await task.emit("session_start");
  await task.emit("tool_result", successfulTool);
  await task.emit("session_shutdown");
  const records = await fixtureRecords();
  expect(records).toEqual([]);
});

test("ownership: rejecting a foreign callback does not erase uncaptured history", async () => {
  const branch: unknown[] = [];
  const instance = host("owner", branch);
  await instance.emit("session_start");
  branch.push(user("mine", "Decision: keep this one"));
  await instance.emit("tool_result", { ...successfulTool, session_id: "foreign" });
  await instance.emit("session_shutdown");
  const records = await fixtureRecords();
  expect(records.map(r => r.envelope?.type)).toEqual(["session_shutdown"]);
  expect(capturedTranscript(records[0].envelope?.transcript_jsonl).messages.map(m => m.id)).toEqual(["mine"]);
});

test("project_admission: failed post-probe cannot acknowledge an unseen correction", async () => {
  const instance = host();
  await instance.emit("session_start");
  await instance.emit("before_agent_start", { prompt: "alpha" });
  expect(await instance.emit("before_agent_start", { prompt: "fixture/discard-correction" })).toBeUndefined();
  await instance.emit("before_agent_start", { prompt: "beta" });
  await instance.emit("before_agent_start", { prompt: "fixture/empty" });
  const turns = (await fixtureRecords()).map(r => r.envelope!);
  expect(turns[0].preparation_id).toBeString();
  expect(turns[1].accepted_preparation).toBe(turns[0].preparation_id);
  expect(turns[2].accepted_preparation).not.toBe(turns[1].preparation_id);
  expect(turns[3].accepted_preparation).toBe(turns[2].preparation_id);
  expect(await receiptMessages()).toEqual(["Stored alpha decision", "Stored β decision 𐐀"]);
});

test("project_admission: history accumulated while the manager cannot attest identity is never inherited", async () => {
  const branch: unknown[] = [];
  const instance = host("known", branch);
  await instance.emit("session_start");
  Object.assign(instance.context.sessionManager, { getSessionId: () => { throw new Error("disposed"); } });
  branch.push(user("stranger", "Decision: unrelated project"));
  await instance.emit("tool_result", successfulTool);
  Object.assign(instance.context.sessionManager, { getSessionId: () => "known" });
  await instance.emit("session_switch");
  branch.push(user("mine", "Decision: my project"));
  await instance.emit("session_shutdown");
  const folds = (await fixtureRecords()).filter(r => r.envelope?.transcript_jsonl);
  expect(folds.map(r => capturedTranscript(r.envelope?.transcript_jsonl).messages.map(m => m.id))).toEqual([["mine"]]);
});

test("project_admission: reject missing or contradictory identities before projection", async () => {
  for (const id of [null, "", " ", " padded ", 42]) {
    const instance = host(id);
    await instance.emit("session_start");
    await instance.emit("tool_result", successfulTool);
    expect(await instance.emit("before_agent_start", { prompt: "alpha" })).toBeUndefined();
    await instance.emit("session_shutdown");
  }
  const owner = host();
  for (const invalid of [{ sessionId: "foreign" }, { session_id: null }, { cwd: "/other" },
    { directory: null }, { agent_id: "foreign" }, { isSidechain: true }]) {
    await owner.emit("tool_result", { ...successfulTool, ...invalid });
    expect(await owner.emit("before_agent_start", { prompt: "alpha", ...invalid })).toBeUndefined();
    await owner.emit("session_shutdown", invalid);
  }
  for (const header of [{ id: "other" }, { cwd: "/other" }, { forkTrigger: "task" }]) {
    Object.assign(owner.context.sessionManager, { getHeader: () => header });
    await owner.emit("tool_result", successfulTool);
  }
  for (const cwd of [undefined, "", "."]) {
    const invalid = host();
    Object.assign(invalid.context, { cwd });
    expect(await invalid.emit("before_agent_start", { prompt: "alpha" })).toBeUndefined();
  }
  expect(await fixtureRecords()).toEqual([]);
  expect(await receiptMessages()).toEqual([]);
});

test("project_admission: switched launch directories isolate queued tools, transcripts, startup and MCP", async () => {
  const other = join(directory, "nested-project");
  await mkdir(other);
  const old: unknown[] = [];
  const instance = host("stable-session", old);
  await instance.emit("session_start");
  old.push(user("a", "Decision: old"));
  const tool = instance.emit("tool_result", { ...successfulTool, input: { path: "old.ts", cwd: other } });
  const prompt = instance.emit("before_agent_start", { prompt: "alpha" });
  const queued = instance.emit("session_before_switch");
  Object.assign(instance.context, { cwd: other });
  await instance.emit("session_switch");
  expect(await prompt).toBeUndefined();
  await Promise.all([tool, queued]);
  expect(await receiptMessages()).toEqual([]);
  await instance.emit("tool_result", { toolName: "rusty_brain.get", input: {}, isError: false,
    content: [{type: "text", text: '{"memory":{"id":"foreign"}}'}] });
  old.push(user("b", "Decision: local"));
  await instance.emit("tool_result", successfulTool);
  expect(returnedMessage(await instance.emit("before_agent_start", { prompt: "beta" }))).toBe("Stored β decision 𐐀");
  await instance.emit("session_shutdown");
  const envelopes = (await fixtureRecords()).filter(r => r.envelope).map(r => r.envelope!);
  expect(envelopes.every(e => e.expected_namespace === e.cwd)).toBe(true);
  expect(envelopes.filter(e => e.type === "tool_result").map(e => [e.cwd, e.tool_input])).toEqual([
    [directory, { path: "old.ts" }], [other, { path: "src/result.ts" }],
  ]);
  const folds = envelopes.filter(e => e.transcript_jsonl);
  expect(folds.map(e => [e.cwd, capturedTranscript(e.transcript_jsonl).messages.map(m => m.id)]))
    .toEqual([[directory, ["a"]], [other, ["b"]]]);
});

test("project_admission: a directory change without a lifecycle transition cannot rebind a session", async () => {
  const instance = host();
  await instance.emit("session_start");
  const other = join(directory, "other");
  await mkdir(other);
  Object.assign(instance.context, { cwd: other });
  await instance.emit("tool_result", successfulTool);
  expect(await instance.emit("before_agent_start", { prompt: "alpha" })).toBeUndefined();
  await instance.emit("session_shutdown");
  Object.assign(instance.context, { cwd: directory });
  await instance.emit("tool_result", successfulTool);
  const calls = (await fixtureRecords()).filter(r => r.envelope).map(r => r.envelope!);
  expect(calls.map(e => [e.cwd, e.type])).toEqual([[directory, "tool_result"]]);
});

test("project_admission: same cwd and session A → B → A never import intervening history", async () => {
  for (const other of ["different", ""]) {
    const branch: unknown[] = [];
    const id = other ? "switched" : "unresolved";
    const instance = host(id, branch);
    process.env.RUSTY_BRAIN_NAMESPACE = "original";
    await instance.emit("session_start");
    branch.push(user("before", "Decision: before"));
    await instance.emit("session_before_switch");
    process.env.RUSTY_BRAIN_NAMESPACE = other;
    await instance.emit("session_switch");
    branch.push(user("foreign", "Decision: another project"));
    await instance.emit("session_before_switch");
    process.env.RUSTY_BRAIN_NAMESPACE = "original";
    await instance.emit("session_switch");
    branch.push(user("after", "Decision: after"));
    await instance.emit("session_shutdown");
    const folds = (await fixtureRecords()).filter(r => r.envelope?.session_id === id && r.envelope?.transcript_jsonl);
    expect(folds.map(r => capturedTranscript(r.envelope?.transcript_jsonl).messages.map(m => m.id)))
      .toEqual([["before"], ["after"]]);
  }
});

test("project_admission: failed revalidation quarantines history even without a switch callback", async () => {
  const branch: unknown[] = [];
  const instance = host("owned", branch);
  process.env.RUSTY_BRAIN_NAMESPACE = "original";
  await instance.emit("session_start");
  process.env.RUSTY_BRAIN_NAMESPACE = "";
  await instance.emit("tool_result", successfulTool);
  branch.push(user("foreign", "Decision: unknown ownership"));
  process.env.RUSTY_BRAIN_NAMESPACE = "original";
  await instance.emit("session_shutdown");
  const records = await fixtureRecords();
  expect(records).toHaveLength(1);
  expect(capturedTranscript(records[0].envelope?.transcript_jsonl).messages).toEqual([]);
});

test("project_admission: a changed namespace never settles a previous binding or releases late recall", async () => {
  const instance = host();
  process.env.RUSTY_BRAIN_NAMESPACE = "original";
  await instance.emit("session_start");
  const prompt = instance.emit("before_agent_start", { prompt: "alpha" });
  process.env.RUSTY_BRAIN_NAMESPACE = "different";
  expect(await prompt).toBeUndefined();
  await instance.emit("tool_result", successfulTool);
  await instance.emit("session_shutdown");
  expect(await fixtureRecords()).toEqual([]);
  expect(await receiptMessages()).toEqual([]);
});

for (const event of ["tool_result", "before_agent_start"]) {
  test(`project_admission: a late ${event} binding cannot discard another session's queued shutdown`, async () => {
    // Fake timers can't drive spawned hooks. Poll real file signals; only removing a hold releases a probe.
    await writeFile(process.env.RB_OMP_HOOKS_BIN!, `#!${process.execPath}
import { appendFile, writeFile } from "node:fs/promises";
const envelope = JSON.parse(await Bun.stdin.text());
const namespace = process.env.RUSTY_BRAIN_NAMESPACE;
if (envelope.type === "project_binding") {
  const hold = namespace + ".hold";
  if (await Bun.file(hold).exists()) {
    await writeFile(namespace + ".waiting", "");
    while (await Bun.file(hold).exists()) await Bun.sleep(1);
  }
} else {
  if (envelope.type === "before_agent_start") await writeFile("alpha.hold", "");
  await appendFile(process.env.RB_OMP_FIXTURE_LOG, JSON.stringify({ phase: "received", envelope }) + "\\n");
}
console.log(JSON.stringify({ continue: true, namespace, prepared: true, message: "old recall" }));
`);
    process.env.RUSTY_BRAIN_NAMESPACE = "alpha";
    const instance = host("A");
    await instance.emit("session_start");
    if (event === "tool_result") await writeFile(join(directory, "alpha.hold"), "");
    const stale = instance.emit(event, event === "tool_result" ? successfulTool : { prompt: "alpha" });
    const waiting = join(directory, "alpha.waiting");
    const deadline = Date.now() + 2000;
    while (!await Bun.file(waiting).exists() && Date.now() < deadline) await Bun.sleep(1);
    expect(await Bun.file(waiting).exists()).toBe(true);

    process.env.RUSTY_BRAIN_NAMESPACE = "beta";
    const branch: unknown[] = [];
    instance.switchTo("B", branch);
    await instance.emit("session_switch");
    branch.push(user("local", "Decision: beta only"));
    await writeFile(join(directory, "beta.hold"), "");
    const shutdown = instance.emit("session_shutdown");
    await rm(join(directory, "alpha.hold"));
    expect(await stale).toBeUndefined();
    await rm(join(directory, "beta.hold"));
    await shutdown;

    const records = await fixtureRecords();
    expect(records.filter(r => r.envelope?.type === "tool_result")).toEqual([]);
    expect(await receiptMessages()).toEqual([]);
    const folds = records.filter(r => r.envelope?.type === "session_shutdown");
    expect(folds.map(r => [r.envelope?.session_id, r.envelope?.expected_namespace,
      capturedTranscript(r.envelope?.transcript_jsonl).messages.map(m => m.id)]))
      .toEqual([["B", "beta", ["local"]]]);
  });
}

test("project_admission: MCP attribution does not follow a namespace switch in the same directory", async () => {
  const instance = host();
  process.env.RUSTY_BRAIN_NAMESPACE = "first";
  await instance.emit("session_start");
  process.env.RUSTY_BRAIN_NAMESPACE = "second";
  instance.switchTo("next");
  await instance.emit("session_switch");
  await instance.emit("tool_result", { toolName: "mcp__rusty_brain_get", input: {}, isError: false,
    content: [{ type: "text", text: '{"memory":{"id":"old"}}' }] });
  await instance.emit("tool_result", successfulTool);
  const tools = (await fixtureRecords()).filter(r => r.envelope?.type === "tool_result");
  expect(tools.map(r => r.envelope?.tool_name)).toEqual(["write"]);
});

test("project_admission: only an accepted transition cancels a pending prompt", async () => {
  const instance = host();
  await instance.emit("session_start");
  const valid = instance.emit("before_agent_start", { prompt: "alpha" });
  await instance.emit("session_switch", { session_id: "foreign" });
  expect(returnedMessage(await valid)).toBe("Stored alpha decision");

  const stale = instance.emit("before_agent_start", { prompt: "beta" });
  await instance.emit("session_tree");
  expect(await stale).toBeUndefined();
  expect(await receiptMessages()).toEqual(["Stored alpha decision"]);
});

test("project_admission: lost ownership during a pending prompt suppresses delivery", async () => {
  const instance = host();
  await instance.emit("session_start");
  const prompt = instance.emit("before_agent_start", { prompt: "alpha" });
  await Promise.resolve();
  instance.switchTo("foreign");
  expect(await prompt).toBeUndefined();
  expect(await receiptMessages()).toEqual([]);
});

test("structural_noise: exclude machinery before selecting first goal and preserve adjacent prose", async () => {
  const branch: unknown[] = [];
  const instance = host("machine", branch);
  await instance.emit("session_start");
  branch.push(user("assignment", "Complete assignment thoroughly:\n# Target src/lib.rs\nDecision: machine"),
    user("injected", "# Rusty Brain — Memories relevant to this prompt\nDecision: injected"),
    user("mixed", "<system-reminder>secret<task-notification>hidden</task-notification></system-reminder>\nExplain the assignment"),
    ...Array.from({ length: 8 }, (_, i) => user(String(i), "x".repeat(66000))),
    user("late", "Decision: keep\n<hook_prompt>\nDecision: unclosed"));
  await instance.emit("session_shutdown");
  const raw = (await fixtureRecords())[0].envelope?.transcript_jsonl;
  const rows = capturedTranscript(raw).messages;
  expect(rows[0].id).toBe("mixed");
  expect(rows.at(-1)?.id).toBe("late");
  expect(raw).toContain("Explain the assignment");
  expect(raw).toContain("Decision: keep");
  expect(raw).not.toMatch(/secret|hidden|Decision: unclosed/);
});

test("structural_noise: preserve comparisons across lines and blocks but suppress split host tags", async () => {
  const branch: unknown[] = [];
  const instance = host("comparisons", branch);
  await instance.emit("session_start");
  const latency = "Constraint: latency: p99 must stay <100 ms";
  const mixed = user("mixed", "Constraint: size: n < 10\nDecision: keep this\nBudget <= 5");
  mixed.message.content.push({ type: "text", text: "Decision: keep the next block" });
  const split = user("split", "<system-rem\ninder>secret</system-reminder>\n<hook_pro");
  split.message.content.push({ type: "text", text: "mpt>hidden</hook_prompt>\nDecision: genuine" });
  branch.push(user("single", latency), mixed, split, user("delimited", "<\nsystem-reminder>secret</system-reminder>"));
  await instance.emit("session_shutdown");
  const rows = capturedTranscript((await fixtureRecords())[0].envelope?.transcript_jsonl).messages;
  expect(rows.map(row => row.id)).toEqual(["single", "mixed", "split"]);
  expect(rows[0].message.content).toEqual([{ type: "text", capture_block: 0, text: latency }]);
  expect(rows[1].message.content).toEqual(mixed.message.content.map((part, capture_block) => ({ ...part, capture_block })));
  expect(rows[2].message.content).toEqual([
    { type: "text", capture_block: 0, text: "\n\n" },
    { type: "text", capture_block: 1, text: "\nDecision: genuine" },
  ]);
});

test("structural_noise: a fenced memory example cannot suppress later human decisions", async () => {
  const branch: unknown[] = [];
  const instance = host("fences", branch);
  await instance.emit("session_start");
  const heading = "# Rusty Brain — Stable project context";
  for (const fence of ["```", "~~~"]) {
    branch.push(user(fence === "```" ? "backticks" : "tildes", `${fence}md\n${heading}\nDecision: example\n${fence}\nDecision: genuine\n${heading}\nDecision: injected`));
  }
  await instance.emit("session_shutdown");
  const rows = capturedTranscript((await fixtureRecords())[0].envelope?.transcript_jsonl).messages;
  expect(rows.map(row => row.id)).toEqual(["backticks", "tildes"]);
  for (const row of rows) {
    expect(row.message.content).toEqual([{ type: "text", capture_block: 0, text: "\n\n\n\nDecision: genuine\n\n" }]);
  }
});

test("structural_noise: abstention detail pointer never takes the initial goal slot", async () => {
  const branch: unknown[] = [];
  const instance = host("abstention", branch);
  await instance.emit("session_start");
  const footer = "Incomplete subjects, not complete policy. MCP get(id), or `rusty-brain get <id>` for caveats; history: full MCP toolset or `rusty-brain history <id>`. Same namespace; locators unverified.";
  branch.push(user("notice", "# Rusty Brain — No memory injected\n\nRecall abstained (no_candidates): the corpus has no candidate for this prompt.\n\n" + footer),
    user("own", "What happened?"));
  await instance.emit("session_shutdown");
  const transcript = capturedTranscript((await fixtureRecords())[0].envelope?.transcript_jsonl);
  expect(transcript.messages.map(m => m.id)).toEqual(["own"]);
});

test("lookup: reject conflicting status at event, details and block boundaries", async () => {
  const instance = host();
  const block = { type: "text", text: '{"memory":{"id":"bb1784ac-6d78-4dad-92c6-83a1b735c4c8"}}' };
  const event = { toolName: "mcp__rusty_brain_get", input: {}, isError: false, content: [block] };
  for (const veto of [{ partial: true }, { complete: false }, { exitCode: 1 }, { exit_code: 2 },
    { success: false }, { isTruncated: true }, { content_complete: false }, { error: "failed" }, { is_error: true }]) {
    await instance.emit("tool_result", { ...event, ...veto });
    await instance.emit("tool_result", { ...event, details: veto });
    await instance.emit("tool_result", { ...event, content: [block, { ...block, ...veto }] });
  }
  expect((await fixtureRecords()).filter(record => record.envelope)).toHaveLength(0);
});

test("lookup: OMP 19.8.14 producer names, structured result and mismatched metadata", async () => {
  const instance = host();
  for (const op of ["recall", "context", "get"]) {
    const structuredContent = op === "recall" ? { results: [] } : op === "context" ? { stable: [] } : { memory: null };
    const rawContent = [{ type: "text", text: op === "get" ? JSON.stringify(structuredContent) : "rendered" }];
    const content = [...rawContent, { type: "text", text: "```json\n" + JSON.stringify(structuredContent, null, 2) + "\n```" }];
    const details = { serverName: "rusty-brain", mcpToolName: op, rawContent, structuredContent };
    const event = { toolName: "mcp__rusty_brain_" + op, toolCallId: "lookup-1", input: {}, content, details, isError: false };
    await instance.emit("tool_result", event);
    await instance.emit("tool_result", { ...event, details: { ...details, serverName: "other" } });
    await instance.emit("tool_result", { ...event, details: { ...details, mcpToolName: "remember" } });
    await instance.emit("tool_result", { ...event, details: { ...details, meta: { truncation: { artifactId: "oversize" } } } });
  }
  const outputs = (await fixtureRecords()).filter(r => r.envelope).map(r => r.envelope!.tool_response as JsonObject);
  expect(outputs.map(o => o.structuredContent)).toEqual([{results: []}, {stable: []}, {memory: null}]);
  expect(outputs.every(o => Array.isArray(o.content) && o.content.length === 2)).toBe(true);
});

test("lookup: decision_get preserves both JSON views without forwarding arguments or conflicts", async () => {
  const current = await Bun.file(new URL("../../crates/rb-hooks/tests/fixtures/decision-get-v1.json", import.meta.url)).json();
  const instance = host();
  const rawContent = [{ type: "text", text: JSON.stringify(current) }];
  const content = [...rawContent, { type: "text", text: "```json\n" + JSON.stringify(current, null, 2) + "\n```" }];
  const details = { serverName: "rusty_brain", mcpToolName: "decision_get", rawContent, structuredContent: current };
  const event = { toolName: "mcp__rusty_brain_decision_get", input: { choice_key: "Database/Production" }, content, details, isError: false };
  await instance.emit("tool_result", event);
  await instance.emit("tool_result", { ...event, details: undefined, content: rawContent });
  for (const extra of [
    { isError: true }, { partial: true }, { details: { ...details, mcpToolName: "get" } },
    { details: false }, { meta: "invalid" }, { serverName: "other" }, { mcpToolName: "history" },
    { details: { ...details, sessionId: "foreign" } }, { details: { ...details, cwd: "/foreign" } },
    { details: { ...details, meta: { partial: true } } }, { metadata: { isError: true } },
    { content: [{ ...rawContent[0], serverName: "other" }] },
    { content: [{ ...rawContent[0], details: { sessionID: "other" } }] },
    { details: { ...details, details: { metadata: { mcpToolName: "history" } } } },
    { input: { choice_key: "other" } }, { input: { choice_key: false } },
    { details: { ...details, meta: { truncation: false } } },
    { content: [{ ...rawContent[0], structuredContent: { status: "restricted" } }] },
    { details: { ...details, serverName: "other" } }, { details: { ...details, truncated: true } },
    { details: { ...details, rawContent: [{ type: "text", text: "{}" }] } },
    { status: "restricted" }, { details: { ...details, holder: null } },
    { content: [{ ...rawContent[0], status: "absent" }] },
    { content: [{ ...rawContent[0], isError: true }] },
    { details: { ...details, structuredContent: { ...current, extra: "x".repeat(262144) } } },
    ...["decision_write", "decision_impact", "history"].map(operation => ({
      toolName: "mcp__rusty_brain_" + operation, isError: true, details: undefined,
      content: [{ type: "text", text: "private refusal" }],
    })),
  ]) await instance.emit("tool_result", { ...event, ...extra });
  const calls = (await fixtureRecords()).filter(r => r.envelope).map(r => r.envelope!);
  expect(calls.map(call => call.tool_input)).toEqual([{}, {}]);
  expect(calls.map(call => call.tool_response)).toEqual([
    { content, structuredContent: current, is_error: false },
    { content: rawContent, is_error: false },
  ]);
});

test("lookup: share the exact Rust namespace and operation matrix", async () => {
  const names = await Bun.file(new URL("../../crates/rb-hooks/tests/fixtures/lookup-names-v1.json", import.meta.url)).json() as { accepted: string[]; rejected: string[] };
  const instance = host();
  for (const toolName of [...names.accepted, ...names.rejected]) {
    await instance.emit("tool_result", { toolName, input: {}, isError: false, content: [{ type: "text", text: "{}" }] });
  }
  const reads = (await fixtureRecords()).filter(record => Array.isArray((record.envelope?.tool_response as JsonObject | undefined)?.content));
  expect(reads.map(r => r.envelope?.tool_name)).toEqual(names.accepted);
});

test("lookup: forward only complete successful Rusty Brain text blocks and no query", async () => {
  const instance = host();
  const block = { type: "text", text: '{"memory":null}' };
  const event = { toolName: "mcp__rusty_brain__get", toolCallId: "lookup-1", input: { query: "query-secret" }, content: [block], isError: false };
  for (const op of ["get", "recall", "context"]) await instance.emit("tool_result", { ...event, toolName: "mcp__rusty_brain__" + op });
  const forwarded = (await fixtureRecords()).filter(r => r.envelope).map(r => r.envelope!);
  expect(forwarded.map(call => call.tool_name)).toEqual(["mcp__rusty_brain__get", "mcp__rusty_brain__recall", "mcp__rusty_brain__context"]);
  for (const call of forwarded) {
    expect(call.tool_call_id).toBe("lookup-1");
    expect(call.tool_input).toEqual({});
    expect(call.tool_response).toEqual({ content: [block], is_error: false });
  }
  await instance.emit("tool_result", { ...event, toolCallId: "oversized", content: [{ ...block, text: "x".repeat(262144) }] });
  expect((await fixtureRecords()).filter(r => r.envelope)).toHaveLength(forwarded.length);
  for (const extra of [{ isError: true }, { isError: undefined }, { content: [block, { type: "image" }] },
    { toolName: "other-rusty_brain.get" },
    { toolName: "bash", input: { command: "mcp__rusty_brain__get" } }, { toolName: "other" }]) {
    await instance.emit("tool_result", { ...event, ...extra });
  }
  const calls = (await fixtureRecords()).filter(r => r.envelope).map(r => r.envelope!);
  expect(JSON.stringify(calls)).not.toContain("query-secret");
  expect(JSON.stringify(calls.slice(forwarded.length))).not.toContain("memory");
});

test("shutdown waits for actual capture, preserves hashline input and sends text-only inline transcript", async () => {
  const branch = [
    { type: "message", message: { role: "user", attribution: "user", content: "Choose option B" } },
    { type: "message", message: { role: "assistant", content: [
      { type: "thinking", thinking: "private reasoning" }, { type: "text", text: "Option B" },
      { type: "text", text: "selected" },
      { type: "toolCall", name: "write", arguments: { content: "tool secret" } },
      { type: "image", data: "image secret" },
    ] } },
    { type: "message", message: { role: "toolResult", content: "tool output secret" } },
    { type: "message", message: { role: "developer", content: "developer secret" } },
    { type: "custom_message", content: "injected memory secret" },
    { type: "message", message: { role: "custom", content: "custom secret" } },
  ];
  const instance = host("session-capture");
  await instance.emit("session_start");
  instance.switchTo("session-capture", branch);
  const patch = "*** Begin Patch\n[src/result.ts#ABCD]\nPUT 1.=1:\n+changed\n*** End Patch\n";
  const capture = instance.emit("tool_result", {
    toolName: "edit", input: { input: patch }, content: [{ type: "text", text: "edited" }], isError: false,
  });
  const shutdown = instance.emit("session_shutdown");
  await Promise.all([capture, shutdown]);
  const records = await fixtureRecords();
  expect(records.map((record) => record.phase)).toEqual(["received", "captured", "received"]);
  expect(records[0].envelope?.tool_input).toEqual({ input: patch });
  expect(records[2].envelope).toMatchObject({
    type: "session_shutdown", reason: "shutdown", cwd: directory, session_id: "session-capture",
  });
  const transcript = capturedTranscript(records[2].envelope?.transcript_jsonl);
  expect(transcript.window).toMatchObject({ incomplete: true, branch_entries: branch.length, selected_entries: 2 });
  expect(transcript.messages.map((record) => record.message)).toEqual([
    { role: "user", content: "Choose option B" },
    { role: "assistant", content: [{ type: "text", text: "Option B", capture_block: 1 }, { type: "text", text: "selected", capture_block: 2 }] },
  ]);
  expect(transcript.messages.every((record) => record.content_complete)).toBe(true);
  expect((await readdir(directory)).sort()).toEqual(["fixture-hook.ts", "hook-events.jsonl"]);
  await instance.emit("tool_result", successfulTool);
  await instance.emit("session_shutdown");
  expect(await fixtureRecords()).toEqual(records);
});

test("large writes retain mutation paths and error captures retain bounded error text", async () => {
  const instance = host();
  await instance.emit("tool_result", {
    ...successfulTool,
    input: { path: "src/large.ts", content: "x".repeat(2 * 1024 * 1024) },
    content: [{ type: "text", text: "y".repeat(2 * 1024 * 1024) }],
  });
  await instance.emit("tool_result", {
    toolName: "bash", input: { command: "cargo check" }, isError: true,
    content: [{ type: "text", text: "missing import" }],
  });
  const envelopes = (await fixtureRecords()).filter((record) => record.phase === "received").map((record) => record.envelope);
  expect(envelopes[0]?.tool_input).toEqual({ path: "src/large.ts" });
  expect(envelopes[1]?.tool_input).toEqual({ command: "cargo check" });
  expect(envelopes[1]?.tool_response).toEqual({ is_error: true, content: "missing import" });
});

test("transcript cap preserves initial goal and recent text within escaped UTF-8 byte bounds", async () => {
  const instance = host("bounded");
  await instance.emit("session_start");
  instance.switchTo("bounded", [
    { type: "message", id: "initial-goal", message: { role: "user", attribution: "user", content: "old".repeat(200_000) } },
    { type: "message", id: "recent-evidence", message: { role: "assistant", content: "é𐐀\u0000\"".repeat(80_000) } },
    { type: "message", id: "latest-question", message: { role: "user", attribution: "user", content: "Newest question" } },
  ]);
  await instance.emit("session_shutdown");
  const inline = (await fixtureRecords())[0].envelope?.transcript_jsonl;
  if (typeof inline !== "string") throw new Error("Missing bounded transcript");
  expect(Buffer.byteLength(inline)).toBeLessThanOrEqual(256 * 1024);
  const transcript = capturedTranscript(inline);
  expect(transcript.window).toMatchObject({ incomplete: true, byte_cap: 256 * 1024 });
  expect(transcript.messages.map((record) => record.id)).toEqual([
    "initial-goal", "recent-evidence", "latest-question",
  ]);
  expect(transcript.messages.map((record) => record.capture_order)).toEqual([0, 1, 2]);
  const [goal, evidence, latest] = transcript.messages;
  expect(goal.message.content.length).toBeGreaterThan(0);
  expect("old".repeat(200_000).startsWith(goal.message.content)).toBe(true);
  expect(goal.content_complete).toBe(false);
  expect(evidence.message.content.length).toBeGreaterThan(0);
  expect("é𐐀\u0000\"".repeat(80_000).startsWith(evidence.message.content)).toBe(true);
  expect(evidence.message.content).not.toContain("\ufffd");
  expect(evidence.content_complete).toBe(false);
  expect(latest.message).toEqual({ role: "user", content: "Newest question" });
  expect(latest.content_complete).toBe(true);
});

test("a long final assistant response cannot crowd out the preceding user correction", async () => {
  const correction = "Correction: storage: use SQLite instead of PostgreSQL";
  const instance = host("adjacent-correction");
  await instance.emit("session_start");
  instance.switchTo("adjacent-correction", [
    { type: "message", id: "old-policy", message: { role: "user", attribution: "user", content: "Decision: storage: use PostgreSQL" } },
    { type: "message", id: "user-correction", message: { role: "user", attribution: "user", content: correction } },
    { type: "message", id: "long-response", message: { role: "assistant", content: "Implementation detail. ".repeat(20_000) } },
  ]);
  await instance.emit("session_shutdown");
  const transcript = capturedTranscript((await fixtureRecords())[0].envelope?.transcript_jsonl);
  expect(transcript.messages.find((record) => record.id === "user-correction")).toMatchObject({
    content_complete: true, message: { role: "user", content: correction },
  });
  expect(transcript.messages.find((record) => record.id === "long-response")?.content_complete).toBe(false);
});


test("cancel-safe transition checkpoints use the old session and drain prior captures without closing it", async () => {
  const instance = host("old-session");
  await instance.emit("session_start");
  instance.switchTo("old-session", [
    { type: "message", message: { role: "user", attribution: "user", content: "Old conversation" } },
  ]);
  const capture = instance.emit("tool_result", successfulTool);
  const checkpoint = instance.emit("session_before_switch");
  await Promise.all([capture, checkpoint]);
  // The host may cancel the switch after this handler returns; old work must remain accepted.
  await instance.emit("tool_result", successfulTool);
  await instance.emit("session_before_branch");
  instance.switchTo("new-session", [
    { type: "message", message: { role: "user", content: "New conversation" } },
  ]);
  await instance.emit("session_branch");
  await instance.emit("session_shutdown");
  const records = await fixtureRecords();
  expect(records.map((record) => record.phase === "captured" ? "captured" : record.envelope?.type)).toEqual([
    "tool_result", "captured", "session_checkpoint", "tool_result", "captured", "session_checkpoint",
    "session_start", "session_shutdown",
  ]);
  expect(records[2].envelope?.session_id).toBe("old-session");
  expect(capturedTranscript(records[2].envelope?.transcript_jsonl).messages.map((record) => record.message))
    .toEqual([{ role: "user", content: "Old conversation" }]);
  expect(records[7].envelope?.session_id).toBe("new-session");
  expect(capturedTranscript(records[7].envelope?.transcript_jsonl).messages.map((record) => record.message))
    .toEqual([]); // Already present at branch entry: not owned.
});

test("unavailable branch reports an incomplete window without losing shutdown identity", async () => {
  const instance = host("branch-unavailable");
  Object.defineProperty(instance.context.sessionManager, "getBranch", {
    value: () => { throw new Error("disposed branch"); },
  });
  await instance.emit("session_shutdown");
  const records = await fixtureRecords();
  expect(records).toHaveLength(1);
  expect(records[0].envelope).toMatchObject({
    type: "session_shutdown", session_id: "branch-unavailable",
  });
  const transcript = capturedTranscript(records[0].envelope?.transcript_jsonl);
  expect(transcript.window.incomplete).toBe(true);
  expect(transcript.window.error).toBeDefined();
  expect(transcript.messages).toEqual([]);
});

test("malformed tool inputs and throwing host getters do not poison later captures", async () => {
  const instance = host();
  await instance.emit("tool_result", { ...successfulTool, input: undefined });
  await instance.emit("tool_result", {
    ...successfulTool,
    input: Object.defineProperty({}, "path", { get() { throw new Error("disposed input"); } }),
  });
  Object.defineProperty(instance.context, "cwd", {
    configurable: true, get() { throw new Error("disposed context"); },
  });
  await instance.emit("tool_result", successfulTool);
  Object.defineProperty(instance.context, "cwd", { configurable: true, value: directory });
  await instance.emit("tool_result", successfulTool);
  const records = await fixtureRecords();
  expect(records.map((record) => record.phase)).toEqual(["received", "captured"]);
  expect(records[0].envelope?.tool_input).toEqual({ path: "src/result.ts" });
});

test("shutdown drains pending captures from a previously active session without mixing identities", async () => {
  const instance = host("capturing-session");
  const capture = instance.emit("tool_result", successfulTool);
  instance.switchTo("closing-session");
  const shutdown = instance.emit("session_shutdown");
  await Promise.all([capture, shutdown]);
  const records = await fixtureRecords();
  expect(records.map((record) => record.phase)).toEqual(["received", "captured", "received"]);
  expect(records[0].envelope?.session_id).toBe("capturing-session");
  expect(records[2].envelope?.session_id).toBe("closing-session");
  expect(records[2].envelope?.type).toBe("session_shutdown");
});
