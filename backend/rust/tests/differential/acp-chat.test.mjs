// Plays the same chat through pinned Node and the Rust server, each with a bot on an ACP engine over the repository's
// fake agent, and compares what the person sees (HTTP answers, rows in messages.db, runtime events) and what the agent
// was sent.
import assert from "node:assert/strict";
import { chmodSync, readFileSync, realpathSync } from "node:fs";
import { writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";
import { DatabaseSync, request, settledMessages, startCodexPlace, waitFor } from "./codex-chat-rig.mjs";

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
const TIME_KEYS = new Set(["at", "createdAt", "turnStartedAt", "turnCompletedAt", "updatedAt", "lastThreadOrderAt", "askedAt", "lastTurn", "completedAt", "durationMs", "delayMs"]);
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
const ENGINES = ["qwenAgent", "geminiAgent", "kimiAgent"];

function normalizer(place) {
  const labels = new Map();
  const label = (id) => {
    if (!labels.has(id)) labels.set(id, `<id-${labels.size + 1}>`);
    return labels.get(id);
  };
  const text = (value) => value
    .replaceAll(realpathSync(place.dir), "<root>").replaceAll(place.dir, "<root>").replaceAll(realpathSync(place.root), "<root>").replaceAll(place.root, "<root>")
    .replace(UUID, label)
    .replace(/ev-[0-9a-z-]+-\d+/g, "<event>")
    .replace(/Current time when this message was sent: [^\n]*/g, "Current time when this message was sent: <now>");
  const walk = (value, key) => {
    if (typeof value === "string") return TIME_KEYS.has(key) ? "<time>" : text(value);
    if (typeof value === "number" && TIME_KEYS.has(key)) return "<time>";
    if (Array.isArray(value)) return value.map((entry) => walk(entry, key));
    if (value && typeof value === "object") {
      return Object.fromEntries(Object.entries(value).filter(([name]) => name !== "eventId").map(([name, entry]) => [text(name), walk(entry, name)]));
    }
    return value;
  };
  return walk;
}

async function start(kind, format, engine, fake = {}, level = "ask") {
  const config = { instances: { acp: { driver: engine, config: {} } } };
  const place = await startCodexPlace(kind, format, {
    level,
    config,
    patches: { chat: { modelSelection: { instanceId: "acp", model: "fake-model" } } },
    env: { GEMINI_API_KEY: "value-of-gemini" },
    prepare: async (root) => {
      const agent = upstreamPath("server/testing/fake-acp-cli.ts");
      chmodSync(agent, 0o755);
      const cli = join(root, "acp-fake");
      await writeFile(cli, [
        "#!/bin/sh",
        `export FAKE_ACP_RPC_APPEND_FILE=${quote(join(root, "rpc.jsonl"))}`,
        ...Object.entries(fake).map(([key, value]) => `export ${key}=${quote(value)}`),
        `exec ${quote(process.execPath)} ${quote(agent)} "$@"`, "",
      ].join("\n"), { mode: 0o700 });
      config.instances.acp.config.cli = cli;
    },
  });
  return place;
}

function storedRows(place) {
  const db = new DatabaseSync(join(place.dir, "messages.db"), { readOnly: true });
  try {
    return db.prepare("SELECT json FROM messages WHERE thread_id = ? ORDER BY rowid").all(place.thread()).map(({ json }) => JSON.parse(json));
  } finally {
    db.close();
  }
}

const prompts = (place) => readFileSync(join(place.root, "rpc.jsonl"), "utf8").split("\n").filter(Boolean)
  .map((line) => JSON.parse(line)).filter((call) => call.method?.startsWith("session/")).map(({ method, params }) => ({ method, params }));

async function capture(kind, format, engine, steps, { fake, level, rests } = {}) {
  const place = await start(kind, format, engine, fake, level);
  try {
    const feed = await place.listen();
    const walk = normalizer(place);
    const answers = [];
    const send = async (text, extra) => answers.push(await place.send(text, extra));
    await steps({ place, feed, send, answers });
    await settledMessages(place, "chat", rests);
    const task = (await place.bots()).find((bot) => bot.id === place.bot())?.tasks.find((one) => one.threadId === place.thread());
    const rows = storedRows(place);
    const index = new Map(rows.map((row, position) => [row.id, `row ${position}`]));
    return walk({
      answers: answers.map(({ status, body }) => ({ status, body })),
      rows: rows.map(({ id: _id, parentId, ...row }) => ({ ...row, parent: index.get(parentId) ?? null, requestMessageId: index.get(row.requestMessageId) })),
      events: feed.frames.filter((frame) => frame.kind === "runtime" && frame.event.threadId === place.thread()).map(({ event }) => event),
      task: { usage: task.usage, resumeCursors: task.resumeCursors, busy: task.busy, activity: task.activity },
      calls: level && level !== "ask" ? [] : prompts(place),
    });
  } finally {
    await place.close();
  }
}

const settled = (place) => settledMessages(place);

async function card(place) {
  let found;
  await waitFor(async () => (found = (await place.messages()).find((row) => row.kind === "options" && !row.card.answered)), 30_000);
  return found.card;
}

const answer = (behavior) => async ({ place, send, answers }) => {
  await send("run it");
  const { requestId } = await card(place);
  answers.push(await request(place.url, `/api/bots/${place.bot()}/respond`, {
    method: "POST", headers: place.json, body: JSON.stringify({ threadId: place.thread(), requestId, behavior }),
  }));
};

const SCENARIOS = {
  "a message and its reply": { steps: ({ send }) => send("hello") },
  "a second message resumes and sends only what changed": {
    steps: async ({ place, send }) => {
      await send("hello");
      await settled(place);
      await send("and again");
    },
  },
  "a command allowed": { fake: { FAKE_ACP_MODE: "permission" }, steps: answer("allow") },
  "a command denied": { fake: { FAKE_ACP_MODE: "permission" }, steps: answer("deny") },
  "an empty reply": { fake: { FAKE_ACP_MODE: "empty-reply" }, steps: ({ send }) => send("hello") },
  "the prompt fails": { fake: { FAKE_ACP_RPC_FAILURE_METHOD: "session/prompt", FAKE_ACP_MODE: "fail-after-text" }, steps: ({ send }) => send("hello") },
  "the agent exits early": { fake: { FAKE_ACP_MODE: "exit-early" }, steps: ({ send }) => send("hello") },
  "stopped while it answers": {
    fake: { FAKE_ACP_MODE: "hang" },
    steps: async ({ place, feed, send, answers }) => {
      await send("hello");
      await feed.until((frame) => frame.kind === "runtime" && frame.event.type === "content.delta");
      answers.push(await request(place.url, `/api/bots/${place.bot()}/interrupt`, { method: "POST", headers: place.json, body: JSON.stringify({ threadId: place.thread() }) }));
    },
  },
  "Full access is not run": { level: "full", steps: ({ send }) => send("hello") },
};

for (const format of [2, 3]) {
  for (const engine of ENGINES) {
    for (const [name, { steps, ...options }] of Object.entries(SCENARIOS)) {
      const rustOnly = options.level === "full";
      test(`${engine}, format ${format}: ${name}`, { timeout: 120_000 }, async () => {
        const rust = await capture("rust", format, engine, steps, options);
        // Node runs a Full access bot; this server refuses it while bots must ask.
        if (rustOnly) return assert.deepEqual(rust.calls, []);
        assert.deepEqual(rust, await capture("node", format, engine, steps, options));
      });
    }
  }
}
