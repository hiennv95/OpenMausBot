// Scenes for the edges of a bot-to-bot hand-off: a place (pinned Node or Rust) whose engine plays scripted calls, a person
// who acts at moments the test waits for, and one look at everything the hand-off left, with ids and times named.
import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { mkdtemp, readFile, readdir, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { openSse } from "../../../../server/testing/sse.ts";
import { removeTempDir } from "../../../../server/testing/cleanup.ts";
import { startPlace, request, waitFor } from "./handoff-run-rig.mjs";
import { dump } from "./runtime-record-rig.mjs";
import { ASK, BRIEF, UUID, VARYING } from "./coordinate-rig.mjs";

export { ASK, BRIEF, waitFor, request };
export const HOLD = { name: "Bash", input: { command: "wait" }, hold: true };
export const hand = (to, extra = {}) => (seeded) => ({ name: "coordinate_bots", server: "agents", input: { bot_ids: [seeded.bots[to]], message: BRIEF, ...extra } });

/** The calls each turn plays, picked by what its prompt holds: `asker` for the person's request, `helper` for the teammate's. */
export const script = ({ asker = [], helper = [], also = {} }) => (seeded) => ({
  [`).\n\n${ASK}`]: asker.map((call) => (typeof call === "function" ? call(seeded) : call)),
  ...(helper.length ? { [BRIEF]: helper.map((call) => (typeof call === "function" ? call(seeded) : call)) } : {}),
  ...also,
});

export const asRows = (place) => {
  const db = new DatabaseSync(join(place.dir, "runtime.db"), { readOnly: true });
  try {
    return db.prepare("SELECT id, parent_id, status, json_extract(json, '$.outcome') AS outcome, json_extract(json, '$.outcomeDetail') AS detail FROM assignments ORDER BY created_at, rowid").all().map((row) => ({ ...row }));
  } catch { return []; } finally { db.close(); }
};

/** Starts a place and the person's phone feed; `send` types a request to a bot, `rows` reads the record. */
export async function scene(t, kind, format, { names = ["walk", "cloud"], calls, hold = false, failure = false, env = {}, prepare, keep, startHold = false, apart, config, patches } = {}) {
  const place = await startPlace(kind, format, { names, calls, capture: true, releasable: true, apart, hold, failure, startHold, prepare, keep, config, patches, env: { FAKE_CLAUDE_HOOKS: "1", ...env } });
  t.after(() => place.close());
  const heard = await openSse(`${place.url}/api/events?frames=thread`, { ...place.desk, "sec-fetch-site": "same-origin" });
  await heard.until((frame) => frame.kind === "hello");
  t.after(() => heard.close());
  const json = { "content-type": "application/json", ...place.desk };
  const scene = {
    place, heard, rows: () => asRows(place),
    thread: (name) => place.seeded.threads[name],
    send: async (name, text) => {
      const sent = await request(place.url, `/api/bots/${place.bot(name)}/messages`, { method: "POST", headers: json, body: JSON.stringify({ threadId: place.seeded.threads[name], text, sendId: randomUUID() }) });
      assert.equal(sent.status, 202, JSON.stringify(sent.body));
      return sent.body;
    },
    sendTo: async (name, threadId, text) => {
      const sent = await request(place.url, `/api/bots/${place.bot(name)}/messages`, { method: "POST", headers: json, body: JSON.stringify({ threadId, text, sendId: randomUUID() }) });
      assert.equal(sent.status, 202, JSON.stringify(sent.body));
    },
    /** A conversation of `name` that works in a project folder of its own, outside the place's data. */
    projectThread: async (name) => {
      place.project = await mkdtemp(join(tmpdir(), "omb-project-"));
      const closed = place.close;
      place.close = async () => { await closed(); await removeTempDir(place.project); };
      const made = await request(place.url, `/api/bots/${place.bot(name)}/tasks`, { method: "POST", headers: json, body: JSON.stringify({ title: "Project", select: false, cwd: place.project }) });
      assert.equal(made.status, 201, JSON.stringify(made.body));
      return made.body.task?.threadId ?? made.body.threadId;
    },
    stop: async (name, threadId = place.seeded.threads[name]) => {
      return request(place.url, `/api/bots/${place.bot(name)}/interrupt`, { method: "POST", headers: json, body: JSON.stringify({ threadId }) });
    },
    messages: async (thread) => (await request(place.url, `/api/threads/${thread}/messages?limit=80`, { headers: place.desk })).body.messages,
    calls: (next) => writeFile(place.callsFile, JSON.stringify(next(place.seeded))),
    until: (check, ms = 60_000) => waitFor(check, ms),
  };
  return scene;
}

/** A held tool call has a row in Node from the moment it starts and in Rust only once it answers, which a cut turn never sees. */
const bare = (rows) => rows.filter((row) => !(row.tool?.name === "Bash" && row.kind === "activity")).map((row) => {
  if (row.kind === "digest") return { ...row, text: undefined, digest: { ...row.digest, tools: undefined, toolCalls: undefined, hookCoverage: undefined } };
  if (row.tool?.name === "coordinate_bots" || row.tool?.name === "attach_file") return { ...row, tool: Object.fromEntries(Object.entries(row.tool).filter(([key]) => !/^(spoken|input|ok|output|fullResult)$/.test(key))) };
  return row;
});

/** A prompt that carries images: each image as a marker with its type and digest, then the text blocks, as one string. */
const imaged = (content) => (Array.isArray(content) && content.some((block) => block?.type === "image")
  ? content.map((block) => (block.type === "image" ? `[image ${block.source?.media_type} ${createHash("sha256").update(String(block.source?.data)).digest("hex").slice(0, 12)}]` : block.text ?? "")).join("\n")
  : undefined);

/** Everything the hand-off left: the record, each conversation, the bots' tasks. Frames and prompts are the caller's. */
export async function look(place, { drop = [] } = {}) {
  const db = new DatabaseSync(join(place.dir, "runtime.db"), { readOnly: true });
  const roots = db.prepare("SELECT id FROM assignments WHERE parent_id IS NULL ORDER BY created_at, rowid").all().map((row) => row.id);
  const children = db.prepare("SELECT id FROM assignments WHERE parent_id IS NOT NULL ORDER BY created_at, rowid").all().map((row) => row.id);
  db.close();
  const names = new Map(Object.entries(place.seeded.bots).map(([name, id]) => [id, `bot:${name}`]));
  const bots = (await request(place.url, "/api/bots?messages=0", { headers: place.desk })).body.bots;
  const threads = new Map();
  for (const [name, id] of Object.entries(place.seeded.bots)) {
    const tasks = bots.find((bot) => bot.id === id)?.tasks ?? [];
    let nth = 0;
    for (const task of tasks) {
      const label = task.threadId === place.seeded.threads[name] ? `thread:${name}` : `thread:${name}:work${nth += 1}`;
      names.set(task.threadId, label);
      threads.set(label, task.threadId);
    }
  }
  const label = (text) => (place.project ? text.replaceAll(place.project, "<project>") : text).replaceAll(place.dir, "<dir>").replaceAll(place.root, "<dir>").replace(UUID, (id) => (roots.includes(id) ? `<root${roots.indexOf(id)}>` : children.includes(id) ? `<child${children.indexOf(id)}>` : names.get(id) ?? "<id>"));
  const clean = (value, more = []) => JSON.parse(label(JSON.stringify(value, (key, one) => (VARYING.test(key) || more.includes(key) ? undefined : key === "closesAt" ? "<due>" : one))));
  const aliases = Object.fromEntries([...roots.map((id, index) => [`root${index}`, id]), ...children.map((id, index) => [`child${index}`, id])]);
  const rows = dump(place.dir, { aliases, results: [], reads: [] });
  const perAssignment = {};
  for (const line of rows.events) { const row = JSON.parse(line); (perAssignment[row.assignment_id] ??= []).push(`${row.kind} ${row.detail}`); }
  const messages = {};
  for (const [name, thread] of [...threads].sort(([a], [b]) => a.localeCompare(b))) {
    messages[name] = bare(clean((await request(place.url, `/api/threads/${thread}/messages?limit=80`, { headers: place.desk })).body.messages, drop));
  }
  const tasks = clean(Object.fromEntries(Object.keys(place.seeded.bots).map((name) => [name, bots.find((bot) => bot.id === place.bot(name))?.tasks ?? null])), ["lastThreadOrderAt", "titleFromFirstMessage", "titleMode", ...(place.project ? [] : ["cwd"]), ...drop]);
  const prompts = (await readFile(join(place.root, "prompts.jsonl"), "utf8").catch(() => "")).trim().split("\n").filter(Boolean).map((line) => JSON.parse(line))
    .map((line) => label(typeof line.message?.content === "string" ? line.message.content : imaged(line.message?.content) ?? JSON.stringify(line.message?.content)));
  return { runtime: { assignments: rows.assignments, events: perAssignment, inbox: rows.inbox }, messages, tasks, prompts };
}

const ENDED = ["completed", "failed", "cancelled"];

/** The thread a bot was handed work in: the one its task list shows as opened by work. */
export async function workThread(s, bot = "cloud") {
  const bots = (await request(s.place.url, "/api/bots?messages=0", { headers: s.place.desk })).body.bots;
  return bots.find((one) => one.id === s.place.bot(bot)).tasks.find((task) => task.openedBy?.kind === "work")?.threadId;
}

/** Waits until every row of the record has ended and been reported, and no conversation of the place is working. */
export async function quiet(s, rows = 1) {
  const now = async () => JSON.stringify({ rows: s.rows(), tasks: (await request(s.place.url, "/api/bots?messages=0", { headers: s.place.desk })).body.bots.flatMap((bot) => bot.tasks.map((task) => [task.busy, task.activity])) });
  await s.until(async () => {
    const all = s.rows();
    if (all.length < rows || !all.every((row) => ENDED.includes(row.status))) return false;
    const db = new DatabaseSync(join(s.place.dir, "runtime.db"), { readOnly: true });
    try {
      if (db.prepare("SELECT count(*) AS n FROM assignments a WHERE NOT EXISTS (SELECT 1 FROM assignment_events e WHERE e.assignment_id = a.id AND e.kind = 'reported')").get().n > 0) return false;
    } finally { db.close(); }
    const bots = (await request(s.place.url, "/api/bots?messages=0", { headers: s.place.desk })).body.bots;
    return bots.every((bot) => bot.tasks.every((task) => !task.busy && (task.activity ?? "idle") === "idle"));
  }).catch(async (error) => { throw new Error(`${error.message}: ${await now()}`); });
}

/** Waits until an engine of this place has been given a prompt holding `words`. */
export const prompted = (s, words, count = 1) => s.until(async () => (await readFile(join(s.place.root, "prompts.jsonl"), "utf8").catch(() => "")).split("\n").filter((line) => line.includes(words)).length >= count);

/** One side's turn of a scene: starts it, lets `drive` act, waits for quiet and looks. A scene whose `steady` check fails
 * on pinned Node is played again (up to five times): Node starts a teammate at its own next tick, so a stop that must find it
 * still queued sometimes finds it started, and that is a scene that did not happen, not a result. */
export async function play(t, kind, format, spec) {
  for (let attempt = 1; ; attempt += 1) {
    const s = await scene(t, kind, format, spec);
    await spec.drive(s);
    await quiet(s, spec.rows);
    const seen = await look(s.place, spec);
    if (s.place.rust) assert.equal(Buffer.concat(s.place.rust.err).toString(), "", "the server reported a problem");
    const again = kind === "node" && spec.steady && !spec.steady(seen) && attempt < 5;
    if (again) {
      await s.place.close();
      continue;
    }
    return { seen, s };
  }
}

/** The command line of the engine process the place started for `bot`'s turn: the one whose tools are that bot's. With `newest`,
 * the latest such process when the bot had several turns (its tools of an earlier turn no longer work). */
export async function engineOf(place, bot, { newest = false } = {}) {
  let found;
  await waitFor(async () => {
    const files = (await readdir(place.root)).filter((one) => one.startsWith("argv-"));
    let latest = -1;
    for (const file of files) {
      const args = (await readFile(join(place.root, file), "utf8")).split("\0");
      const at = args.indexOf("--mcp-config");
      if (at < 0) continue;
      const agents = await readFile(args[at + 1], "utf8").then((text) => JSON.parse(text).mcpServers.agents, () => undefined);
      if (agents?.env?.OMB_BOT_ID !== bot) continue;
      if (!newest) { found = args; return true; }
      const modified = (await stat(join(place.root, file))).mtimeMs;
      if (modified > latest) { latest = modified; found = args; }
    }
    return found !== undefined;
  }, 30_000);
  return found;
}
