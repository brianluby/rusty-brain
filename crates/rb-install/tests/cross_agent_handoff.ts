// Run: bun crates/rb-install/tests/cross_agent_handoff.ts target/debug/{rusty-brain,rusty-brain-hooks,rusty-brain-install}
// Real local clients, daemon, installer and hooks. No host, model, discovery or approval is simulated as a pass.
import assert from "node:assert/strict";
import { mkdir, mkdtemp, readdir, realpath, rm, writeFile } from "node:fs/promises";
import { resolve } from "node:path";

const names = ["rusty-brain", "rusty-brain-hooks", "rusty-brain-install"];
const buildHint = "Blocked: upgrade and build rusty-brain, rb-hooks and rb-install together and pass the three sibling artifacts";
assert.equal(process.argv.length, 5, buildHint);
const [cli, hooks, installer] = await Promise.all(process.argv.slice(2).map(path => realpath(path)));
assert.deepEqual([cli, hooks, installer], names.map(name => resolve(cli, "..", name)), buildHint);
const root = await realpath(await mkdtemp("/tmp/rb-handoff-"));
const project = resolve(root, "handoff");
const other = resolve(root, "independent");
const cache = resolve(root, "rusty-brain");
const env = {
  PATH: "/usr/bin:/bin", GIT_CONFIG_NOSYSTEM: "1", HOME: root, TMPDIR: root,
  XDG_CONFIG_HOME: root, XDG_DATA_HOME: root, XDG_CACHE_HOME: root, XDG_STATE_HOME: root, XDG_RUNTIME_DIR: root,
  RUSTY_BRAIN_SOCKET: resolve(root, "rb.sock"), RUSTY_BRAIN_DB: resolve(root, "rb.db"),
};
for (const key of Object.keys(process.env)) delete process.env[key];
Object.assign(process.env, env);
const key = "database/production";
const args = { choice_key: key };
const upgrade = "Blocked: upgrade the CLI and restart the v5 daemon with both agent_decisions and anchors; do not substitute ranked recall";
const optIn = "Blocked: restart MCP with RB_MCP_FULL_TOOLSET=1 and authorize the decision call separately in the host";
const goal = "Implement bluebird database failover checks";
const decoy = "2b928ff4-0c67-4e18-ab96-ef20271ff702";
const create = {
  choice_key: "Database/Production", content: "Use PostgreSQL", rationale: `Concurrent writers need row locks; unrelated example ${decoy}`,
  file: "db.rs:2-4", request_id: "create-pg",
};
const reason = "The deployment is now single-writer";
const fileHash = "edc40cf1e53f656912bceebc131a3b3803052bf7d7ebdaefac00288bc62365e9";
const anchorA = { kind: "file", value: "db.rs", start_line: 2, end_line: 4, file_hash: fileHash,
  range_hash: "b8bd73e891871746be1339bb2b7771c703d54c019015bdb1510e2aa75e7ed229" };
const anchorB = { ...anchorA, start_line: 6, end_line: 8,
  range_hash: "fde783469fabd915fc71f869ef646084a96c5a09d07d14e9df48858919cd62cf" };

