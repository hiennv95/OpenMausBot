// A bot's running turn hands work to a teammate over MCP: the teammate's turn runs in the pair's standing work thread and
// its result wakes the asker with a new turn. The two servers are driven the same way and compared on the tool's answer,
// the runtime record, every conversation the hand-off touched, the frames a phone hears and the prompt each engine run got.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { readFile, readdir, stat, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { openSse } from "../../../../server/testing/sse.ts";
import { startPlace, request, waitFor } from "./handoff-run-rig.mjs";
import { dump } from "./runtime-record-rig.mjs";

const ASK = "Ask cloud to count the orders";
const BRIEF = "Count this week's orders.";
const SCRATCH = process.env.OMB_SCRATCH ?? "";

export const handoffCalls = (marker, input) => (seeded) => ({ [`).\n\n${marker}`]: [{ name: "coordinate_bots", server: "agents", input: { bot_ids: [seeded.bots.cloud], message: BRIEF, ...input } }] });

/** What the engine path does not give a tool call on Rust yet: the call's own row has no result, and the turn's digest no tool count. */
const TOOL_ROW = /^(spoken|input|ok|output|fullResult)$/;
const VARYING = /^(id|at|parentId|turnId|itemId|turnCompletedAt|requestMessageId|seq|durationMs|createdAt|updatedAt|lastActivityAt|startedAt|epoch|cursor|usage|archivedAt|time|selectedAt|requestPending)$/;
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gu;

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

async function runHandoff(t, kind, format, { options = {}, text = ASK } = {}) {
  const place = await startPlace(kind, format, { names: ["walk", "cloud"], calls: handoffCalls(text, options.input), capture: true, ...options, env: { FAKE_CLAUDE_HOOKS: "1", ...options.env } });
  t.after(() => place.close());
  const heard = await openSse(`${place.url}/api/events?frames=thread`, { ...place.desk, "sec-fetch-site": "same-origin" });
  await heard.until((frame) => frame.kind === "hello");
  const sent = await request(place.url, `/api/bots/${place.bot("walk")}/messages`, { method: "POST", headers: { "content-type": "application/json", ...place.desk }, body: JSON.stringify({ threadId: place.seeded.threads.walk, text, sendId: randomUUID() }) });
  assert.equal(sent.status, 202);
  await settled(place);
  await waitFor(async () => (await request(place.url, `/api/threads/${place.seeded.threads.walk}/messages?limit=80`, { headers: place.desk })).body.messages.filter((row) => row.kind === "digest").length >= 2, 60_000);
  const seen = await observe(place, heard);
  heard.close();
  if (place.rust) assert.equal(Buffer.concat(place.rust.err).toString(), "", "the server reported a problem");
  return { place, seen };
}

