import { expect, test } from "bun:test";
import assert from "node:assert/strict";
import FixtureLogger from "../fixtures/opencode-logger/plugin.js";

test("the offline collector refuses to start without a callable harness sink", async () => {
  for (const emit of [undefined, "fixture.log"]) {
    await assert.rejects(FixtureLogger({ emit }), /fixture sink required/);
  }
});

test("malformed or conflicting lifecycle identities never reach the sink", async () => {
  const rows: unknown[] = [];
  const hooks = await FixtureLogger({ emit: (row: unknown) => rows.push(row) });
  const info = { id: "s", directory: "/fixture/project" };
  for (const properties of [
    { sessionID: "s", info: null },
    { sessionID: "s", info: [] },
    { sessionID: "invalid id" },
    { sessionID: null, info },
    { sessionID: "s", directory: "/fixture/other", info },
  ]) {
    await hooks.event({ event: { type: "session.created", properties } });
  }
  const properties = { sessionID: "s", directory: info.directory, info };
  const created = { event: { type: "session.created", properties } };
  await hooks.event(created);
  expect(rows).toEqual([{ callback: "event", args: [created] }]);
});

test("only lifecycle events and tool-after reach the fixture sink in arrival order", async () => {
  const rows: string[] = [];
  const hooks = await FixtureLogger({ emit: (row: unknown) => rows.push(JSON.stringify(row)) });
  const info = { id: "s", directory: "/fixture/project" };
  const created = { event: { type: "session.created", properties: { info } } };
  const idle = { event: { type: "session.idle", properties: { sessionID: "s" } } };
  const compacted = { event: { type: "session.compacted", properties: { sessionID: "s" } } };
  const deleted = { event: { type: "session.deleted", properties: { info } } };
  const input = { sessionID: "s", tool: "bash", args: {} };
  const output = { output: "<redacted>" };

  await hooks.event(created);
  await hooks.event({ event: { type: "message.part.updated", properties: { sessionID: "s" } } });
  await hooks.event(idle);
  await hooks.event(null);
  await hooks.event({ event: { type: "session.idle" } });
  await hooks.event({ event: { type: "session.deleted", properties: { info: {} } } });
  await hooks.event({ event: { type: "session.created", properties: { sessionID: "other", info } } });
  await hooks.event(idle, {});
  await hooks["tool.execute.after"](input, output);
  await hooks.event({ event: { type: "session.updated", properties: { info } } });
  await hooks.event(compacted);
  await hooks.event(idle);
  await hooks.event(deleted);

  expect(rows.map(row => JSON.parse(row))).toEqual([
    { callback: "event", args: [created] },
    { callback: "event", args: [idle] },
    { callback: "tool.execute.after", args: [input, output] },
    { callback: "event", args: [compacted] },
    { callback: "event", args: [idle] },
    { callback: "event", args: [deleted] },
  ]);
});