type Row = Record<string, unknown>;
type Note = { id: string; session_id: string; origin_agent: string; choice_key?: string; tags: string[]; content: string; trust_class: string };
async function run(command: string[], cwd = project, input = "", extra: Record<string, string> = {}) {
  const child = Bun.spawn(command, {
    cwd, env: { ...env, ...extra }, stdin: input ? new TextEncoder().encode(input) : "ignore", stdout: "pipe", stderr: "pipe",
    timeout: 10_000, killSignal: "SIGKILL",
  });
  const [out, err, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
  return { code, out, err };
}
async function checkCli(binary: string) {
  const { code, out } = await run([binary, "decision", "--help"]);
  assert.ok(code === 0 && ["get", "write", "impact"].every(name => new RegExp(`^\\s+${name}\\s`, "m").test(out)),
    "Blocked: upgrade the selected CLI; decision get/write/impact unavailable");
}
async function json(cwd: string, ...command: string[]) {
  const { code, out, err } = await run([cli, "--json", ...command], cwd);
  assert.equal(code, 0, `${command[0]}: ${err} ${upgrade}`);
  return JSON.parse(out);
}
async function rpc(cwd: string, method: string, params: Row, full = true) {
  const input = JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }) + "\n";
  const { code, out, err } = await run([cli, "mcp"], cwd, input, full ? { RB_MCP_FULL_TOOLSET: "1" } : {});
  assert.equal(code, 0, `${err} ${upgrade}`);
  const frame = JSON.parse(out);
  assert.equal(frame.id, 1);
  return frame;
}
async function call(name: string, parameters: Row, cwd = project) {
  const { result, error } = await rpc(cwd, "tools/call", { name, arguments: parameters });
  assert.ok(result?.isError === false, `${name}: ${error?.message ?? "call unavailable"}. ${optIn}. ${upgrade}`);
  assert.deepEqual(JSON.parse(result.content[0].text), result.structuredContent);
  return result;
}
async function hook(agent: string, event: Row, cwd = project) {
  const { code, out, err } = await run([hooks, "--agent", agent], cwd, JSON.stringify(event));
  assert.equal(code, 0, err);
  const reply = JSON.parse(out);
  assert.equal(reply.continue, true);
  return reply;
}
async function fixture(path: string) {
  return Bun.file(new URL(`../../rb-hooks/tests/fixtures/${path}.json`, import.meta.url)).json();
}
async function scratchFiles(agent: string) {
  return (await readdir(cache)).filter(name => name.startsWith(`scratch-v2-${agent}-`) && name.endsWith(".json"));
}
async function notes(session: string): Promise<Note[]> {
  const captured: Note[] = await json(project, "list", "--source", "hook");
  return captured.filter(note => note.session_id === session);
}
async function sources(id: string) {
  const note = await json(project, "get", id);
  return note.links.filter((link: Row) => link.link_type === "DerivedFrom").map((link: Row) => link.target_id);
}

async function preflight() {
  const status = await json(project, "status");
  assert.equal(status.contract_version, 5, upgrade);
  assert.equal(status.db.path, env.RUSTY_BRAIN_DB);
  assert.equal(status.namespace, "project:handoff");
  assert.equal((await json(other, "status")).namespace, "project:independent");
  const deferred = await run([installer, "--json", "install", "--agents", "opencode"]);
  assert.equal(deferred.code, 0, deferred.err);
  assert.match(JSON.parse(deferred.out).error, /E_INSTALL_AGENT_DEFERRED/);
  assert.ok(!(await readdir(project)).includes(".opencode"));
  const defaults = await rpc(project, "tools/list", {}, false);
  assert.deepEqual(defaults.result.tools.map((tool: Row) => tool.name).sort(),
    ["context", "get", "memory_feedback", "recall", "remember", "update"]);
  const disabled = await rpc(project, "tools/call", { name: "decision_get", arguments: args }, false);
  assert.equal(disabled.error.code, -32601);
  assert.match(disabled.error.message, /RB_MCP_FULL_TOOLSET=1/);
  const full = await rpc(project, "tools/list", {});
  for (const name of ["decision_write", "decision_get", "decision_impact", "history"]) {
    assert.ok(full.result.tools.some((tool: Row) => tool.name === name), `${name}: ${optIn}`);
  }
  // Both clients refuse Decision before sending if either handshake capability is missing.
  const absent = { choice_key: key, status: "absent", holder: null };
  assert.deepEqual(await json(project, "decision", "get", key), absent, upgrade);
  assert.deepEqual((await call("decision_get", args)).structuredContent, absent, optIn);
}

