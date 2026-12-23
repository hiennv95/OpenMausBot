import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";
import { importUpstream } from "../../../../verification/upstream-source.mjs";
import { removeTempDir } from "../../../../server/testing/cleanup.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const writer = join(dirname(binary), "examples", "runtime_record");
const { RuntimeCoordinator } = await importUpstream("server/runtime-coordinator.ts");

const flush = async () => { for (let n = 0; n < 5; n += 1) await new Promise((resolve) => setImmediate(resolve)); };

const FAR = "link-0a1b2c3d-farbot";
const opener = (kind = "person") => ({
  origin: { kind, source: "peer", ref: "far-thread" },
  requester: { kind: "external_runtime", runId: "R1", botId: FAR, threadId: "R1" },
});
const begin = (id = "R1", kind) => ({ op: "begin", id, address: { botId: FAR, threadId: id }, brief: "please do it", level: "ask", opener: opener(kind) });
const enqueue = (as, extra = {}) => ({ op: "enqueue", as, source: { botId: FAR, threadId: "R1" }, generation: "R1", target: { botId: "bot-1", threadId: "work-1" },
  text: `work for ${as}`, mode: "work", reply: "poll", standing: true, doneWhen: "it is done", level: "ask", ...extra });
const end = (id = "R1") => ({ op: "end", id, ok: true, text: "" });
const tick = { op: "tick" };
const engine = (alias, result) => ({ op: "engine", alias, result });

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

async function playNode(dir, ops, known = {}) {
  const aliases = { ...known };
  const scripts = new Map();
  const held = new Map();
  let level = "ask";
  const aliasOf = (id) => Object.entries(aliases).find(([, value]) => value === id)?.[0];
  const host = {
    validate: () => undefined, busy: () => false,
    run(node, resumed, signal) {
      const result = scripts.get(aliasOf(node.id)) ?? { ok: true, text: "done" };
      if (!result.hold) return Promise.resolve({ ok: result.ok, text: result.text, ...(result.stalled ? { stalled: true } : {}) });
      return new Promise((resolve) => {
        signal.addEventListener("abort", () => { held.delete(node.id); resolve({ ok: false, text: "Coordinated work was stopped" }); }, { once: true });
        held.set(node.id, resolve);
      });
    },
    park() {}, report() {}, changed() {}, names: (node, parent) => ({ requester: parent?.botId ?? "person", assignee: node.botId, person: "person" }),
    levelOf: () => ({ level }), chiefOf: () => false,
  };
  const open = () => new RuntimeCoordinator({ dataDir: dir, host, log: () => {} });
  let coordinator = open();
  for (const step of ops) {
    switch (step.op) {
      case "begin": coordinator.beginTurn({ id: step.id, address: step.address, brief: step.brief, level: step.level, origin: { kind: "person" }, opener: step.opener }); break;
      case "enqueue": {
        level = step.level;
        try {
          const { node } = coordinator.enqueue(step.source, step.generation, undefined, step.target, step.text,
            { mode: step.mode, ...(step.reply ? { reply: step.reply } : {}), ...(step.standing ? { thread: "standing" } : {}), ...(step.doneWhen ? { doneWhen: step.doneWhen } : {}) });
          if (step.as) aliases[step.as] = node.id;
        } catch { /* a refusal leaves no row */ }
        break;
      }
      case "end": coordinator.endTurn(aliases[step.id] ?? step.id, { ok: step.ok, text: step.text }); break;
      case "engine": scripts.set(step.alias, step.result); break;
      case "tick": coordinator.tick(); await flush(); break;
      case "release": held.get(aliases[step.alias])?.({ ok: step.result.ok, text: step.result.text }); await flush(); break;
      case "cancel_direct": coordinator.cancelDirect(step.thread, step.reason); await flush(); break;
      case "stop_handoff": coordinator.stopHandoff(aliases[step.alias]); await flush(); break;
      case "restart": coordinator.close(); coordinator = open(); break;
      default: throw new Error(`unknown op ${step.op}`);
    }
  }
  coordinator.close();
  return aliases;
}

async function playRust(dir, ops, known = {}) {
  assert.ok(existsSync(writer), `build the writer first: cargo build --release --example runtime_record (expected ${writer})`);
  const file = join(dir, "scenario.json");
  await writeFile(file, JSON.stringify({ ops, aliases: known }));
  const printed = execFileSync(writer, [dir, file], { encoding: "utf8" });
  return JSON.parse(printed.trim().split("\n").at(-1));
}

const TIMES = new Set(["createdAt", "startedAt", "lastActivityAt", "finishedAt", "reportedAt", "since", "at", "resetsAt", "remindedAt"]);
const mask = (value, key) => {
  if (Array.isArray(value)) return value.map((one) => mask(one));
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([name, one]) => [name, mask(one, name)]));
  return TIMES.has(key) && typeof value === "number" ? "<ms>" : value;
};

