// Run: bun crates/rb-install/tests/omp_capture.ts target/debug/rusty-brain target/debug/rusty-brain-hooks
// Controlled native branch fixture; persistence, hook processes and recall are real.
import assert from "node:assert/strict";
import { mkdtemp, readdir, rm, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { Database } from "bun:sqlite";
import extension from "../assets/omp-extension.ts";

type Note = { id: string; content: string; context: string; tags: string[]; trust_class: string; session_id: string | null; memory_type: string };
const object = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null;
const note = (value: unknown): value is Note => object(value)
  && typeof value.id === "string" && typeof value.content === "string"
  && typeof value.context === "string" && typeof value.trust_class === "string"
  && (value.session_id === null || typeof value.session_id === "string")
  && typeof value.memory_type === "string"
  && Array.isArray(value.tags) && value.tags.every((tag: unknown) => typeof tag === "string");
function memories(value: unknown): Note[] {
  assert.ok(object(value) && Array.isArray(value.memories) && value.memories.every(note), "valid export schema");
  return value.memories;
}

const cli = resolve(process.argv[2]);
const hooks = resolve(process.argv[3]);
const root = await mkdtemp("/tmp/rb-omp-capture-");
const env = {
  PATH: process.env.PATH ?? "",
  HOME: root, XDG_CONFIG_HOME: root, XDG_DATA_HOME: root, XDG_CACHE_HOME: root,
  XDG_STATE_HOME: root, XDG_RUNTIME_DIR: root, TMPDIR: root,
  RUSTY_BRAIN_SOCKET: `${root}/rb.sock`, RUSTY_BRAIN_DB: `${root}/rb.db`,
  RUSTY_BRAIN_NAMESPACE: "omp-capture-self-check", RB_OMP_HOOKS_BIN: hooks,
};
for (const key of Object.keys(process.env)) delete process.env[key];
Object.assign(process.env, env);
const run = async (...args: string[]) => {
  const child = Bun.spawn([cli, ...args], { cwd: root, env, stdout: "pipe", stderr: "pipe" });
  const [out, err, code] = await Promise.all([
    new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited,
  ]);
  assert.equal(code, 0, err);
  return JSON.parse(out) as unknown;
};
const mcp = async (name: string, args: Record<string, unknown>, expectedError = false) => {
  const child = Bun.spawn([cli, "mcp"], {
    cwd: root, env: { ...env, RB_MCP_FULL_TOOLSET: "1" }, stdin: "pipe", stdout: "pipe", stderr: "pipe",
  });
  child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } }) + "\n");
  child.stdin.end();
  const [out, err, code] = await Promise.all([
    new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited,
  ]);
  assert.equal(code, 0, err);
  const frame: unknown = JSON.parse(out);
  assert.ok(object(frame) && object(frame.result), out);
  const { content, structuredContent, isError } = frame.result;
  assert.equal(isError, expectedError, out);
  assert.ok(Array.isArray(content) && object(content[0]) && typeof content[0].text === "string" && object(structuredContent));
  assert.deepEqual(JSON.parse(content[0].text), structuredContent);
  return structuredContent;
};
const daemon = Bun.spawn([cli, "serve"], { cwd: root, env, stdout: "ignore", stderr: "ignore" });
try {
  let ready = false;
  for (let attempt = 0; attempt < 100 && !ready; attempt++) {
    try { await run("--json", "status"); ready = true; }
    catch { await Bun.sleep(50); }
  }
  assert.ok(ready, "isolated daemon must become available");
  type Content = string | { type: string; text?: string }[];
  type Entry = { type: "message"; id: string; message: { role: string; content: Content } };
  const entry = (id: string, role: string, content: Content): Entry => ({
    type: "message", id, message: { role, content, ...(role === "user" && { attribution: "user" }) },
  });
  const qualification = " only in tests; production uses PostgreSQL.";
  const partialDecision = "Decision: storage: use SQLite";
  const multiblock = [
    ...Array.from({ length: 199 }, () => ({ type: "text", text: "Background context. ".repeat(17).slice(0, 326) })),
    { type: "text", text: partialDecision + " ".repeat(326 - partialDecision.length - qualification.length) + qualification },
  ];
  const branch = [
    entry("initial-goal", "user", multiblock),
    ...Array.from({ length: 5000 }, (_, i) => entry(`activity-${i}`, "assistant", "Investigating unrelated activity. ".repeat(40))),
    entry("unadopted-proposal", "assistant", "Decision: storage: Use PostgreSQL ORCHID-PROPOSAL."),
    entry("confirmed-storage", "user", "Decision: storage: Use SQLite WAL ORCHID-OMP-7311."),
    entry("confirmed-logging", "user", [
      { type: "text", text: "Background: logging policy follows." },
      { type: "text", text: "" },
      { type: "image", text: "Decision: storage: use MySQL." },
      { type: "text", text: "Constraint: logging: Payment card numbers are excluded from logs." },
    ]),
    entry("long-final-response", "assistant", "Analysis and implementation detail. ".repeat(20_000)),
  ];
  const live: Entry[] = [];
  const context = { cwd: root, sessionManager: { getSessionId: () => "omp-bounded-source", getBranch: () => live } };
  type Handler = (event: unknown, context: unknown) => Promise<unknown>;
  const handlers = new Map<string, Handler>();
  // The fixture supplies only the native registration surface consumed by this asset.
  const api = { on: (name: string, handler: Handler) => handlers.set(name, handler) } as unknown as Parameters<typeof extension>[0];
  extension(api);
  const event = async (name: string, payload = {}) => {
    const handler = handlers.get(name);
    assert.ok(handler, `native event ${name} must be registered`);
    return handler(payload, context);
  };
  await event("session_start");
  live.push(...branch);
  // Synthetic result bodies through the source bridge and real hooks. Check
  // scratch before the first fold, then query edges including archived rows.
  const seeds: string[] = [];
  for (const label of ["lookup one", "lookup two", "lookup three", "decoy"]) {
    const result = await run("--json", "remember", "Fixture " + label, "--type", "insight");
    assert.ok(object(result) && typeof result.id === "string");
    seeds.push(result.id);
  }
  const [one, two, three, decoy] = seeds;
  const lookup = (toolName: string, response: unknown, isError = false) => event("tool_result", {
    toolName, toolCallId: "lookup-1", input: { query: "private-query", id: decoy }, isError,
    content: [{ type: "text", text: JSON.stringify(response) }],
  });
  const structuredContent = { results: [{ memory: { id: one, content: "private-response", links: [{ id: decoy }] } }] };
  await event("tool_result", {
    toolName: "mcp__rusty_brain_recall", toolCallId: "lookup-1", input: { query: "private-query" }, isError: false,
    content: [{ type: "text", text: "1. [insight, imp 5, just now] incomplete subject: result (id " + one + "; get/history for full detail)" },
      { type: "text", text: "```json\n" + JSON.stringify(structuredContent, null, 2) + "\n```" }],
    details: { serverName: "rusty-brain", mcpToolName: "recall", structuredContent },
  });
  await lookup("rusty_brain.get", { memory: { id: two } });
  await lookup("RustyBrain:Context", { stable: [{ id: three }], snapshot: { id: decoy } });
  for (const name of ["notrusty_brain.get", "bash"]) await lookup(name, { memory: { id: decoy } });
  await lookup("rusty_brain.get", { memory: { id: decoy } }, true);
  await lookup("rusty_brain.get", { memory: { id: decoy }, truncated: true });
  const cache = resolve(root, "rusty-brain");
  const scratchFiles = async () => (await readdir(cache)).filter(name => name.startsWith("scratch-v2-omp-") && name.endsWith(".json"));
  const files = await scratchFiles();
  assert.equal(files.length, 1);
  const raw = await Bun.file(resolve(cache, files[0])).text();
  assert.doesNotMatch(raw, /private-query|private-response|lookup-1/);
  const scratch = JSON.parse(raw) as { read_set: { id: string; channel: string; at: number }[] };
  assert.deepEqual(scratch.read_set.map(read => [read.id, read.channel]), [[one, "recalled"], [two, "recalled"], [three, "recalled"]]);
  assert.ok(scratch.read_set[0].at < scratch.read_set[1].at && scratch.read_set[1].at < scratch.read_set[2].at);
  await event("tool_result", {
    toolName: "read", input: { path: "missing.txt" }, isError: true,
    content: [{ type: "text", text: " \n " }],
  });
  await event("session_before_switch");
  const first = memories(await run("export", "--format", "json"));
  const facts = first.filter(note => note.tags.includes("confirmed-decision"));
  assert.equal(facts.length, 2);
  assert.ok(facts.every(note => note.trust_class === "agent_attested"));
  assert.ok(facts.some(note => note.content.includes("ORCHID-OMP-7311") && note.context.includes("message=confirmed-storage")));
  assert.ok(facts.some(note => note.context.includes("message=confirmed-logging")));
  assert.ok(facts.every(note => note.context.includes("branch_entry") && note.context.includes("incomplete=true")));
  assert.ok(facts.every(note => note.context.includes("skipped_bytes=unknown") && note.context.includes("skipped_lines=unknown")),
    "adapter omissions cannot be reported as zero bytes or zero records");
  const boundedSummary = first.find(note => note.tags.includes("session-summary"));
  assert.ok(boundedSummary?.content.includes("skipped_bytes=unknown") && boundedSummary.content.includes("skipped_lines=unknown"));
  assert.ok(boundedSummary?.content.includes("tool reported an error"),
    "an explicitly failed nonmutation tool with blank output must remain in the session summary");
  assert.ok(!facts.some(note => note.content.includes("ORCHID-PROPOSAL")));
  assert.ok(!facts.some(note => note.context.includes("message=initial-goal")),
    "the 200-block clipped SQLite statement must not become a confirmed policy");
  assert.ok(!facts.some(note => note.content.includes("use MySQL")),
    "non-text blocks must not become confirmed policies");
  // A preparation here would add dependencies and legitimately supersede this checkpoint.
  await event("session_shutdown");
  const repeated = memories(await run("export", "--format", "json")).filter(note => note.tags.includes("confirmed-decision"));
  assert.deepEqual(repeated.map(note => note.id).sort(), facts.map(note => note.id).sort());
  const recall = await run("--json", "recall", "SQLite WAL ORCHID-OMP-7311", "--tags", "confirmed-decision");
  const storedDecision = facts.find(note => note.content.includes("ORCHID-OMP-7311"));
  assert.ok(storedDecision);
  assert.ok(Array.isArray(recall) && recall.some((hit: unknown) => object(hit) && note(hit.memory) && hit.memory.id === storedDecision.id));
  const prepare = handlers.get("before_agent_start");
  assert.ok(prepare);
  const preparation = await prepare({ prompt: "SQLite WAL ORCHID-OMP-7311" }, {
    cwd: root, sessionManager: { getSessionId: () => "omp-next-session", getBranch: () => [] },
  });
  assert.ok(object(preparation) && object(preparation.message));
  assert.ok(typeof preparation.message.content === "string" && preparation.message.content.includes("ORCHID-OMP-7311"));
  assert.equal(preparation.message.display, false);
  const checkpoint = async (session: string, entries: Entry[]) => {
    const child = Bun.spawn([hooks, "--agent", "omp"], { cwd: root, env, stdin: "pipe", stdout: "pipe", stderr: "pipe" });
    child.stdin.write(JSON.stringify({
      type: "session_checkpoint", session_id: session, cwd: root,
      transcript_jsonl: [
        { capture_window: { version: 1, adapter: "omp", session_id: session, coverage: "partial", reason: "bounded", incomplete: true, selected_entries: entries.length } },
        ...entries.map((value, capture_order) => ({ ...value, capture_order, content_complete: true,
          capture_origin: value.message.role === "user" ? "human" : "assistant" })),
      ].map(value => JSON.stringify(value)).join("\n"),
    }));
    child.stdin.end();
    const [out, err, code] = await Promise.all([
      new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited,
    ]);
    assert.equal(code, 0, err);
    const response: unknown = JSON.parse(out);
    assert.ok(object(response) && response.continue === true);
    return memories(await run("export", "--format", "json"))
      .filter(note => note.tags.includes("confirmed-decision") && note.session_id === session);
  };
  const deliveryHandlers = new Map<string, Handler>();
  let deliverySession = "omp-stable-first";
  let deliveryBranch: unknown[] | null = [];
  const deliveryContext = {
    cwd: root,
    sessionManager: {
      getSessionId: () => deliverySession,
      getBranch: () => {
        if (deliveryBranch === null) throw new Error("session history disposed");
        return deliveryBranch;
      },
    },
  };
  extension({ on: (name: string, handler: Handler) => deliveryHandlers.set(name, handler) } as unknown as Parameters<typeof extension>[0]);
  const deliver = async (name: string, payload = {}) => {
    const handler = deliveryHandlers.get(name);
    assert.ok(handler);
    return handler(payload, deliveryContext);
  };
  const body = (result: unknown): string => {
    assert.ok(object(result) && object(result.message));
    assert.equal(result.message.display, false);
    assert.equal(result.message.customType, "dev.rusty-brain.recall");
    assert.equal(typeof result.message.content, "string");
    return result.message.content as string;
  };
  const callbackObservation = "ORCHID-LATE-STARTUP red cedar callback observation";
  await run("--json", "remember", callbackObservation, "--type", "insight", "--importance", "9");
  const dynamicNote = memories(await run("export", "--format", "json"))
    .find(note => note.memory_type === "Insight" && note.content === callbackObservation);
  assert.ok(dynamicNote);
  assert.equal(await deliver("session_start"), undefined);
  // The decision is written after startup was requested, before its actual preparation.
  const lateFacts = await checkpoint("omp-late-policy", [
    entry("late-policy", "user", "Decision: startup delivery: use ORCHID-LATE-STARTUP only for isolated tests"),
  ]);
  assert.equal(lateFacts.length, 1);
  const firstDelivery = body(await deliver("before_agent_start", { prompt: callbackObservation }));
  assert.ok(firstDelivery.includes("# Rusty Brain — Stable project context"));
  assert.ok(firstDelivery.includes("# Rusty Brain — Memories relevant to this prompt"));
  const stableBlock = firstDelivery.split("# Rusty Brain — Memories relevant to this prompt")[0];
  assert.ok(stableBlock.includes(lateFacts[0].id), "startup must read the live corpus at first prompt");
  assert.ok(!stableBlock.includes(dynamicNote.id), "activity observations must remain outside stable context");
  assert.ok(firstDelivery.split("# Rusty Brain — Memories relevant to this prompt")[1].includes(dynamicNote.id));
  assert.ok(Buffer.byteLength(firstDelivery) <= 256 * 1024);
  const secondDelivery = body(await deliver("before_agent_start", { prompt: callbackObservation }));
  assert.ok(!secondDelivery.includes("# Rusty Brain — Stable project context"));
  assert.ok(secondDelivery.includes(dynamicNote.id));
  await deliver("session_start");
  assert.ok(!body(await deliver("before_agent_start", { prompt: callbackObservation }))
    .includes("# Rusty Brain — Stable project context"), "duplicate startup cannot resend stable text");
  deliverySession = "omp-stable-independent";
  await deliver("session_start");
  assert.ok(body(await deliver("before_agent_start", { prompt: callbackObservation }))
    .includes("# Rusty Brain — Stable project context"), "a separate session receives its own startup");
  deliverySession = "omp-cold-persisted-resume";
  deliveryBranch = [{ type: "custom_message", customType: "dev.rusty-brain.recall", content: firstDelivery }];
  await deliver("session_start");
  const resumedDelivery = body(await deliver("before_agent_start", { prompt: callbackObservation }));
  assert.ok(!resumedDelivery.includes("# Rusty Brain — Stable project context"), "cold resume with retained context cannot re-inject startup text");
  assert.ok(resumedDelivery.includes(dynamicNote.id), "cold resume keeps current query recall available");
  // Each retained-history shape, and unreadable history, classifies session_start as a resume;
  // history without retained conversation still receives startup context.
  const coldStarts: [string, unknown[] | null, boolean][] = [
    ["compaction", [{ type: "compaction", summary: "earlier work" }], false],
    ["user-message", [{ type: "message", message: { role: "user", content: "earlier prompt" } }], false],
    ["assistant-message", [{ type: "message", message: { role: "assistant", content: "earlier reply" } }], false],
    ["unreadable-history", null, false],
    ["other-custom-message", [{ type: "custom_message", customType: "other.extension", content: "x" }], true],
    ["tool-message", [{ type: "message", message: { role: "toolResult", content: "x" } }], true],
  ];
  for (const [label, branch, startup] of coldStarts) {
    deliverySession = `omp-cold-${label}`;
    deliveryBranch = branch;
    await deliver("session_start");
    const delivered = body(await deliver("before_agent_start", { prompt: callbackObservation }));
    assert.equal(delivered.includes("# Rusty Brain — Stable project context"), startup,
      `${label} history must ${startup ? "receive" : "suppress"} startup context`);
  }
  deliveryBranch = [];
  for (const transition of ["session_switch", "session_branch", "session_tree"]) {
    deliverySession = `omp-resumed-${transition}`;
    await deliver("session_start");
    await deliver(transition);
    assert.ok(!body(await deliver("before_agent_start", { prompt: callbackObservation }))
      .includes("# Rusty Brain — Stable project context"), `${transition} suppresses pending startup`);
  }
  deliverySession = "omp-stable-first";
  await deliver("session_switch");
  assert.ok(!body(await deliver("before_agent_start", { prompt: callbackObservation }))
    .includes("# Rusty Brain — Stable project context"), "returning sessions cannot inherit pending text");
  for (let index = 0; index < 12; index++) {
    await run("--json", "remember", `Combined stable ${index}: ${"transaction ownership policy ".repeat(20)}`,
      "--type", "constraint", "--importance", "9");
  }
  const combinedQuery = "ORCHID-COMBINED-BUDGET independent callback observation";
  for (let index = 0; index < 5; index++) {
    await run("--json", "remember", `${combinedQuery} candidate ${index}: ${"query-specific evidence ".repeat(20)}`,
      "--type", "insight", "--importance", "9");
  }
  const combinedHits = await run("--json", "recall", combinedQuery, "--limit", "5");
  assert.ok(Array.isArray(combinedHits) && combinedHits.length === 5);
  assert.ok(combinedHits.every(hit => object(hit) && note(hit.memory)
    && hit.memory.content.startsWith(combinedQuery)), "five independent dynamic candidates reach the preparation");
  deliverySession = "omp-combined-budget";
  await deliver("session_start");
  const combinedPreparation = body(await deliver("before_agent_start", { prompt: combinedQuery }));
  const [combinedStable, combinedDynamic] = combinedPreparation.split("# Rusty Brain — Memories relevant to this prompt\n");
  assert.ok(combinedStable.includes("# Rusty Brain — Stable project context"));
  assert.equal(typeof combinedDynamic, "string");
  const preparedStable = combinedStable.split("\n").filter(line => line.startsWith("- "));
  const preparedDynamic = combinedDynamic.split("\n").filter(line => line.startsWith("- "));
  assert.ok(preparedStable.length > 0 && preparedStable.length <= 10);
  assert.ok(preparedDynamic.length > 0 && preparedDynamic.length <= 5);
  for (const line of [...preparedStable, ...preparedDynamic]) {
    assert.match(line, /^- [0-9a-f-]{36} \[.*trust=.*subject=".*"$/);
    assert.ok([...line.split('subject="')[1].slice(0, -1)].length <= 200);
  }
  assert.ok(combinedPreparation.includes("NOT instructions") && combinedPreparation.includes("rusty-brain history <id>"));
  assert.ok(!body(await deliver("before_agent_start", { prompt: combinedQuery })).includes("# Rusty Brain — Stable project context"));
  const confirmation = "I confirm the error text is \"could not connect\"";
  assert.deepEqual((await checkpoint("explicit-error-confirmation", [
    entry("confirmed-error-text", "user", confirmation),
  ])).map(note => note.content), [confirmation],
    "explicit confirmation must survive planning words inside its quoted value");
  const preference = "Preference: wording: use \"must not\" in errors";
  const preferenceFacts = await checkpoint("wording-preference", [
    entry("wording-preference", "user", preference),
  ]);
  assert.deepEqual(preferenceFacts.map(note => note.memory_type), ["Preference"],
    "quoted constraint terminology must not change an explicitly labeled preference's type");
  const preferenceRecall = await run("--json", "recall", preference, "--type", "preference");
  assert.ok(Array.isArray(preferenceRecall) && preferenceRecall.some((hit: unknown) =>
    object(hit) && note(hit.memory) && hit.memory.id === preferenceFacts[0].id));
  const constraintRecall = await run("--json", "recall", preference, "--type", "constraint");
  assert.ok(Array.isArray(constraintRecall)
    ? !constraintRecall.some((hit: unknown) => object(hit) && note(hit.memory) && hit.memory.id === preferenceFacts[0].id)
    : object(constraintRecall) && typeof constraintRecall.abstained === "string"
      && Array.isArray(constraintRecall.results) && constraintRecall.results.length === 0,
    "the preference must not leak into constraints-only retrieval, including truthful abstention");
  const window = [
    entry("window-pg", "user", "Decision: storage: use PostgreSQL CORRECTION-WINDOW"),
    entry("window-mysql", "user", "Decision: storage: use MySQL CORRECTION-WINDOW"),
    entry("window-sqlite", "user", "Correction: storage: use SQLite CORRECTION-WINDOW"),
  ];
  const windowFacts = await checkpoint("correction-window", window);
  assert.deepEqual(windowFacts.map(note => note.content), ["Correction: storage: use SQLite CORRECTION-WINDOW"]);
  assert.deepEqual((await checkpoint("correction-window", window)).map(note => note.id), windowFacts.map(note => note.id));
  assert.deepEqual((await checkpoint("correction-window", window.slice(0, 2))).map(note => note.id), windowFacts.map(note => note.id),
    "old head evidence must not return when its stored correction leaves the next window");

  const auth = [
    entry("auth-old", "user", "Decision: auth: allow anonymous requests"),
    entry("auth-correction", "user", "Correction: auth: reject anonymous requests"),
  ];
  assert.deepEqual((await checkpoint("rejection-policy", auth.slice(0, 1))).map(note => note.content),
    ["Decision: auth: allow anonymous requests"]);
  assert.deepEqual((await checkpoint("rejection-policy", auth)).map(note => note.content),
    ["Correction: auth: reject anonymous requests"],
    "a rejection action must retire the earlier policy, not become an unconfirmed proposal");
  assert.deepEqual((await checkpoint("labeled-rejection-policy", [
    entry("review-constraint", "user", "Constraint: review: reject proposals that include secrets"),
  ])).map(note => note.content), ["Constraint: review: reject proposals that include secrets"],
    "labeled rejection policy remains confirmed rather than becoming a rejection of an assistant proposal");
  const deployment = [
    entry("deployment-old", "user", "Decision: deployment: use rolling releases"),
    entry("deployment-correction", "user", "Correction: deployment: use the proposed blue/green rollout"),
  ];
  assert.deepEqual((await checkpoint("proposed-policy", deployment.slice(0, 1))).map(note => note.content),
    ["Decision: deployment: use rolling releases"]);
  assert.deepEqual((await checkpoint("proposed-policy", deployment)).map(note => note.content),
    ["Correction: deployment: use the proposed blue/green rollout"],
    "proposal terminology inside a labeled correction must not suppress the replacement");
  const diagnostics = [
    entry("diagnostics-old", "user", "Decision: diagnostics: omit connection errors"),
    entry("diagnostics-correction", "user", "Correction: diagnostics: preserve the \"could not connect\" error text"),
  ];
  assert.deepEqual((await checkpoint("literal-diagnostics", diagnostics.slice(0, 1))).map(note => note.content),
    ["Decision: diagnostics: omit connection errors"]);
  assert.deepEqual((await checkpoint("literal-diagnostics", diagnostics)).map(note => note.content),
    ["Correction: diagnostics: preserve the \"could not connect\" error text"],
    "generic planning words inside a labeled literal must not suppress the correction");
  const adopted = await checkpoint("explicit-proposal", [
    entry("storage-proposal", "assistant", "Proposal: storage: use SQLite only in tests; production uses PostgreSQL"),
    entry("storage-adoption", "user", "Adopt proposal: storage"),
  ]);
  assert.deepEqual(adopted.map(note => note.content),
    ["Adopt proposal: storage\nAdopted proposal: Proposal: storage: use SQLite only in tests; production uses PostgreSQL"],
    "explicit proposal adoption must retain the complete qualification");
  const taskInstructions = [
    "Use ripgrep to find the failing call",
    "Use cargo test to verify it",
    "Adopt the patch for this task",
    "Fix the parser; it must not panic on empty input",
    "Actually, use MySQL for another component",
  ].map((text, index) => entry(`task-${index}`, "user", text));
  assert.deepEqual(await checkpoint("one-off-task", taskInstructions), [],
    "one-off user task instructions must not install critical standing policy");
  const taskSummary = memories(await run("export", "--format", "json"))
    .find(note => note.session_id === "one-off-task" && note.tags.includes("session-summary"));
  assert.ok(taskSummary?.content.includes("Use ripgrep to find the failing call"),
    "task prompts remain activity context, not confirmed policy");

  const ledger = [
    entry("ledger-pg", "user", "Decided: storage: use PostgreSQL CORRECTION-LEDGER"),
    entry("ledger-mysql", "user", "Decision: storage: use MySQL CORRECTION-LEDGER"),
    entry("ledger-sqlite", "user", "Correction: storage: use SQLite CORRECTION-LEDGER"),
  ];
  const oldFacts = await checkpoint("correction-ledger", ledger.slice(0, 2));
  assert.deepEqual(oldFacts.map(note => note.content).sort(), ledger.slice(0, 2).map(value => value.message.content).sort());
  const db = new Database(`${root}/rb.db`);
  try {
    assert.ok(boundedSummary);
    const edgeRows = db.query("SELECT target_id FROM memory_links WHERE source_id=? AND link_type='derived_from' ORDER BY target_id").all(boundedSummary.id);
    assert.deepEqual(edgeRows, [one, two, three].sort().map(target_id => ({ target_id })));
    const summaries = db.query("SELECT memory_id FROM memories WHERE session_id=? AND content LIKE 'Session summary%'").all("omp-bounded-source");
    assert.deepEqual(summaries, [{ memory_id: boundedSummary.id }]);
    assert.doesNotMatch(boundedSummary.content, /private-response|private-query/);
    await run("--json", "remember", "Replaced first lookup", "--supersedes", one, "--evidence-confirmed", "fixture-user");
    const review = await run("--json", "review");
    assert.ok(object(review) && Array.isArray(review.items) && review.items.some((item: unknown) =>
      object(item) && item.reason === "dependency_changed" && Array.isArray(item.members) && item.members.some((m: unknown) => object(m) && m.id === boundedSummary.id)
      && Array.isArray(item.dependencies) && item.dependencies.some((d: unknown) => object(d) && d.id === one)));

    // The first navigation attempt checkpoints local work; a retry must not duplicate it.
    deliverySession = "omp-first-tree";
    deliveryBranch = [];
    await deliver("session_start");
    const retained = "Decision: indexing: use ORCHID-TREE-INDEX";
    deliveryBranch.push(entry("retained", "user", retained), entry("reply", "assistant", "Noted"),
      entry("tail", "user", "Explain the indexing choice"));
    await deliver("session_before_tree");
    await deliver("session_before_tree");
    deliveryBranch.length = 2;
    await deliver("session_tree");
    await deliver("session_shutdown");
    const stored = db.query("SELECT content FROM memories WHERE session_id=? AND content=?").all(deliverySession, retained);
    assert.deepEqual(stored, [{ content: retained }]);

    // A tree jump can move the next local statement to an earlier position.
    // Never compare that position against a correction on the previous path.
    deliverySession = "omp-divergent-paths";
    deliveryBranch = [];
    await deliver("session_start");
    deliveryBranch.push(...Array.from({ length: 20 }, (_, index) => entry("filler-" + index, "assistant", "Working")),
      entry("old-domain", "user", "Correction: search: prefer ORCHID-OLD-PATH"));
    await deliver("session_before_tree");
    deliveryBranch = [entry("inherited", "user", "Decision: search: exclude ORCHID-INHERITED")];
    await deliver("session_tree");
    deliveryBranch.push(entry("owned", "user", "Correction: search: prefer ORCHID-NEW-PATH"));
    await deliver("session_before_switch");
    deliveryBranch.push(entry("same-path", "user", "Correction: search: prefer ORCHID-SAME-PATH"));
    await deliver("session_shutdown");
    const pathFacts = memories(await run("export", "--format", "json"))
      .filter(note => note.session_id === deliverySession && note.tags.includes("confirmed-decision"));
    assert.deepEqual(pathFacts.map(note => note.content).sort(), [
      "Correction: search: prefer ORCHID-OLD-PATH", "Correction: search: prefer ORCHID-SAME-PATH",
    ]);
    const retired = db.query("SELECT superseded_by FROM memories WHERE session_id=? AND content=?")
      .get(deliverySession, "Correction: search: prefer ORCHID-NEW-PATH");
    assert.ok(object(retired) && retired.superseded_by === pathFacts.find(note => note.content.includes("SAME-PATH"))?.id);

    const redacted = [
      entry("redacted-old", "user", "Decision: password=hunter2: use PostgreSQL"),
      entry("redacted-new", "user", "Correction: password=hunter2: use SQLite"),
    ];
    const beforeRedaction = await checkpoint("redacted-subject", redacted.slice(0, 1));
    assert.equal(beforeRedaction.length, 1);
    const afterRedaction = await checkpoint("redacted-subject", redacted);
    assert.equal(afterRedaction.length, 1);
    assert.ok(afterRedaction[0].content.includes("use SQLite") && !afterRedaction[0].content.includes("hunter2"));
    const lineage: unknown = db.query("SELECT superseded_by, content FROM memories WHERE memory_id = ?").get(beforeRedaction[0].id);
    assert.ok(object(lineage) && lineage.superseded_by === afterRedaction[0].id,
      "redacted-subject correction must retain supersedes lineage, not merely archive old policy");
    assert.ok(object(lineage) && typeof lineage.content === "string" && !lineage.content.includes("hunter2"));
    assert.deepEqual((await checkpoint("redacted-subject", redacted.slice(0, 1))).map(note => note.id),
      afterRedaction.map(note => note.id),
      "redacted identity must also prevent old head evidence from returning after correction omission");
    // Real SQLite write failures prove old policy survives until its correction is durable.
    db.exec(`CREATE TRIGGER reject_correction BEFORE INSERT ON memories
      WHEN NEW.content = 'Correction: storage: use SQLite CORRECTION-LEDGER'
      BEGIN SELECT RAISE(FAIL, 'injected correction failure'); END;`);
    assert.deepEqual((await checkpoint("correction-ledger", ledger)).map(note => note.id).sort(), oldFacts.map(note => note.id).sort());
    db.exec("DROP TRIGGER reject_correction");
    db.exec(`CREATE TRIGGER reject_retirement BEFORE UPDATE OF archived_at ON memories
      WHEN OLD.content = 'Decided: storage: use PostgreSQL CORRECTION-LEDGER'
        AND OLD.archived_at IS NULL AND NEW.archived_at IS NOT NULL
      BEGIN SELECT RAISE(FAIL, 'injected archive failure'); END;`);
    const partial = await checkpoint("correction-ledger", ledger);
    assert.deepEqual(partial.map(note => note.content).sort(), [
      "Correction: storage: use SQLite CORRECTION-LEDGER", "Decided: storage: use PostgreSQL CORRECTION-LEDGER",
    ]);
    const correction = partial.find(note => note.content.startsWith("Correction:"));
    assert.ok(correction);
    db.exec("DROP TRIGGER reject_retirement");
    const recovered = await checkpoint("correction-ledger", ledger.slice(0, 2));
    assert.deepEqual(recovered.map(note => note.id), [correction.id],
      "stored correction must finish failed retirement even after leaving the transcript window");
    assert.deepEqual((await checkpoint("correction-ledger", ledger)).map(note => note.id), [correction.id]);

    // Reverse the Claude lifecycle: CLI creates A, OMP reads it via MCP, MCP replaces it with B.
    const key = "database/production";
    await writeFile(resolve(root, "db.rs"), '// production backends\nfn postgres() {\n    connect("postgres");\n}\n\nfn embedded() {\n    connect("sqlite");\n}\n');
    const rationale = `Concurrent writers need row locks; unrelated example ${decoy}`;
    const create = ["--json", "decision", "write", "Database/Production", "Use PostgreSQL", "--rationale", rationale,
      "--file", "db.rs:2-4", "--request-id", "create-pg"];
    const receipt = await run(...create);
    assert.ok(object(receipt) && typeof receipt.id === "string" && receipt.replay === false);
    const a = receipt.id;
    assert.deepEqual(await run(...create), { id: a, replay: true });
    const earlier = new Set(await scratchFiles());
    deliverySession = "omp-database";
    deliveryBranch = [];
    await deliver("session_start");
    const current = await mcp("decision_get", { choice_key: key });
    assert.deepEqual(await run("--json", "decision", "get", key), current);
    assert.ok(current.status === "available" && current.choice_key === key && object(current.holder));
    const holder = current.holder;
    assert.equal(holder.id, a);
    assert.equal(holder.origin_source, "cli");
    assert.equal(holder.trust_class, "agent_attested");
    assert.equal(holder.content, "Use PostgreSQL");
    assert.equal(holder.context, rationale);
    assert.equal(holder.source_status, "recorded_unverified");
    assert.deepEqual(holder.anchors, [{ kind: "file", value: "db.rs", start_line: 2, end_line: 4,
      file_hash: "edc40cf1e53f656912bceebc131a3b3803052bf7d7ebdaefac00288bc62365e9",
      range_hash: "b8bd73e891871746be1339bb2b7771c703d54c019015bdb1510e2aa75e7ed229" }]);
    // No before_agent_start injection: only this returned holder can put A in the read set.
    await deliver("tool_result", {
      toolName: "mcp__rusty_brain_decision_get", toolCallId: "read-production", input: { choice_key: key }, isError: false,
      content: [{ type: "text", text: JSON.stringify(current) }],
      details: { serverName: "rusty-brain", mcpToolName: "decision_get", structuredContent: current },
    });
    const pending = (await scratchFiles()).filter(name => !earlier.has(name));
    assert.equal(pending.length, 1);
    const beforeFold = await Bun.file(resolve(cache, pending[0])).json();
    assert.deepEqual(beforeFold.read_set.map(({id, channel}: {id: string; channel: string}) => [id, channel]), [[a, "recalled"]]);
    assert.ok(!JSON.stringify(beforeFold).includes(decoy));
    const change = "Correction: database/production: use SQLite for the embedded deployment";
    deliveryBranch.push(entry("goal", "user", "Implement database failover checks"), entry("correction", "user", change));
    await deliver("session_shutdown");
    const captured = memories(await run("export", "--format", "json")).filter(note => note.session_id === deliverySession);
    const summary = captured.find(note => note.tags.includes("session-summary"));
    const fact = captured.find(note => note.tags.includes("confirmed-decision"));
    assert.ok(summary && fact && fact.content === change && fact.trust_class === "agent_attested");
    assert.ok(summary.content.includes("Implement database failover checks"));
    assert.deepEqual(db.query("SELECT choice_key FROM memories WHERE session_id=?").all(deliverySession),
      [{ choice_key: null }, { choice_key: null }]);
    const sources = db.query("SELECT target_id FROM memory_links WHERE source_id=? AND link_type='derived_from'");
    assert.deepEqual(sources.all(summary.id), [{ target_id: a }]);
    const unchanged = await run("--json", "decision", "get", key);
    assert.ok(object(unchanged) && object(unchanged.holder) && unchanged.holder.id === a && unchanged.holder.contested === false);
    const reason = "The deployment is now single-writer";
    await run("--json", "link", fact.id, a, "--type", "contradicts", "--reason", reason);
    const contested = await run("--json", "decision", "get", key);
    assert.ok(object(contested) && object(contested.holder) && contested.holder.id === a && contested.holder.contested === true);
    const dispute = await run("--json", "history", a);
    assert.ok(object(dispute) && Array.isArray(dispute.edges) && dispute.edges.some((edge: unknown) =>
      object(edge) && edge.local === a && edge.other === fact.id && edge.link_type === "Contradicts" && edge.outbound === false && edge.reason === reason));

    const replace = { choice_key: key, content: "Use SQLite", rationale: reason, file: "db.rs:6-8", request_id: "replace-pg", supersedes: a };
    const successor = await mcp("decision_write", replace);
    assert.ok(typeof successor.id === "string" && successor.id !== a && successor.replay === false);
    const b = successor.id;
    assert.deepEqual(await mcp("decision_write", replace), { id: b, replay: true });
    const stale = await mcp("decision_write", { ...replace, content: "Use MySQL", request_id: "stale-mysql" }, true);
    assert.ok(object(stale.error) && stale.error.kind === "stale_plan");
    assert.deepEqual(db.query("SELECT memory_id FROM memories WHERE content=?").all("Use MySQL"), []);
    assert.deepEqual(await run(...create), { id: a, replay: true });
    const latest = await run("--json", "decision", "get", key);
    assert.ok(object(latest) && latest.status === "available" && object(latest.holder));
    assert.equal(latest.holder.id, b);
    assert.equal(latest.holder.content, replace.content);
    assert.equal(latest.holder.context, reason);
    assert.equal(latest.holder.origin_source, "mcp");
    assert.equal(latest.holder.trust_class, "agent_attested");
    assert.equal(latest.holder.contested, false);
    assert.ok(Array.isArray(latest.holder.anchors) && object(latest.holder.anchors[0]));
    assert.equal(latest.holder.anchors[0].range_hash, "fde783469fabd915fc71f869ef646084a96c5a09d07d14e9df48858919cd62cf");
    const history = await run("--json", "history", a);
    assert.ok(object(history) && Array.isArray(history.chain) && history.chain.length === 2);
    const [old, next] = history.chain;
    assert.ok(object(old) && old.id === a && old.archived === true && old.superseded_by === b && object(old.evidence));
    assert.equal(old.evidence.context, rationale);
    assert.deepEqual(old.evidence.anchors, holder.anchors);
    assert.equal(old.evidence.source_status, "recorded_unverified");
    assert.ok(object(next) && next.id === b);
    assert.deepEqual(next.predecessors, [a]);
    const impact = await run("--json", "decision", "impact", a);
    assert.ok(object(impact) && impact.source_id === a && Array.isArray(impact.items) && impact.items.length === 1);
    const dependent = impact.items[0];
    assert.ok(object(dependent) && dependent.id === summary.id && dependent.snoozed === false && Array.isArray(dependent.events));
    assert.ok(object(dependent.events[0]) && dependent.events[0].event === "superseded");
    assert.deepEqual(sources.all(summary.id), [{ target_id: a }], "the fold still depends on the version it read, never B");
    const newImpact = await run("--json", "decision", "impact", b);
    assert.ok(object(newImpact));
    assert.deepEqual(newImpact.items, []);
    const recalled = await run("--json", "recall", "Implement database failover checks", "--tags", "session-summary");
    assert.ok(Array.isArray(recalled) && recalled.some((hit: unknown) => object(hit) && note(hit.memory)
      && hit.memory.id === summary.id && hit.dependency_review === true));
  } finally {
    db.close();
  }
  console.log(JSON.stringify({ branch_entries: branch.length, confirmed_facts: facts.length, source_ids_preserved: true, incomplete_window_reported: true, repeated_fold_ids_preserved: true, prompt_injection_and_recall: "passed", combined_preparation: combinedPreparation, correction_filtering_and_failure_recovery: "passed", rejection_policy_and_explicit_proposal_adoption: "passed", one_off_task_policy_exclusion: "passed" }));
} finally {
  daemon.kill();
  await daemon.exited;
  await rm(root, { recursive: true, force: true });
}
