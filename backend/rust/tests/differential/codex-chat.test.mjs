// Plays the same chat through pinned Node and the Rust server, each with a Codex bot over the repository's fake app-server,
// and compares what the person sees (HTTP answers, rows in messages.db, runtime events) and what the fake received.
import { randomBytes } from "node:crypto";
import assert from "node:assert/strict";
import { realpathSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { DatabaseSync, settledMessages, startCodexPlace } from "./codex-chat-rig.mjs";

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
// Times are real clocks (durationMs is the wall time a tool call took, delayMs a retry's jittered backoff); ids are random. Both are replaced by what they stand for, in order of first appearance.
const TIME_KEYS = new Set(["at", "createdAt", "turnStartedAt", "turnCompletedAt", "updatedAt", "lastThreadOrderAt", "askedAt", "lastTurn", "completedAt", "durationMs", "delayMs"]);

function normalizer(place) {
  const labels = new Map();
  const label = (id) => {
    if (!labels.has(id)) labels.set(id, `<id-${labels.size + 1}>`);
    return labels.get(id);
  };
  const text = (value) => value
    .replaceAll(realpathSync(place.dir), "<root>").replaceAll(place.dir, "<root>").replaceAll(realpathSync(place.root), "<root>").replaceAll(`/private${place.root}`, "<root>").replaceAll(place.root, "<root>")
    .replace(UUID, label)
    .replace(/codex-thread-\d+-/g, "codex-thread-<pid>-")
    .replace(/ev-[0-9a-z]+-\d+/g, "<event>")
    // The prompt tells the bot the minute it is; the two runs are a few seconds apart and can straddle one.
    // The retry backoff is jittered, so the seconds in a retry line are random.
    .replace(/(retrying — attempt \d+\/\d+ in )\d+s/g, "$1<n>s")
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
  return { walk, label };
}

function storedRows(place, name = "chat") {
  const db = new DatabaseSync(join(place.dir, "messages.db"), { readOnly: true });
  try {
    return db.prepare("SELECT json FROM messages WHERE thread_id = ? ORDER BY rowid").all(place.thread(name)).map(({ json }) => JSON.parse(json));
  } finally {
    db.close();
  }
}

/** The fake's calls from the process that took the turn (Node also starts catalog and account probes). */
function turnCalls(calls) {
  const owner = calls.find((call) => call.method === "turn/start")?.pid;
  return calls.filter((call) => call.pid === owner).map(({ method, params }) => ({ method, params }));
}

async function capture(kind, format, steps, options = {}) {
  const place = await startCodexPlace(kind, format, options);
  try {
    const feed = await place.listen();
    const { walk } = normalizer(place);
    const answers = [];
    const send = async (text, extra) => answers.push(await place.send(text, extra));
    await steps({ place, feed, send, answers });
    await settledMessages(place, "chat", options.rests);
    const bots = await place.bots();
    const task = bots.find((bot) => bot.id === place.bot())?.tasks.find((one) => one.threadId === place.thread());
    const rows = storedRows(place);
    const index = new Map(rows.map((row, position) => [row.id, `row ${position}`]));
    const shown = rows.map(({ id: _id, parentId, ...row }) => ({ ...row, parent: index.get(parentId) ?? null, requestMessageId: index.get(row.requestMessageId) }));
    return walk({
      answers: answers.map(({ status, body }) => ({ status, body })),
      rows: shown,
      events: feed.frames.filter((frame) => frame.kind === "runtime" && frame.event.threadId === place.thread()).map(({ event }) => event),
      task: { usage: task.usage, modelSelection: task.modelSelection, resumeCursors: task.resumeCursors, cwd: task.cwd, busy: task.busy, activity: task.activity },
      calls: turnCalls(await place.calls()),
    });
  } finally {
    await place.close();
  }
}

const both = async (format, steps, options) => ({
  node: await capture("node", format, steps, options),
  rust: await capture("rust", format, steps, options),
});

for (const format of [2, 3]) {
  test(`Codex plain send with streamed reply and tool activity on a format ${format} directory matches Node`, { timeout: 240_000 }, async () => {
    const { node, rust } = await both(format, async ({ send }) => { await send("Say hello"); });
    assert.equal(node.answers[0].status, 202, JSON.stringify(node.answers));
    assert.ok(node.rows.some((row) => row.kind === "text" && row.text === "done from fake codex"));
    assert.deepEqual(rust, node);
  });
}

const equalToNode = (title, steps, options, todo) => {
  for (const format of [2, 3]) {
    test(`Codex ${title} on a format ${format} directory matches Node`, { timeout: 240_000, ...(todo ? { todo } : {}) }, async () => {
      const { node, rust } = await both(format, steps, options);
      assert.equal(node.answers[0].status, 202, JSON.stringify(node.answers));
      if (options.masked) {
        const rows = JSON.stringify(node.rows);
        assert.match(rows, /«redacted/u, "Node masked the credential");
        assert.ok(!rows.includes(options.masked), "no credential is left in the rows");
      }
      assert.deepEqual(rust, node);
    });
  }
};

equalToNode("second send resuming the session", async ({ place, send }) => {
  await send("Say hello");
  await settledMessages(place);
  await send("And again");
});
equalToNode("second send resuming a session the app-server still has", async ({ place, send }) => {
  await send("Say hello");
  await settledMessages(place);
  await send("And again");
}, { fake: { FAKE_CODEX_MODE: "resume" } });
equalToNode("signed-out", async ({ send }) => { await send("Say hello"); }, { fake: { FAKE_CODEX_MODE: "logged-out" }, rests: ["waiting-on-you"] },
  "Node also marks the request unsent and writes a sign-in notice row first (limit-notices.ts); the Rust server does neither yet");
// Built at run time so no credential-shaped text sits in this file.
const secret = randomBytes(9).toString("hex");
const credential = () => `${["API", "KEY"].join("_")}=${secret}`;
equalToNode("tool input with a credential, one inside quotes", async ({ send }) => { await send("Say hello"); },
  { fake: { FAKE_CODEX_COMMAND: `echo "${credential()}" && echo '${credential()}' && ${credential()} ls` }, masked: secret });
equalToNode("error message carrying a credential", async ({ send }) => { await send("Say hello"); },
  { fake: { FAKE_CODEX_START_ERROR: JSON.stringify({ code: -32603, message: `refused: "${credential()}" and ${credential()}` }) }, rests: ["idle", "waiting-on-you"], masked: secret });
equalToNode("usage limit", async ({ send }) => { await send("Say hello"); }, { fake: { FAKE_CODEX_MODE: "usage-limit" } });
equalToNode("app-server crash with a retry", async ({ send }) => { await send("Say hello"); }, { fake: { FAKE_CODEX_LAUNCH_CRASHES: "1" } });
equalToNode("app-server crash on every try", async ({ send }) => { await send("Say hello"); }, { fake: { FAKE_CODEX_LAUNCH_CRASHES: "9" } });
equalToNode("turn that retries and completes", async ({ send }) => { await send("Say hello"); }, { fake: { FAKE_CODEX_MODE: "retry-then-complete" } });

// Issue #9726: only Ask may start a Codex turn. The send is accepted and settles as the refusal Claude's dispatch leaves for a level it refuses; no process starts.
const REFUSED = [
  ["Auto", { approvalMode: "auto" }],
  ["Full access", { approvalMode: "full" }],
  ["Edits", { approvalMode: "edits" }],
  ["Custom", { approvalMode: "custom" }],
  ["the legacy auto-approve flag", { approvalMode: null, autoApprove: true }],
  ["Ask with a standing grant", { approvalMode: "ask", approvalGrant: { grantedAt: 1 } }],
];
for (const format of [2, 3]) {
  for (const [name, patch] of REFUSED) {
    test(`Codex turn under ${name} is refused before any process starts on a format ${format} directory`, { timeout: 120_000 }, async () => {
      const place = await startCodexPlace("rust", format, { patches: { chat: patch } });
      try {
        await place.listen();
        const answer = await place.send("Say hello");
        assert.equal(answer.status, 202, JSON.stringify(answer));
        await settledMessages(place);
        const rows = storedRows(place).map((row) => [row.role, row.kind, row.tool?.name ?? row.text]);
        assert.deepEqual(rows.slice(0, 2), [["user", "text", "Say hello"], ["bot", "activity", "error: Could not start Claude."]]);
        assert.deepEqual(await place.calls(), [], "the fake Codex was never started");
      } finally {
        await place.close();
      }
    });
  }
}