async function installedOmp() {
  // Only the installer's executable-detection gate needs a stand-in. Never run a host on PATH.
  await writeFile(resolve(root, "omp"), '#!/bin/sh\n[ "$1" = --version ] && echo "offline detection only"\n', { mode: 0o700 });
  const installation = await run([installer, "--json", "install", "--agents", "omp"], project, "", { PATH: root });
  assert.equal(installation.code, 0, installation.err);
  const report = JSON.parse(installation.out);
  assert.equal(report.agents[0].status, "configured", installation.out);
  const asset = resolve(project, ".omp/extensions/rusty-brain.ts");
  assert.equal(report.agents[0].config_path, asset);
  // Only the runtime-generated module contains the installer's absolute hooks path.
  const { default: extension } = await import(asset);
  type Handler = (event: Row, context: Row) => Promise<{ message: { content: string } } | undefined>;
  const handlers = new Map<string, Handler>();
  extension({ on: (name: string, handler: Handler) => handlers.set(name, handler) });
  await mkdir(cache, { recursive: true });
  return async (session: string) => {
    const prior = new Set(await scratchFiles("omp"));
    const branch: Row[] = [];
    const context = { cwd: project, sessionManager: { getSessionId: () => session, getBranch: () => branch } };
    const emit = async (name: string, event: Row = {}) => {
      const handler = handlers.get(name);
      assert.ok(handler, `installed bridge did not register ${name}`);
      return handler(event, context);
    };
    const reads = async () => {
      const fresh = (await scratchFiles("omp")).filter(name => !prior.has(name));
      assert.equal(fresh.length, 1, `expected one scratch for ${session}`);
      const raw = await Bun.file(resolve(cache, fresh[0])).text();
      assert.ok(!raw.includes(decoy) && !raw.includes("row locks"), "lookup body leaked into scratch");
      return (JSON.parse(raw).read_set ?? []).map((entry: Row) => [entry.id, entry.channel]);
    };
    await emit("session_start");
    return { branch, emit, reads };
  };
}

