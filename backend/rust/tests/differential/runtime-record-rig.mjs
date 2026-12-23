// Plays one scripted sequence through pinned Node's own coordinator over `runtime.db`, or through the Rust record writer
// (examples/runtime_record.rs), and reads every row of the three tables the same way for both.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";
import { importUpstream } from "../../../../verification/upstream-source.mjs";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
export const writer = join(dirname(binary), "examples", "runtime_record");
const { RuntimeCoordinator } = await importUpstream("server/runtime-coordinator.ts");

export const START = 1_700_000_000_000;
const flush = async () => { for (let n = 0; n < 5; n += 1) await new Promise((resolve) => setImmediate(resolve)); };

export const FAR = "link-0a1b2c3d-farbot";
export const opener = (kind = "person") => ({
  origin: { kind, source: "peer", ref: "far-thread" },
  requester: { kind: "external_runtime", runId: "R1", botId: FAR, threadId: "R1" },
});
/** A request a person made in their own chat to `bot`: the asking turn, not work taken in from another place. */
export const asked = (kind = "person", quote = "ask bob to review it") => ({
  origin: { kind, source: "chat", ref: "chat-a", ...(kind === "person" ? { quote } : {}) },
  requester: { kind: "person" },
});
export const begin = (id = "R1", kind, extra = {}) => ({ op: "begin", id, address: { botId: FAR, threadId: id }, brief: "please do it", level: "ask", opener: opener(kind), ...extra });
export const beginAsk = (id = "R1", bot = "bot-a", kind = "person", quote) => ({ op: "begin", id, address: { botId: bot, threadId: `t-${bot}` }, brief: "ask the teammates", level: "ask", opener: asked(kind, quote) });
export const enqueue = (as, extra = {}) => ({ op: "enqueue", as, source: { botId: FAR, threadId: "R1" }, generation: "R1", target: { botId: "bot-1", threadId: "work-1" },
  text: `work for ${as}`, mode: "work", reply: "poll", standing: true, doneWhen: "it is done", level: "ask", ...extra });
/** From the asking turn `from` (a root begun with beginAsk) to bot `to`, in a thread of its own. */
export const ask = (as, to = "bot-b", extra = {}) => ({ op: "enqueue", as, source: { botId: "bot-a", threadId: "t-bot-a" }, generation: "R1", target: { botId: to, threadId: `w-${to}` },
  text: `ask ${as}`, mode: "work", standing: false, level: "ask", ...extra });
export const end = (id = "R1") => ({ op: "end", id, ok: true, text: "" });
export const tick = { op: "tick" };
export const engine = (alias, result) => ({ op: "engine", alias, result });
export const status = (alias) => ({ op: "status", alias });
export const release = (alias, result = { ok: true, text: "one" }) => ({ op: "release", alias, result });