for (const format of [2, 3]) {
  test(`a hand-off between two bots runs and wakes the asker as pinned Node does, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const [node, rust] = await Promise.all([runHandoff(t, "node", format), runHandoff(t, "rust", format)]);
    if (SCRATCH) await writeFile(join(SCRATCH, `handoff-${format}.json`), JSON.stringify({ node: node.seen, rust: rust.seen }, null, 1));
    const [expected, actual] = [node.seen, rust.seen];
    assert.deepEqual(actual.runtime, expected.runtime);
    assert.deepEqual(actual.messages, expected.messages);
    assert.deepEqual(actual.tasks, expected.tasks);
    assert.equal(actual.prompts.length, 3);
    assert.equal(expected.prompts.length, 3);
    for (const index of [0, 1, 2]) assert.equal(turnWords(maskPrompt(actual.prompts[index], "rust")), turnWords(maskPrompt(expected.prompts[index], "node")), `prompt ${index}`);
    // Pinned Node patches a reply as terminal before it patches it as succeeded, its person row as no longer pending, and
    // the tool call's row with its result; Rust patches the reply once and has no result to patch.
    const early = (frame) => frame.kind === "message.patch" && frame.message?.turnTerminal === true && frame.message?.turnSucceeded === undefined;
    const unpended = (frame) => frame.kind === "message.patch" && frame.message?.role === "user";
    const called = (frame) => frame.message?.tool?.name === "coordinate_bots";
    const shape = (frames) => frames.filter((frame) => !early(frame) && !unpended(frame) && !called(frame)).map((frame) => `${frame.threadId ?? ""} ${frame.kind} ${frame.message?.kind ?? ""}`).sort();
    assert.deepEqual(shape(actual.frames), shape(expected.frames));
    assert.equal(expected.frames.filter(early).length, 3);
    assert.equal(actual.frames.filter(early).length, 0);
  });
}

/** The command line of the n-th engine process the place started that was given tools. */
async function engineArgs(place, nth) {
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
async function toolAnswer(args, name, input) {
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

const TIME = /\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z/gu;

for (const format of [2, 3]) {
  test(`the tools answer a hand-off and its status as pinned Node does, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const answered = {};
    for (const kind of ["node", "rust"]) {
      const place = await startPlace(kind, format, { names: ["walk", "cloud"], startHold: "turns", capture: true });
      t.after(() => place.close());
      const sent = await request(place.url, `/api/bots/${place.bot("walk")}/messages`, { method: "POST", headers: { "content-type": "application/json", ...place.desk }, body: JSON.stringify({ threadId: place.seeded.threads.walk, text: ASK, sendId: randomUUID() }) });
      assert.equal(sent.status, 202);
      const first = await engineArgs(place, 1);
      const input = { bot_ids: [place.bot("cloud")], message: BRIEF };
      const out = { empty: await toolAnswer(first, "assignment_status", {}), unknown: await toolAnswer(first, "assignment_status", { id: "no-such-assignment" }) };
      out.first = await toolAnswer(first, "coordinate_bots", input);
      out.again = await toolAnswer(first, "coordinate_bots", input);
      const child = JSON.parse(out.first.content[0].text).receipts[0].requestId;
      out.sameTurn = await toolAnswer(first, "assignment_status", { id: child });
      out.badId = await toolAnswer(first, "assignment_status", { id: "x" });
      out.badWait = await toolAnswer(first, "assignment_status", { wait_ms: -1 });
      await settled(place, () => place.letStart());
      const bots = (await request(place.url, "/api/bots?messages=0", { headers: place.desk })).body.bots;
      const work = bots.find((bot) => bot.id === place.bot("cloud")).tasks.find((task) => task.openedBy?.kind === "work");
      const names = new Map([[place.bot("walk"), "bot:walk"], [place.bot("cloud"), "bot:cloud"], [work?.threadId, "thread:work"], [child, "<child>"]]);
      answered[kind] = JSON.parse(JSON.stringify(out).replace(UUID, (id) => names.get(id) ?? "<id>").replace(TIME, "<time>"));
    }
    const [theirs, ours] = [answered.node, answered.rust];
    assert.deepEqual(ours.first, theirs.first);
    assert.equal(JSON.parse(theirs.first.content[0].text).receipts[0].outcome, "queued");
    for (const key of ["empty", "sameTurn", "badId", "badWait", "unknown"]) assert.deepEqual(ours[key], theirs[key], key);
    assert.match(theirs.sameTurn.content[0].text, /was handed out during this turn/u);
    assert.equal(theirs.empty.content[0].text, "Nothing outstanding: no assignment of this conversation is still open.");
    assert.match(theirs.unknown.content[0].text, /^No assignment no-such-assignment is known here/u);
    // Pinned Node starts the teammate's turn while the asker's still runs, so its second send meets work under way; Rust starts it once the asker's turn ends.
    const second = (side) => JSON.parse(answered[side].again.content[0].text);
    assert.deepEqual([second("node").receipts[0].outcome, second("node").receipts[0].detail], ["injected", "already sent: it is under way and its result will resume you"]);
    assert.deepEqual([second("rust").receipts[0].outcome, second("rust").receipts[0].detail], ["queued", "already sent: it is queued and its result will resume you"]);
    const { outcome: _a, detail: _b, ...before } = second("node").receipts[0];
    const { outcome: _c, detail: _d, ...after } = second("rust").receipts[0];
    assert.deepEqual(after, before);
    assert.equal(second("rust").message, second("node").message);
  });
}