async function handoff() {
  const start = await installedOmp();
  await preflight();
  const session = "omp-handoff";
  const work = await start(session);
  // The first preparation happens while the project is empty: A cannot have been injected.
  const empty = await work.emit("before_agent_start", { prompt: goal });
  assert.ok(empty?.message.content.includes("No memory injected"));
  assert.deepEqual(await work.reads(), []);
  await writeFile(resolve(project, "db.rs"), '// production backends\nfn postgres() {\n    connect("postgres");\n}\n\nfn embedded() {\n    connect("sqlite");\n}\n');
  const first = (await call("decision_write", create)).structuredContent;
  const a = first.id;
  assert.equal(typeof a, "string");
  assert.equal(first.replay, false);
  const result = await call("decision_get", args);
  const current = result.structuredContent;
  assert.equal(current.status, "available");
  assert.equal(current.choice_key, key);
  const holder = current.holder;
  assert.equal(holder.id, a);
  assert.equal(holder.choice_key, key);
  assert.equal(holder.origin_source, "mcp");
  assert.equal(holder.origin_channel, "Mcp");
  assert.equal(holder.human_curated, false);
  assert.equal(holder.trust_class, "agent_attested");
  assert.equal(holder.content, create.content);
  assert.equal(holder.context, create.rationale);
  assert.equal(holder.source_status, "recorded_unverified");
  assert.deepEqual(holder.anchors, [anchorA]);
  const lookup = {
    toolName: "mcp__rusty_brain_decision_get", toolCallId: "production-read", input: args, isError: result.isError,
    content: result.content, details: { serverName: "rusty-brain", mcpToolName: "decision_get", structuredContent: current },
  };
  await work.emit("tool_result", lookup);
  assert.deepEqual(await work.reads(), [[a, "recalled"]]);
  const correction = "Correction: database/production: use SQLite for the embedded deployment";
  for (const [id, content] of [["goal", goal], ["correction", correction]]) {
    work.branch.push({ type: "message", id, message: { role: "user", attribution: "user", content } });
  }
  const edit = { toolName: "write", input: { path: "failover.rs" }, isError: false, content: [{ type: "text", text: "private-tool-body" }] };
  await Promise.all([work.emit("tool_result", edit), work.emit("session_shutdown")]);
  const captured = await notes(session);
  assert.equal(captured.length, 2);
  const summary = captured.find(note => note.tags.includes("session-summary"));
  const fact = captured.find(note => note.tags.includes("confirmed-decision"));
  assert.ok(summary && fact && fact.content === correction);
  assert.ok(captured.every(note => !note.choice_key && note.origin_agent === "omp" && note.trust_class === "agent_attested"));
  assert.ok(summary.content.includes(goal) && summary.content.includes("failover.rs"));
  assert.doesNotMatch(summary.content, /private-tool-body|row locks/);
  assert.deepEqual(await sources(summary.id), [a]);
  assert.equal(holder.contested, false);
  assert.deepEqual(await json(project, "decision", "get", key), current);

  const lookupOnly = await start("omp-lookup-only");
  await lookupOnly.emit("tool_result", lookup);
  assert.deepEqual(await lookupOnly.reads(), [[a, "recalled"]]);
  await lookupOnly.emit("session_shutdown");
  assert.deepEqual(await notes("omp-lookup-only"), []);
  const injection = await start("omp-injected");
  const prepared = await injection.emit("before_agent_start", { prompt: create.content });
  assert.ok(prepared?.message.content.includes(a));
  const injected = await injection.reads();
  assert.ok(injected.every(([, channel]: string[]) => channel === "injected"));
  assert.ok(injected.some(([id]: string[]) => id === a));
  await injection.emit("session_shutdown");
  assert.deepEqual(await notes("omp-injected"), []);

  const rejected = await start("omp-rejected");
  const restricted = { status: "restricted", choice_key: key, reason: "quarantined", holder: null };
  for (const invalid of [
    { ...lookup, content: [{ type: "text", text: JSON.stringify(restricted) }],
      details: { ...lookup.details, structuredContent: restricted } },
    { ...lookup, content: [{ type: "text", text: "{" }] },
    { ...lookup, details: { ...lookup.details, structuredContent: { ...current, status: "restricted" } } },
    { ...lookup, isError: true }, { ...lookup, truncated: true }, { ...lookup, content: [] },
    { ...lookup, input: { choice_key: "database/staging" } },
    { ...lookup, content: [{ type: "text", text: "x".repeat(256 * 1024 + 1) }] },
    { ...lookup, details: { ...lookup.details, serverName: "foreign" } },
    { ...lookup, toolName: "mcp__rusty_brain_decision_write" },
  ]) await rejected.emit("tool_result", invalid);
  await rejected.emit("tool_result", { ...edit, input: { path: "control.rs" } });
  assert.deepEqual(await rejected.reads(), []);
  await rejected.emit("session_shutdown");
  const denied = await notes("omp-rejected");
  assert.equal(denied.length, 1);
  assert.ok(denied[0].content.includes("control.rs"));
  assert.deepEqual(await sources(denied[0].id), []);

  await json(project, "link", fact.id, a, "--type", "contradicts", "--reason", reason);
  const contested = await call("decision_get", args);
  // Preparing the injection-only control can append local verification observations.
  const disputed = contested.structuredContent.holder;
  assert.deepEqual(disputed, { ...holder, observations: disputed.observations, contested: true });
  const readOnly = await start("omp-read-only");
  await readOnly.emit("tool_result", { ...lookup, content: contested.content,
    details: { ...lookup.details, structuredContent: contested.structuredContent } });
  assert.deepEqual(await readOnly.reads(), [[a, "recalled"]]);
  const warning = await readOnly.emit("before_agent_start", { prompt: create.content });
  assert.ok(warning?.message.content.split("\n").some(line => line.startsWith(`- ${a} `) && line.includes("[contested]")));
  assert.ok((await readOnly.reads()).some(([id, channel]: string[]) => id === a && channel === "recalled"));
  await readOnly.emit("session_shutdown");
  assert.deepEqual(await notes("omp-read-only"), []);

  const beforeReplace = await json(project, "decision", "get", key);
  assert.equal(beforeReplace.status, "available");
  const dispute = await json(project, "history", a);
  assert.ok(dispute.edges.some((edge: Row) => edge.local === a && edge.other === fact.id
    && edge.link_type === "Contradicts" && edge.outbound === false && edge.reason === reason));
  assert.deepEqual(beforeReplace.holder, { ...disputed, observations: beforeReplace.holder.observations });
  const replace = ["--json", "decision", "write", key, "Use SQLite", "--rationale", reason, "--file", "db.rs:6-8",
    "--supersedes", a, "--request-id", "replace-pg"];
  const receipt = await run([cli, ...replace]);
  assert.equal(receipt.code, 0, receipt.err);
  const second = JSON.parse(receipt.out);
  const b = second.id;
  assert.equal(typeof b, "string");
  assert.ok(b !== a && second.replay === false);
  assert.deepEqual(await json(project, ...replace.slice(1)), { id: b, replay: true });
  const stale = await run([cli, ...replace.slice(0, -1), "stale-write"]);
  assert.notEqual(stale.code, 0);
  assert.match(stale.err, /stale_plan/);
  assert.deepEqual((await call("decision_write", create)).structuredContent, { id: a, replay: true });
  const latest = (await call("decision_get", args)).structuredContent;
  assert.equal(latest.status, "available");
  assert.equal(latest.choice_key, key);
  assert.equal(latest.holder.choice_key, key);
  assert.equal(latest.holder.id, b);
  assert.equal(latest.holder.content, "Use SQLite");
  assert.equal(latest.holder.context, reason);
  assert.equal(latest.holder.trust_class, "agent_attested");
  assert.equal(latest.holder.origin_source, "cli");
  assert.equal(latest.holder.origin_channel, "Cli");
  assert.equal(latest.holder.human_curated, false);
  assert.equal(latest.holder.source_status, "recorded_unverified");
  assert.equal(latest.holder.contested, false);
  assert.equal(latest.holder.dependency_review, false);
  assert.deepEqual(latest.holder.anchors, [anchorB]);
  const { history } = (await call("history", { id: a })).structuredContent;
  assert.deepEqual(history.chain.map((note: Note) => note.id), [a, b]);
  const [old, successor] = history.chain;
  assert.ok(old.archived && !old.current && old.superseded_by === b && successor.current);
  assert.equal(old.evidence.content, create.content);
  assert.equal(old.evidence.trust_class, "agent_attested");
  assert.equal(old.evidence.origin_channel, "Mcp");
  assert.equal(old.evidence.context, create.rationale);
  assert.equal(old.evidence.source_status, "recorded_unverified");
  assert.deepEqual(old.evidence.anchors, [anchorA]);
  assert.deepEqual(successor.predecessors, [a]);
  const impact = (await call("decision_impact", { source_id: a })).structuredContent;
  assert.equal(impact.source_id, a);
  assert.equal(impact.truncated, false);
  assert.deepEqual(impact.items.map((note: Note) => note.id), [summary.id]);
  assert.equal(impact.items[0].snoozed, false);
  assert.ok(impact.items[0].events.some((event: Row) => event.event === "superseded"));
  assert.deepEqual((await call("decision_impact", { source_id: b })).structuredContent.items, []);
  assert.deepEqual(await sources(summary.id), [a]);
  const pending = await json(project, "review");
  assert.ok(pending.items.some((item: { reason: string; members: Note[]; dependencies: Row[] }) =>
    item.reason === "dependency_changed" && item.members.some(member => member.id === summary.id)
    && item.dependencies.some(source => source.id === a && source.event === "superseded")));
  const recall = await run([cli, "recall", goal, "--tags", "session-summary"]);
  assert.equal(recall.code, 0, recall.err);
  assert.ok(recall.out.split("\n").some(line => line.includes(summary.id) && line.includes("[dependency-review]")),
    "returning S must visibly flag S, not the replacement");
  for (const [agent, route] of [["claude-code", "mcp"], ["omp", "mcp"], ["codex", "cli"], ["opencode", "mcp"]]) {
    const fresh = route === "cli" ? await json(project, "decision", "get", key) : (await call("decision_get", args)).structuredContent;
    assert.deepEqual(fresh, latest, `${agent} explicit ${route} read`);
  }
  assert.deepEqual(await json(other, "decision", "get", key), { choice_key: key, status: "absent", holder: null });
  assert.equal((await call("decision_get", args, other)).structuredContent.status, "absent");
  assert.deepEqual((await call("decision_impact", { source_id: a }, other)).structuredContent.items, []);
  assert.deepEqual((await json(other, "review")).items, []);
  for (const id of [a, b, summary.id]) assert.equal(await json(other, "get", id), null);
  const isolated = await json(other, "recall", goal);
  assert.deepEqual(Array.isArray(isolated) ? isolated : isolated.results, []);
  await replayAdapters(summary.id);
}

