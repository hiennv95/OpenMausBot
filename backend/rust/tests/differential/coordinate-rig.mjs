// What the hand-off tests share: the engine's scripted calls, the rows of a settled hand-off, and everything a place
// shows about one, with ids and times named so two servers' runs can be compared.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { readFile, readdir, stat } from "node:fs/promises";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { request, waitFor } from "./handoff-run-rig.mjs";
import { dump } from "./runtime-record-rig.mjs";

export const ASK = "Ask cloud to count the orders";
export const BRIEF = "Count this week's orders.";

export const handoffCalls = (marker, input) => (seeded) => ({ [`).\n\n${marker}`]: [{ name: "coordinate_bots", server: "agents", input: { bot_ids: [seeded.bots.cloud], message: BRIEF, ...input } }] });

/** What the engine path does not give a tool call on Rust yet: the call's own row has no result, and the turn's digest no tool count. */
const TOOL_ROW = /^(spoken|input|ok|output|fullResult)$/;
export const VARYING = /^(id|at|parentId|turnId|itemId|turnCompletedAt|requestMessageId|seq|durationMs|createdAt|updatedAt|lastActivityAt|startedAt|epoch|cursor|usage|archivedAt|time|selectedAt|requestPending)$/;
export const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gu;

/** Waits for the whole hand-off to settle: both rows done and the asker's second turn written. */
export async function settled(place, before = async () => {}) {
  await waitFor(async () => {
    await before();
    try {
      const db = new DatabaseSync(join(place.dir, "runtime.db"), { readOnly: true });
      try {
        const rows = db.prepare("SELECT status FROM assignments").all();
        return rows.length >= 2 && rows.every((row) => ["completed", "failed", "cancelled"].includes(row.status))
          && db.prepare("SELECT count(*) AS n FROM assignment_events WHERE kind = 'reported'").get().n >= 2;
      } finally { db.close(); }
    } catch { return false; }
  }, 60_000);
}

/** Events of different assignments are written as the two servers' own timing falls; each assignment's own are in order. */
const perAssignment = (events) => {
  const by = {};
  for (const line of events) { const row = JSON.parse(line); (by[row.assignment_id] ??= []).push(`${row.kind} ${row.detail}`); }
  return by;
};

export async function observe(place, heard) {
  const db = new DatabaseSync(join(place.dir, "runtime.db"), { readOnly: true });
  const root = db.prepare("SELECT id FROM assignments WHERE parent_id IS NULL").get().id;
  const children = db.prepare("SELECT id FROM assignments WHERE parent_id IS NOT NULL ORDER BY created_at").all().map((row) => row.id);
  db.close();
  const names = new Map(Object.entries(place.seeded.bots).map(([name, id]) => [id, `bot:${name}`]));
  const bots = (await request(place.url, "/api/bots?messages=0", { headers: place.desk })).body.bots;
  const taskOf = (bot) => bots.find((one) => one.id === place.bot(bot)).tasks;
  const work = taskOf("cloud").find((task) => task.openedBy?.kind === "work");
  names.set(place.seeded.threads.walk, "thread:walk");
  names.set(place.seeded.threads.cloud, "thread:cloud");
  if (work) names.set(work.threadId, "thread:work");
  const label = (text) => text.replaceAll(place.dir, "<dir>").replaceAll(place.root, "<dir>").replace(UUID, (id) => (id === root ? "<root>" : children.includes(id) ? `<child${children.indexOf(id)}>` : names.get(id) ?? "<id>"));
  const clean = (value, drop = []) => JSON.parse(label(JSON.stringify(value, (key, one) => (VARYING.test(key) || drop.includes(key) ? undefined : one))));
  const bare = (rows) => rows.map((row) => {
    if (row.kind === "digest") return { ...row, text: undefined, digest: { ...row.digest, tools: undefined, toolCalls: undefined, hookCoverage: undefined } };
    if (row.tool?.name === "coordinate_bots") return { ...row, tool: Object.fromEntries(Object.entries(row.tool).filter(([key]) => !TOOL_ROW.test(key))) };
    return row;
  });
  const rows = dump(place.dir, { aliases: { root, ...Object.fromEntries(children.map((id, index) => [`child${index}`, id])) }, results: [], reads: [] });
  const messages = {};
  for (const [name, thread] of [["walk", place.seeded.threads.walk], ["cloud", place.seeded.threads.cloud], ["work", work?.threadId]]) {
    if (thread) messages[name] = bare(clean((await request(place.url, `/api/threads/${thread}/messages?limit=80`, { headers: place.desk })).body.messages));
  }
  const prompts = (await readFile(join(place.root, "prompts.jsonl"), "utf8")).trim().split("\n").map((line) => JSON.parse(line))
    .map((line) => label(typeof line.message?.content === "string" ? line.message.content : JSON.stringify(line.message?.content)));
  return {
    runtime: { assignments: rows.assignments, events: perAssignment(rows.events), inbox: rows.inbox }, messages,
    tasks: clean({ walk: taskOf("walk"), cloud: taskOf("cloud") }, ["lastThreadOrderAt", "titleFromFirstMessage", "titleMode", "cwd"]),
    frames: clean(heard.frames.filter((frame) => frame.threadId || frame.message)), prompts,
  };
}

