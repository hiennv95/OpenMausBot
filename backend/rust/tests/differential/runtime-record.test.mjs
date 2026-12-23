import assert from "node:assert/strict";
import { test } from "node:test";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { removeTempDir } from "../../../../server/testing/cleanup.ts";
import { begin, dump, end, engine, enqueue, FAR, fresh, playNode, playRust, tick } from "./runtime-record-rig.mjs";

const SCENARIOS = {
  "a hand-off answered": [begin(), enqueue("c1"), end(), engine("c1", { ok: true, text: "answer one" }), tick, tick],
  "a notice that nothing comes back from": [begin(), enqueue("c1", { mode: "notify", reply: "none" }), end(), tick, tick],
  "a hand-off that fails": [begin(), enqueue("c1"), end(), engine("c1", { ok: false, text: "boom" }), tick, tick],
  "a hand-off that fails for work no person waits on": [begin("R1", "outside"), enqueue("c1"), end(), engine("c1", { ok: false, text: "it broke" }), tick, tick],
  "a hand-off stalled": [begin(), enqueue("c1"), end(), engine("c1", { ok: false, stalled: true, text: "stuck" }), tick, tick],
  "a hand-off stopped while it is queued": [begin(), enqueue("c1"), end(), { op: "cancel_direct", thread: "R1", reason: "Stopped by Far" }, tick],
  "a hand-off stopped while it runs": [begin(), enqueue("c1"), end(), engine("c1", { hold: true }), tick, { op: "cancel_direct", thread: "R1", reason: "Stopped by Far" }, tick],
  "one hand-off stopped by its own id": [begin(), enqueue("c1"), enqueue("c2", { target: { botId: "bot-2", threadId: "work-2" } }), end(), { op: "stop_handoff", alias: "c1" }, tick, tick],
  "two hand-offs for the same conversation": [begin(), enqueue("c1"), enqueue("c2", { text: "second" }), end(), engine("c1", { hold: true }), tick, tick,
    { op: "release", alias: "c1", result: { ok: true, text: "one" } }, tick, tick],
  "the same hand-off twice, and one to a bot that is not a teammate's ancestor": [begin(), enqueue("c1"), enqueue("again", { text: "work for c1" }), enqueue("back", { target: { botId: FAR, threadId: "R9" }, reply: "resume" }), end(), tick, tick],
  "a hand-off after its requester ended": [begin(), end(), enqueue("late"), tick],
  "a hand-off to a place's own bot with a different level": [begin(), enqueue("c1", { level: "edits" }), end(), tick, tick],
};

const MUST_SHOW = {
  "a hand-off answered": ["completed: done", "woken"],
  "a notice that nothing comes back from": ["completed: done"],
  "a hand-off that fails": ["failed: provider_error", "woken"],
  "a hand-off that fails for work no person waits on": ["failed: provider_error"],
  "a hand-off stalled": ["failed: stalled"],
  "a hand-off stopped while it is queued": ["cancelled: stopped"],
  "a hand-off stopped while it runs": ["running: turn 1", "cancelled: stopped"],
  "one hand-off stopped by its own id": ["cancelled: stopped — Stopped by user", "completed: done"],
  "two hand-offs for the same conversation": ["an earlier turn in its conversation is running"],
  "a hand-off after its requester ended": ["completed: done"],
};

for (const [name, ops] of Object.entries(SCENARIOS)) {
  test(`Rust writes the rows pinned Node writes: ${name}`, async (t) => {
    const [theirs, ours] = [await fresh(), await fresh()];
    t.after(() => Promise.all([removeTempDir(theirs), removeTempDir(ours)]));
    const nodePlayed = await playNode(theirs, ops);
    const rustPlayed = await playRust(ours, ops);
    const expected = dump(theirs, nodePlayed);
    assert.ok(expected.assignments.length > 0);
    for (const phrase of MUST_SHOW[name] ?? []) assert.ok(expected.events.some((row) => row.includes(phrase)), `the scenario must reach "${phrase}"`);
    assert.deepEqual(dump(ours, rustPlayed), expected);
  });
}

const SPLIT = [begin(), enqueue("c1"), enqueue("c2", { target: { botId: "bot-2", threadId: "work-2" } }), end(), engine("c1", { hold: true }), tick];
const AFTER = [{ op: "release", alias: "c1", result: { ok: true, text: "one" } }, tick, tick];

test("Node goes on correctly from rows Rust left, and the reverse", async (t) => {
  const dirs = await Promise.all([fresh(), fresh(), fresh(), fresh()]);
  t.after(() => Promise.all(dirs.map(removeTempDir)));
  const [base, rustThenNode, nodeThenRust, whole] = dirs;
  const rows = (dir, played) => ({ ...dump(dir, { aliases: played.aliases }), results: undefined, reads: undefined });
  const expected = rows(whole, await playNode(whole, [...SPLIT, ...AFTER]));

  const first = await playRust(rustThenNode, SPLIT.slice(0, 4));
  const second = await playNode(rustThenNode, [...SPLIT.slice(4), ...AFTER], first.aliases);
  assert.deepEqual(rows(rustThenNode, second), expected, "Rust started it, Node finished it (no turn was running at the cut)");

  const firstNode = await playNode(nodeThenRust, SPLIT.slice(0, 4));
  const secondRust = await playRust(nodeThenRust, [...SPLIT.slice(4), ...AFTER], firstNode.aliases);
  assert.deepEqual(rows(nodeThenRust, secondRust), expected, "Node started it, Rust finished it");
  void base;
});

test("a turn running at a restart: Node's reconcile over Rust's rows is its reconcile over its own", async (t) => {
  const dirs = await Promise.all([fresh(), fresh()]);
  t.after(() => Promise.all(dirs.map(removeTempDir)));
  const [nodeOnly, crossed] = dirs;
  const head = [begin(), enqueue("c1"), end(), engine("c1", { hold: true }), tick];
  const tail = [engine("c1", { ok: true, text: "again" }), tick, tick];
  const baseline = await playNode(nodeOnly, [...head, { op: "restart" }, ...tail]);
  const { aliases } = await playRust(crossed, head);
  const finished = await playNode(crossed, tail, aliases);
  const rows = (dir, played) => dump(dir, { aliases: played.aliases });
  assert.deepEqual(rows(crossed, finished), rows(nodeOnly, baseline));
});

test("Rust leaves a turn a restart cut where it is, as the registry says: it does not resume it", async (t) => {
  const dir = await fresh();
  t.after(() => removeTempDir(dir));
  const head = [begin(), enqueue("c1"), end(), engine("c1", { hold: true }), tick];
  const { aliases } = await playNode(dir, head);
  const row = (id) => new DatabaseSync(join(dir, "runtime.db"), { readOnly: true }).prepare("SELECT status FROM assignments WHERE id = ?").get(id).status;
  assert.equal(row(aliases.c1), "running");
  await playRust(dir, [{ op: "tick" }], aliases);
  assert.equal(row(aliases.c1), "running", "Rust started and settled nothing for it");
});