async function replayAdapters(summary: string) {
  // Localize recorded paths. The writer and inspectors above never manufacture hook provenance.
  const prompt = await fixture("claude_code/user_prompt_submit");
  const event = { ...prompt, cwd: project, transcript_path: resolve(project, "session.jsonl"), prompt: goal };
  const reply = await hook("claude-code", event);
  assert.equal(reply.hookSpecificOutput.hookEventName, "UserPromptSubmit");
  assert.ok(reply.hookSpecificOutput.additionalContext.split("\n").some((line: string) =>
    line.startsWith(`- ${summary} `) && line.includes("[dependency-review]")));
  const isolated = await hook("claude-code", { ...event, cwd: other, transcript_path: resolve(other, "session.jsonl") }, other);
  assert.ok(isolated.hookSpecificOutput.additionalContext.includes("No memory injected"));
  assert.doesNotMatch(isolated.hookSpecificOutput.additionalContext, /\[dependency-review\]|^- [a-f0-9-]{36} /m);
  const stop = await fixture("claude_code/stop");
  await hook("claude-code", { ...stop, cwd: project, transcript_path: event.transcript_path });
  assert.deepEqual(await notes(stop.session_id), []);

  const patch = await fixture("codex/post_tool_use_apply_patch_multifile");
  for (const edit of [await fixture("codex/post_tool_use_apply_patch"), patch]) {
    await hook("codex", { ...edit, cwd: project, transcript_path: resolve(project, "codex.jsonl") });
  }
  // Synthetic unqualified Stop is a no-op, not a fabricated native fold.
  await hook("codex", { session_id: patch.session_id, cwd: project, hook_event_name: "Stop" });
  const files = await scratchFiles("codex");
  assert.equal(files.length, 1);
  assert.deepEqual((await Bun.file(resolve(cache, files[0])).json()).files, ["notes.txt", "alpha.txt", "beta.txt"]);
  assert.deepEqual(await notes(patch.session_id), []);

  const idle = await fixture("opencode/session_idle");
  for (const name of ["tool_execute_after", "tool_execute_after_apply_patch"]) {
    const tool = await fixture(`opencode/${name}`);
    if (tool.args.workdir) tool.args.workdir = project;
    await hook("opencode", { ...tool, directory: project });
  }
  await hook("opencode", { ...idle, directory: project });
  const folded = await notes(idle.sessionID);
  assert.equal(folded.length, 1);
  assert.equal(folded[0].origin_agent, "opencode");
  assert.ok(folded[0].content.includes("echo hi") && folded[0].content.includes("notes.txt"));
  await hook("opencode", { ...idle, directory: project });
  assert.deepEqual((await notes(idle.sessionID)).map(note => note.id), [folded[0].id]);
}