export async function playNode(dir, ops, known = {}, setup = {}) {
  const aliases = { ...known };
  const scripts = new Map();
  const held = new Map();
  const blocked = new Map();
  const holds = new Map();
  const results = [];
  const reads = [];
  const clock = { at: START };
  let level = "ask";
  const aliasOf = (id) => Object.entries(aliases).find(([, value]) => value === id)?.[0];
  const host = {
    validate: (node) => blocked.get(node.botId), busy: (node) => !setup.wakes && node.status === "resume",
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
  const handoffLimit = { refusal: (botId, open) => { const rule = holds.get(botId); return rule && open() >= rule.atOpen ? rule.text : undefined; } };
  const open = () => new RuntimeCoordinator({ dataDir: dir, host, handoffLimit, log: () => {}, now: () => clock.at, ...(setup.limits ? { runtimeLimits: setup.limits } : {}) });
  let coordinator = open();
  for (const step of ops) {
    switch (step.op) {
      case "begin":
        coordinator.beginTurn({ id: step.id, address: step.address, brief: step.brief, level: step.level, origin: { kind: "person" }, opener: step.opener });
        aliases[step.id] ??= step.id;
        break;
      case "enqueue": {
        level = step.level;
        try {
          const { node, duplicate } = coordinator.enqueue(step.source, aliases[step.generation] ?? step.generation, undefined, step.target, step.text,
            { mode: step.mode, ...(step.reply ? { reply: step.reply } : {}), ...(step.standing ? { thread: "standing" } : {}), ...(step.doneWhen ? { doneWhen: step.doneWhen } : {}),
              ...(step.rework ? { rework: true } : {}), ...(step.ownThread ? { ownThread: true } : {}) });
          if (step.as && !duplicate) aliases[step.as] = node.id;
          results.push({ as: step.as, ok: true, duplicate, node: node.id });
        } catch (error) { results.push({ as: step.as, ok: false, error: error.message }); }
        break;
      }
      case "end": coordinator.endTurn(aliases[step.id] ?? step.id, { ok: step.ok, text: step.text }); break;
      case "engine": scripts.set(step.alias, step.result); break;
      case "tick": coordinator.tick(); await flush(); break;
      case "release": held.get(aliases[step.alias])?.({ ok: step.result.ok, text: step.result.text }); await flush(); break;
      case "cancel_direct": coordinator.cancelDirect(step.thread, step.reason); await flush(); break;
      case "stop_handoff": coordinator.stopHandoff(aliases[step.alias]); await flush(); break;
      case "stop_requester": coordinator.stopAwaitingDirect(step.thread, step.reason); await flush(); break;
      case "block": blocked.set(step.bot, step.reason ?? "the route is closed"); break;
      case "unblock": blocked.delete(step.bot); break;
      case "hold": holds.set(step.bot, { atOpen: step.atOpen, text: step.text }); break;
      case "time": clock.at += step.ms; break;
      case "status": reads.push({ alias: step.alias, status: JSON.parse(JSON.stringify(coordinator.status(aliases[step.alias] ?? step.alias) ?? null)) }); break;
      case "restart": coordinator.close(); coordinator = open(); break;
      default: throw new Error(`unknown op ${step.op}`);
    }
  }
  coordinator.close();
  return { aliases, results, reads };
}

export function rustRun(dir, ops, known = {}, setup = {}, extra = []) {
  assert.ok(existsSync(writer), `build the writer first: cargo build --release --example runtime_record (expected ${writer})`);
  return writeFile(join(dir, "scenario.json"), JSON.stringify({ ops, aliases: known, ...setup })).then(() => [writer, [dir, join(dir, "scenario.json"), ...extra]]);
}

export async function playRust(dir, ops, known = {}, setup = {}) {
  const [program, args] = await rustRun(dir, ops, known, setup);
  const printed = execFileSync(program, args, { encoding: "utf8" });
  return JSON.parse(printed.trim().split("\n").at(-1));
}

const TIMES = new Set(["createdAt", "startedAt", "lastActivityAt", "finishedAt", "reportedAt", "since", "at", "resetsAt", "remindedAt", "deliveredAt"]);
const mask = (value, key) => {
  if (Array.isArray(value)) return value.map((one) => mask(one));
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([name, one]) => [name, mask(one, name)]));
  return TIMES.has(key) && typeof value === "number" ? "<ms>" : value;
};

/** Every row of the three tables, and what the steps answered, read the same way for both writers; ids and times named, nothing else changed. */
export function dump(dir, played) {
  const db = new DatabaseSync(join(dir, "runtime.db"), { readOnly: true });
  const names = new Map();
  for (const [alias, id] of Object.entries(played.aliases).sort(([left], [right]) => left.localeCompare(right))) if (!names.has(id)) names.set(id, `<${alias}>`);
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
  const answers = (list) => JSON.parse(label(JSON.stringify(mask(list ?? []))));
  return { assignments, events, inbox, results: answers(played.results), reads: answers(played.reads) };
}

export const fresh = () => mkdtemp(join(tmpdir(), "omb-runtime-record-"));

/** What a store the two writers share must always satisfy, however a writer ended. */
export function consistent(dir) {
  const db = new DatabaseSync(join(dir, "runtime.db"), { readOnly: true });
  try {
    assert.deepEqual(JSON.parse(JSON.stringify(db.prepare("PRAGMA integrity_check").all())), [{ integrity_check: "ok" }]);
    const rows = db.prepare("SELECT * FROM assignments").all();
    const ids = new Set(rows.map((row) => row.id));
    for (const row of rows) {
      const json = JSON.parse(row.json);
      assert.equal(json.id, row.id);
      assert.equal(json.status, row.status, `${row.id}: the column and the row disagree about its status`);
      assert.equal(json.parentId ?? null, row.parent_id);
      assert.equal(json.rootId, row.root_id);
      if (row.parent_id !== null) assert.ok(ids.has(row.parent_id), `${row.id} has no parent row`);
      assert.ok(ids.has(row.root_id), `${row.id} has no root row`);
      const done = ["completed", "failed", "cancelled"].includes(row.status);
      assert.equal(row.finished_at !== null, done, `${row.id}: finished_at and status disagree`);
      if (done) assert.ok(json.outcome, `${row.id} ended with no outcome`);
      assert.ok(db.prepare("SELECT COUNT(*) AS n FROM assignment_events WHERE assignment_id = ?").get(row.id).n > 0, `${row.id} has no event`);
    }
    for (const event of db.prepare("SELECT assignment_id FROM assignment_events").all()) assert.ok(ids.has(event.assignment_id), "an event with no row");
    for (const item of db.prepare("SELECT assignment_id FROM inbox").all()) assert.ok(ids.has(item.assignment_id), "an inbox item with no row");
    return rows.length;
  } finally { db.close(); }
}