/** Every row of the three tables, read the same way for both writers; ids and times named, nothing else changed. */
function dump(dir, aliases) {
  const db = new DatabaseSync(join(dir, "runtime.db"), { readOnly: true });
  const names = new Map();
  for (const [alias, id] of Object.entries(aliases).sort(([left], [right]) => left.localeCompare(right))) if (!names.has(id)) names.set(id, `<${alias}>`);
  let seen = 0;
  const label = (text) => text.replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gu, (id) => {
    if (!names.has(id)) names.set(id, `<id${seen += 1}>`);
    return names.get(id);
  });
  const assignments = db.prepare("SELECT * FROM assignments ORDER BY created_at, rowid").all().map((row) => label(JSON.stringify({
    ...row, created_at: "<ms>", finished_at: row.finished_at === null ? null : "<ms>", json: mask(JSON.parse(row.json)) })));
  const events = db.prepare("SELECT * FROM assignment_events ORDER BY id").all().map((row) => label(JSON.stringify({ ...row, at: "<ms>" })));
  const inbox = db.prepare("SELECT * FROM inbox ORDER BY created_at, rowid").all().map((row) => label(JSON.stringify({
    ...row, created_at: "<ms>", delivered_at: row.delivered_at === null ? null : "<ms>" })));
  db.close();
  return { assignments, events, inbox };
}

const fresh = () => mkdtemp(join(tmpdir(), "omb-runtime-record-"));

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
    const nodeAliases = await playNode(theirs, ops);
    const rustAliases = await playRust(ours, ops);
    const expected = dump(theirs, nodeAliases);
    assert.ok(expected.assignments.length > 0);
    for (const phrase of MUST_SHOW[name] ?? []) assert.ok(expected.events.some((row) => row.includes(phrase)), `the scenario must reach "${phrase}"`);
    assert.deepEqual(dump(ours, rustAliases), expected);
  });
}

const SPLIT = [begin(), enqueue("c1"), enqueue("c2", { target: { botId: "bot-2", threadId: "work-2" } }), end(), engine("c1", { hold: true }), tick];
const AFTER = [{ op: "release", alias: "c1", result: { ok: true, text: "one" } }, tick, tick];

test("Node goes on correctly from rows Rust left, and the reverse", async (t) => {
  const dirs = await Promise.all([fresh(), fresh(), fresh(), fresh()]);
  t.after(() => Promise.all(dirs.map(removeTempDir)));
  const [base, rustThenNode, nodeThenRust, whole] = dirs;
  const wholeAliases = await playNode(whole, [...SPLIT, ...AFTER]);
  const expected = dump(whole, wholeAliases);

  const first = await playRust(rustThenNode, SPLIT.slice(0, 4));
  const second = await playNode(rustThenNode, [...SPLIT.slice(4), ...AFTER], first);
  assert.deepEqual(dump(rustThenNode, second), expected, "Rust started it, Node finished it (no turn was running at the cut)");

  const firstNode = await playNode(nodeThenRust, SPLIT.slice(0, 4));
  const secondRust = await playRust(nodeThenRust, [...SPLIT.slice(4), ...AFTER], firstNode);
  assert.deepEqual(dump(nodeThenRust, secondRust), expected, "Node started it, Rust finished it");
  void base;
});

test("a turn running at a restart: Node's reconcile over Rust's rows is its reconcile over its own", async (t) => {
  const dirs = await Promise.all([fresh(), fresh()]);
  t.after(() => Promise.all(dirs.map(removeTempDir)));
  const [nodeOnly, crossed] = dirs;
  const head = [begin(), enqueue("c1"), end(), engine("c1", { hold: true }), tick];
  const tail = [engine("c1", { ok: true, text: "again" }), tick, tick];
  const baseline = await playNode(nodeOnly, [...head, { op: "restart" }, ...tail]);
  const aliases = await playRust(crossed, head);
  const finished = await playNode(crossed, tail, aliases);
  assert.deepEqual(dump(crossed, finished), dump(nodeOnly, baseline));
});

test("Rust leaves a turn a restart cut where it is, as the registry says: it does not resume it", async (t) => {
  const dir = await fresh();
  t.after(() => removeTempDir(dir));
  const head = [begin(), enqueue("c1"), end(), engine("c1", { hold: true }), tick];
  const aliases = await playNode(dir, head);
  const row = (id) => new DatabaseSync(join(dir, "runtime.db"), { readOnly: true }).prepare("SELECT status FROM assignments WHERE id = ?").get(id).status;
  assert.equal(row(aliases.c1), "running");
  await playRust(dir, [{ op: "tick" }], aliases);
  assert.equal(row(aliases.c1), "running", "Rust started and settled nothing for it");
});