try {
  for (const cwd of [project, other]) {
    await mkdir(cwd);
    const init = await run(["git", "init", "-q"], cwd);
    assert.equal(init.code, 0, init.err);
  }
  process.chdir(project);
  // A real non-decision executable must fail the same preflight as an outdated CLI.
  await assert.rejects(checkCli(installer), /upgrade the selected CLI/);
  await checkCli(cli);
  const version = await run([cli, "--version"]);
  assert.equal(version.code, 0, version.err);
  const daemon = Bun.spawn([cli, "serve"], { cwd: project, env, stdout: "ignore", stderr: "ignore" });
  try {
    // Never use an auto-starting CLI as the readiness probe: the harness owns and reaps this daemon.
    for (let attempt = 0; !(await readdir(root)).includes("rb.sock"); attempt++) {
      assert.ok(attempt < 200 && daemon.exitCode === null, "isolated daemon failed to bind");
      await Bun.sleep(25);
    }
    await handoff();
    assert.equal(daemon.exitCode, null, "isolated server exited during replay");
  } finally {
    daemon.kill();
    await daemon.exited;
  }
  console.log(JSON.stringify({
    client_interoperability: "passed", cli: version.out.trim(), daemon_contract: 5, native_parity: "blocked: offline replay only",
    host_authorization: "not exercised; MCP opt-in is server-side only",
    preflight: "v5 exact decision calls require agent_decisions + anchors; default MCP blocked, opt-in verified",
    "claude-code": { explicit: "opt-in MCP create/read", adapter: "2.1.175 prompt + Stop replay", native: "not run" },
    omp: { explicit: "opt-in MCP read", adapter: "installed asset, synthetic callbacks, detector only", native: "no host version tested; discovery and model delivery not run" },
    codex: { explicit: "CLI read/replace", adapter: "0.144.1 recorded patch replay; synthetic Stop inert", native: "ordinary fold and prompt blocked" },
    opencode: { explicit: "opt-in MCP read/history/impact, CLI recall", adapter: "1.17.5 directory-bound projection + derived patch + repeated idle", native: "plugin discovery and prompt blocked" },
  }));
} finally {
  process.chdir(root + "/..");
  await rm(root, { recursive: true, force: true });
}
