import { appendFile, realpath, rm, writeFile } from "node:fs/promises";

const envelope = JSON.parse(await Bun.stdin.text()) as Record<string, unknown>;
if (process.argv.slice(2).join(" ") !== "--agent omp"
  || typeof envelope.cwd !== "string"
  || await realpath(envelope.cwd) !== await realpath(process.cwd())) process.exit(41);
const log = process.env.RB_OMP_FIXTURE_LOG;
if (!log) process.exit(42);
const namespace = process.env.RUSTY_BRAIN_NAMESPACE ?? envelope.cwd;
if (envelope.type === "project_binding") {
  if (await Bun.file(log + ".reject-probe").exists()) {
    await rm(log + ".reject-probe");
    process.exit(1);
  }
  console.log(JSON.stringify({ continue: true, namespace, message: "never inject a binding response" }));
  process.exit(0);
}
if (envelope.expected_namespace !== namespace) process.exit(43);
await appendFile(log, `${JSON.stringify({ phase: "received", envelope })}\n`);
const prompt = envelope.prompt;
if (prompt === "fixture/discard-correction") {
  await writeFile(log + ".reject-probe", "");
  console.log(JSON.stringify({ continue: true, prepared: true, message: "obsolete preview" }));
  process.exit(0);
}
if (prompt === "fixture/empty") {
  console.log(JSON.stringify({ continue: true, prepared: true }));
  process.exit(0);
}
if (prompt === "fixture/nonzero") {
  console.log(JSON.stringify({ message: "must not inject failed output" }));
  process.exit(7);
}
if (prompt === "fixture/malformed") {
  console.log("{not valid JSON");
  process.exit(0);
}
if (prompt === "fixture/no-message") {
  console.log(JSON.stringify({ message: 12 }));
  process.exit(0);
}
if (prompt === "fixture/oversize") {
  console.log(JSON.stringify({ message: "x".repeat(512 * 1024) }));
  process.exit(0);
}
if (prompt === "fixture/timeout") {
  process.on("SIGTERM", () => undefined);
  await Bun.sleep(30_000);
  console.log(JSON.stringify({ message: "must not inject late output" }));
  process.exit(0);
}
if (envelope.type === "tool_result") {
  await Bun.sleep(40);
  await appendFile(log, `${JSON.stringify({ phase: "captured", session_id: envelope.session_id })}\n`);
}
if (envelope.type === "before_agent_start") {
  if (prompt === "alpha") await Bun.sleep(40);
  const dynamic = prompt === "alpha" ? "Stored alpha decision" : "Stored β decision 𐐀";
  const stable = envelope.startup === true && envelope.session_id === "stable-session"
    ? "Stored stable project decision" : undefined;
  console.log(JSON.stringify({ continue: true, prepared: true, message: [stable, dynamic].filter(Boolean).join("\n") }));
} else {
  console.log(JSON.stringify({ continue: true }));
}