function mulberry32(seed) {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const BOTS = ["bot-a", "bot-b", "bot-c"];

/** A random sequence of asks, answers, stops and refusals among three bots, the same for a given seed. */
export function generate(seed, length = 40) {
  const random = mulberry32(seed);
  const pick = (list) => list[Math.floor(random() * list.length)];
  const chance = (p) => random() < p;
  const ops = [];
  const rows = [];
  let roots = 0;
  let children = 0;
  const limits = { depth: pick([2, 3, 4]), requests: pick([2, 3, 64]), failedInARow: pick([2, 3, 5]), totalExecutions: pick([3, 5, 300]) };
  for (let step = 0; step < length; step += 1) {
    const roll = random();
    if (roots === 0 || (roll < 0.1 && roots < 3)) {
      roots += 1;
      const bot = pick(BOTS);
      const kind = pick(["person", "person", "outside"]);
      const id = `R${roots}`;
      ops.push({ op: "begin", id, address: { botId: bot, threadId: `t-${bot}-${roots}` }, brief: "ask the teammates", level: "ask", opener: asked(kind, pick(["ask bob to review it", "ask bob   TO review it ", "something else"])) });
      rows.push({ alias: id, bot, thread: `t-${bot}-${roots}` });
    } else if (roll < 0.5 && rows.length > 0) {
      const from = pick(rows);
      const bot = pick(BOTS);
      const thread = pick([`w-${bot}-1`, `w-${bot}-2`, `w-${bot}-3`]);
      children += 1;
      const as = `c${children}`;
      ops.push({ op: "enqueue", as, source: { botId: from.bot, threadId: from.thread }, generation: from.alias, target: { botId: bot, threadId: thread },
        text: `work ${pick([1, 2, 3])}`, mode: pick(["work", "work", "work", "notify", "consult"]), ...(chance(0.5) ? { reply: pick(["resume", "poll", "none"]) } : {}),
        standing: chance(0.4), ...(chance(0.3) ? { doneWhen: "it is done" } : {}), ...(chance(0.15) ? { rework: true } : {}), ...(chance(0.1) ? { ownThread: true } : {}),
        level: pick(["ask", "ask", "edits"]) });
      rows.push({ alias: as, bot, thread });
    } else if (roll < 0.58) ops.push(end(pick(rows).alias));
    else if (roll < 0.72) ops.push(tick);
    else if (roll < 0.78 && children > 0) ops.push(engine(`c${1 + Math.floor(random() * children)}`, pick([{ ok: true, text: "fine" }, { ok: false, text: "boom" }, { ok: false, stalled: true, text: "stuck" }, { hold: true }, { hold: true }])));
    else if (roll < 0.83 && children > 0) ops.push(release(`c${1 + Math.floor(random() * children)}`, pick([{ ok: true, text: "later" }, { ok: false, text: "late boom" }])));
    else if (roll < 0.85) ops.push({ op: "cancel_direct", thread: pick(rows).thread, reason: "Stopped by Far" });
    else if (roll < 0.87 && children > 0) ops.push({ op: "stop_handoff", alias: `c${1 + Math.floor(random() * children)}` });
    else if (roll < 0.89) ops.push({ op: "stop_requester", thread: pick(rows).thread, ...(chance(0.3) ? { reason: "The coordinated turn was cut" } : {}) });
    else if (roll < 0.91) ops.push(chance(0.6) ? { op: "block", bot: pick(BOTS), reason: "the route is closed" } : { op: "unblock", bot: pick(BOTS) });
    else if (roll < 0.92) ops.push({ op: "hold", bot: pick(BOTS), atOpen: pick([1, 2, 3]), text: "that teammate is paused" });
    else if (roll < 0.96) ops.push(status(pick(rows).alias));
    else ops.push({ op: "time", ms: pick([1, 1000]) });
  }
  ops.push(tick, tick);
  return { ops, limits };
}