/** What the two servers' prompts differ in, each side's words kept so a change shows. */
const KNOWN = [
  ["no-computer", /No computer or built-in browser tools are mounted this turn\. You cannot open apps[^\n]*?do not claim to have opened or checked it\./u, /This turn you may choose where to work with select_computer[^\n]*?not a reason to claim you already performed it\./u],
  ["ask-to-switch", /ask the person to open Bot's screen in this chat and choose This computer under “Where \w+ works”\./u, /say so in one line, call select_computer with surface "local"[^\n]*?under “Where \w+ works”\./u],
  ["ask-tool", /\): when the answer is one of a few set choices[\s\S]*?For any other question, end your reply/u, undefined],
  ["mentions", /The user named these existing teammates:[^\n]*?bots\./u, undefined],
];
export function maskPrompt(prompt, side) {
  let rest = prompt;
  for (const [tag, node, rust] of KNOWN) rest = rest.replace((side === "node" ? node : rust) ?? /(?!)/u, `<${tag}>`);
  rest = rest.replace("<ask-tool>", "), end your reply");
  const clock = /Current time when this message was sent: \w+, \d{4}-\d\d-\d\d \d\d:\d\d [^\n]*\n/u;
  assert.match(rest, clock);
  rest = rest.replace(/^(- walk — )(?:available|working right now)/mu, "$1<asker-state>");
  return rest.replace(clock, "<clock>\n").replace("<mentions>", "").replace(/\n<openmaus-skill id="phone-harness"[\s\S]*?<\/openmaus-skill>/u, "<phone-harness-skill>");
}
/** What the engine is asked in this turn, after the system reminder. */
export const turnWords = (masked) => masked.slice(masked.indexOf("<clock>"));

/** The command line of the n-th engine process the place started that was given tools. */
export async function engineArgs(place, nth) {
  let found = [];
  await waitFor(async () => {
    const files = (await readdir(place.root)).filter((one) => one.startsWith("argv-"));
    const all = await Promise.all(files.map(async (file) => ({ at: (await stat(join(place.root, file))).mtimeMs, args: (await readFile(join(place.root, file), "utf8")).split("\0") })));
    found = all.filter((one) => one.args.includes("--mcp-config")).sort((a, b) => a.at - b.at).map((one) => one.args);
    return found.length >= nth;
  }, 30_000);
  return found[nth - 1];
}

/** Calls a tool of the turn's own agents server, started from the configuration the engine was given, and returns what it answers. */
export async function toolAnswer(args, name, input) {
  const configuration = JSON.parse(await readFile(args[args.indexOf("--mcp-config") + 1], "utf8")).mcpServers.agents;
  const child = spawn(configuration.command, configuration.args ?? [], { env: { PATH: process.env.PATH, ...configuration.env }, stdio: ["pipe", "pipe", "ignore"] });
  const answers = new Map();
  let buffered = "";
  child.stdout.on("data", (chunk) => {
    buffered += chunk;
    for (let at = buffered.indexOf("\n"); at >= 0; at = buffered.indexOf("\n")) {
      const line = buffered.slice(0, at); buffered = buffered.slice(at + 1);
      if (line.trim()) { const message = JSON.parse(line); answers.set(message.id, message); }
    }
  });
  const ask = async (id, method, params) => { child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`); await waitFor(() => answers.has(id), 30_000); return answers.get(id); };
  try {
    await ask(1, "initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "test", version: "1" } });
    return (await ask(2, "tools/call", { name, arguments: input })).result;
  } finally { child.kill(); }
}

export const TIME = /\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z/gu;
