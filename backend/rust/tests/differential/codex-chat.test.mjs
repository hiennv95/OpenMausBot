// Plays the same chat through pinned Node and the Rust server, each with a Codex bot over the repository's fake app-server,
// and compares what the person sees (HTTP answers, rows in messages.db, runtime events) and what the fake received.
import { randomBytes, randomUUID } from "node:crypto";
import assert from "node:assert/strict";
import { tmpdir } from "node:os";
import { readFileSync, realpathSync, unlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { DatabaseSync, request, settledMessages, startCodexPlace, waitFor } from "./codex-chat-rig.mjs";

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

/** Every app-server that ran a turn, numbered in order, so a kept process shows as one number across turns. */
function processCalls(calls) {
  const owners = [...new Set(calls.filter((call) => /^(turn\/start|thread\/compact\/start)$/.test(call.method)).map((call) => call.pid))];
  return calls.filter((call) => owners.includes(call.pid)).map(({ pid, method, params }) => ({ process: owners.indexOf(pid), method, params }));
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
    const pick = async (body) => answers.push(await place.pickModel(body));
    await steps({ place, feed, send, pick, answers });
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
      calls: (options.processes ? processCalls : turnCalls)(await place.calls()),
      ...(options.claude ? { prompts: await place.prompts() } : {}),
      ...(options.fake?.FAKE_CODEX_MCP_START ? { mounts: JSON.parse(readFileSync(join(place.root, "dump.json"), "utf8")).mcpStartup } : {}),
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
      assert.equal(node.answers[0].status, options?.status ?? 202, JSON.stringify(node.answers));
      if (options?.masked) {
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
const SIGNED_OUT = { fake: { FAKE_CODEX_MODE: "logged-out" }, rests: ["waiting-on-you"] };
equalToNode("signed-out", async ({ send }) => { await send("Say hello"); }, SIGNED_OUT);
equalToNode("signed-out twice in one stretch", async ({ place, send }) => {
  await send("Say hello");
  await settledMessages(place, "chat", ["waiting-on-you"]);
  await send("And again");
}, SIGNED_OUT);
equalToNode("signed-out with a second bot on the same engine", async ({ send }) => { await send("Say hello"); },
  { ...SIGNED_OUT, names: ["chat", "other", "third", "fourth", "fifth"] });
equalToNode("signed-out with a backup on the same engine", async ({ send }) => { await send("Say hello"); },
  { ...SIGNED_OUT, patches: { chat: { fallback: [{ instanceId: "codex", model: "gpt-fake-other" }] } } });
const OTHER = { instanceId: "codex", model: "gpt-fake-other" };
equalToNode("model changed for one conversation", async ({ send, pick }) => {
  await pick({ modelSelection: OTHER });
  await send("Say hello");
}, { status: 200 });
equalToNode("model changed and changed back to the bot's", async ({ pick }) => {
  await pick({ modelSelection: OTHER });
  await pick({ modelSelection: { instanceId: "codex", model: "gpt-fake-default" } });
}, { status: 200 });
for (const [title, body] of [
  ["without a model", { modelSelection: { instanceId: "codex" } }],
  ["without an instance", { modelSelection: { model: "gpt-fake-other" } }],
  ["that is no object", { modelSelection: "gpt-fake-other" }],
  ["with an unknown effort", { modelSelection: { ...OTHER, effort: "enormous" } }],
  ["to a model the engine does not offer", { modelSelection: OTHER, requireAvailableModel: true }],
  ["with a flag that is no boolean", { modelSelection: OTHER, requireAvailableModel: "yes" }],
]) {
  equalToNode(`model change ${title}`, async ({ pick }) => { await pick(body); }, { status: 400 });
}
equalToNode("Claude, then Codex, then Claude again in one conversation", async ({ place, send, pick }) => {
  await send("Remember the word heron");
  await settledMessages(place);
  await pick({ modelSelection: { instanceId: "codex", model: "gpt-fake-default" } });
  await send("Which word?");
  await settledMessages(place);
  await pick({ modelSelection: { instanceId: "claude", model: "claude-sonnet-5" } });
  await send("Say it once more");
}, { claude: true });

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

// Controls: a person answers (or stops) a turn the fake app-server holds open on a request.
const openCard = async (place, after) => {
  let card;
  await waitFor(async () => {
    card = (await place.messages()).find((row) => row.card?.requestId && row.card.requestId !== after?.requestId && !row.card.answered)?.card;
    return Boolean(card);
  }, 30_000);
  return card;
};
const answerCard = (place, card, body) => request(place.url, `/api/bots/${place.bot()}/respond`, {
  method: "POST", headers: place.json, body: JSON.stringify({ threadId: place.thread(), requestId: card.requestId, ...body }),
});
const REQUESTS = {
  "command approval": { MODE: "approval", REQUEST: { method: "item/commandExecution/requestApproval", params: { command: "rm -rf scratch", cwd: "/tmp" } } },
  "app approval": { MODE: "approval" },
  "question": { MODE: "question" },
  "form": { MODE: "mcp-form" },
};
const open = ({ MODE, REQUEST }) => ({ FAKE_CODEX_MODE: MODE, ...(REQUEST ? { FAKE_CODEX_APPROVAL_REQUEST: JSON.stringify(REQUEST) } : {}) });
const ANSWERS = {
  "command approval": [["allowed", { behavior: "allow" }], ["denied", { behavior: "deny" }], ["denied in words", { behavior: "deny", message: "No, not that." }]],
  "app approval": [["allowed", { behavior: "allow" }], ["denied", { behavior: "deny" }]],
  "question": [["answered", { behavior: "answer", message: "Atlas" }]],
  "form": [["answered", { behavior: "answer", message: "Atlas" }], ["denied", { behavior: "deny" }]],
};
for (const [kind, request_] of Object.entries(REQUESTS)) {
  for (const [name, body] of ANSWERS[kind]) {
    equalToNode(`${kind} ${name}`, async ({ place, send, answers }) => {
      await send("Say hello");
      const card = await openCard(place);
      answers.push(await answerCard(place, card, body));
    }, { fake: open(request_), rests: ["idle", "waiting-on-you"] });
  }
  equalToNode(`${kind} left open while Stop is pressed`, async ({ place, send, feed, answers }) => {
    await send("Say hello");
    await openCard(place);
    const { event } = await feed.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.started" && frame.event.threadId === place.thread());
    answers.push(await request(place.url, `/api/bots/${place.bot()}/interrupt`, { method: "POST", headers: place.json, body: JSON.stringify({ threadId: place.thread(), turnId: event.turnId }) }));
  }, { fake: open(request_), rests: ["idle", "waiting-on-you"] });
}

const held = open(REQUESTS["command approval"]);
equalToNode("steering a running turn", async ({ place, send, answers }) => {
  await send("Say hello");
  const card = await openCard(place);
  await send("Also say it twice.");
  answers.push(await answerCard(place, card, { behavior: "allow" }));
}, { fake: held });
equalToNode("queued follow-up", async ({ place, send, answers }) => {
  await send("Say hello");
  const card = await openCard(place);
  await send("Then say goodbye.", { followUp: "queue" });
  answers.push(await answerCard(place, card, { behavior: "allow" }));
  answers.push(await answerCard(place, await openCard(place, card), { behavior: "allow" }));
}, { fake: held });
equalToNode("edit and resend", async ({ place, send, answers }) => {
  await send("Say hello");
  const first = await openCard(place);
  answers.push(await answerCard(place, first, { behavior: "allow" }));
  await settledMessages(place);
  const edit = await request(place.url, `/api/bots/${place.bot()}/messages/${answers[0].body.message.id}/edit`, {
    method: "POST", headers: place.json, body: JSON.stringify({ threadId: place.thread(), text: "Say hi instead.", sendId: randomUUID() }),
  });
  answers.push(edit);
  answers.push(await answerCard(place, await openCard(place, first), { behavior: "allow" }));
}, { fake: held });

for (const [name, body] of [["allowed", { behavior: "allow" }], ["denied", { behavior: "deny" }]]) {
  equalToNode(`MCP tool elicitation ${name}`, async ({ place, send, answers }) => {
    await send("Say hello");
    answers.push(await answerCard(place, await openCard(place), body));
  }, { fake: open({ MODE: "mcp-elicitation" }), rests: ["idle", "waiting-on-you"] });
}

const neverOpened = () => join(tmpdir(), `omb-codex-gate-${randomUUID()}`);
const interrupt = (place, body = {}) => request(place.url, `/api/bots/${place.bot()}/interrupt`, { method: "POST", headers: place.json, body: JSON.stringify({ threadId: place.thread(), ...body }) });
equalToNode("Stop while the reply is streaming", async ({ place, send, feed, answers }) => {
  await send("Say hello");
  const { event } = await feed.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.started" && frame.event.threadId === place.thread());
  await waitFor(async () => (await place.messages()).filter((row) => row.kind === "activity").length >= 2, 30_000);
  answers.push(await interrupt(place, { turnId: event.turnId }));
}, { fake: { FAKE_CODEX_COMMAND_GATE: neverOpened() } });
equalToNode("Stop before the app-server has answered", async ({ place, send, answers }) => {
  await send("Say hello");
  await waitFor(async () => (await place.calls()).some((call) => call.method === "initialize" && call.params?.clientInfo?.version === "0.1.213"), 30_000);
  answers.push(await interrupt(place));
}, { fake: { FAKE_CODEX_STARTUP_DELAY_MS: "60000" } });

// Several errors in one turn: Node writes one row for each as it comes, and none once the person pressed Stop.
const ERRORS = { FAKE_CODEX_ERRORS_BEFORE_COMPLETED: JSON.stringify(["first problem", "second problem"]) };
equalToNode("turn that completes after two errors", async ({ send }) => { await send("Say hello"); }, { fake: ERRORS });
equalToNode("failed turn with two errors more", async ({ send }) => { await send("Say hello"); }, { fake: { FAKE_CODEX_MODE: "legacy-error", ...ERRORS } });
equalToNode("error that arrives after the person's Stop", async ({ place, send, feed, answers }) => {
  await send("Say hello");
  const { event } = await feed.until((frame) => frame.kind === "runtime" && frame.event.type === "turn.started" && frame.event.threadId === place.thread());
  await waitFor(async () => (await place.messages()).filter((row) => row.kind === "activity").length >= 2, 30_000);
  answers.push(await interrupt(place, { turnId: event.turnId }));
}, { fake: { FAKE_CODEX_COMMAND_GATE: neverOpened(), ...ERRORS } });

for (const [name, body] of [["allowed and remembered", { behavior: "allow", rememberCommand: true }], ["denied with the remember box ticked", { behavior: "deny", rememberCommand: true }]]) {
  equalToNode(`command approval ${name}`, async ({ place, send, answers }) => {
    await send("Say hello");
    const card = await openCard(place);
    answers.push(await answerCard(place, card, body));
    if (body.behavior === "deny") answers.push(await answerCard(place, card, { behavior: "deny" }));
    await settledMessages(place);
    const saved = (() => { try { return readFileSync(join(place.dir, "command-allowlist.json"), "utf8"); } catch { return null; } })();
    answers.push({ status: null, body: { saved: saved && JSON.parse(saved) } });
  }, { fake: held });
}

const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j2ioAAAAASUVORK5CYII=", "base64");
const MB = 1024 * 1024;
const store = async (place, bytes = PNG) => {
  const stored = await fetch(`${place.url}/api/attachments`, { method: "POST", headers: { ...place.desk, "content-type": "image/png" }, body: bytes });
  assert.equal(stored.status, 201);
  return (await stored.json()).path;
};
const tag = (path) => `<attached-image path="${path}" name="a.png" />`;
equalToNode("image attachment", async ({ place, send }) => { await send(`What is in this?\n\n${tag(await store(place))}`); }, {});
equalToNode("two image attachments", async ({ place, send }) => {
  await send(`Compare these.\n\n${tag(await store(place))}\n\n${tag(await store(place, Buffer.concat([PNG, Buffer.from("x")])))}`);
}, {});
equalToNode("image attachment on the line after the words", async ({ place, send }) => { await send(`What is in this?\n${tag(await store(place))}\nand then`); }, {});
equalToNode("image attachment with words on the next line", async ({ place, send }) => { await send(`What is in this?\n\n${tag(await store(place))}\nand then`); }, {});
equalToNode("image attachment inside a code fence", async ({ place, send }) => { await send(`Look:\n\n\`\`\`\n${tag(await store(place))}\n\`\`\`\n`); }, {});
equalToNode("earlier picture replayed after a rewind", async ({ place, send }) => {
  const first = await send(`What is in this?\n\n${tag(await store(place))}`);
  await settledMessages(place);
  const second = await send("And again");
  await settledMessages(place);
  assert.ok(first.body.message && second.body.message);
  await request(place.url, `/api/bots/${place.bot()}/messages/${second.body.message.id}/edit`, {
    method: "POST", headers: place.json, body: JSON.stringify({ threadId: place.thread(), text: "Say it differently.", sendId: randomUUID() }),
  });
}, {});
equalToNode("picture sent while the turn runs", async ({ place, send }) => {
  await send("Say hello");
  await waitFor(async () => (await place.calls()).some((call) => call.method === "turn/start"), 30_000);
  await send(`And this?\n\n${tag(await store(place))}`);
  await interrupt(place);
}, { fake: { FAKE_CODEX_COMMAND_GATE: neverOpened() } });
equalToNode("image attachment whose file is gone", async ({ place, send }) => {
  const path = await store(place);
  unlinkSync(path);
  await send(`What is in this?\n\n${tag(path)}`);
}, {});
equalToNode("image attachment over the size of one picture", async ({ place, send }) => {
  const path = join(place.dir, "attachments", `${randomUUID()}.png`);
  writeFileSync(path, Buffer.concat([PNG, Buffer.alloc(10 * MB)]));
  await send(`What is in this?\n\n${tag(path)}`);
}, {});
equalToNode("image attachment that is no stored file", async ({ place, send }) => {
  await send(`What is in this?\n\n${tag(join(place.root, "outside.png"))}\n\n${tag(join(place.dir, "attachments", "not-a-picture.png"))}`);
}, {});
equalToNode("eleven pictures in one message", async ({ place, send }) => {
  const paths = [];
  for (let at = 0; at < 11; at += 1) paths.push(await store(place, Buffer.concat([PNG, Buffer.from(String(at))])));
  await send(`Look.\n\n${paths.map(tag).join("\n\n")}`);
}, { status: 413 });
equalToNode("pictures over forty megabytes together", async ({ place, send }) => {
  const paths = [];
  for (let at = 0; at < 5; at += 1) paths.push(await store(place, Buffer.concat([PNG, Buffer.alloc(9.9 * MB, at)])));
  await send(`Look.\n\n${paths.map(tag).join("\n\n")}`);
}, { status: 413 });

const CLAUDE_CURSOR = { claude: "claude-session-from-before" };
equalToNode("first Codex send in a conversation that ran on Claude", async ({ send }) => {
  await send("Say hello");
}, { patches: { chat: { resumeCursors: CLAUDE_CURSOR } } },
"Seeding a cursor through the store makes pinned Node run the thread in the data folder with a null task folder; the Rust dispatch gives it its task folder, as it does for Claude. The cursor itself is kept alongside Codex's in both");

// Warm reuse: the app-server of a completed turn serves the conversation's next turn while nothing it was started with changed.
const KEEP = { env: { OMB_CODEX_SESSION_KEEP: "1" }, processes: true };
const twice = (between) => async ({ place, send, pick }) => {
  await send("Say hello");
  await settledMessages(place);
  await between?.({ place, send, pick });
  await send("And again");
};
equalToNode("second send on the kept app-server", twice(), KEEP);
equalToNode("third send on the kept app-server", async (context) => {
  await twice()(context);
  await settledMessages(context.place);
  await context.send("Once more");
}, KEEP);
equalToNode("send after the model changed", twice(({ pick }) => pick({ modelSelection: OTHER })), KEEP);
equalToNode("send after the kept app-server was killed", twice(async ({ place }) => {
  const { pid } = (await place.calls()).find((call) => call.method === "turn/start");
  process.kill(pid, "SIGKILL");
  await waitFor(async () => { try { process.kill(pid, 0); return false; } catch { return true; } }, 30_000);
}), KEEP);
equalToNode("send after a turn that failed", twice(), { ...KEEP, fake: { FAKE_CODEX_MODE: "usage-limit" } });

const compactNow = (then) => async ({ place, send }) => {
  await send("Say hello");
  await settledMessages(place);
  await request(place.url, `/api/bots/${place.bot()}/compact`, { method: "POST", headers: place.json, body: JSON.stringify({ threadId: place.thread() }) });
  await then({ place, send });
};
equalToNode("compact now on the kept app-server", compactNow(async ({ place, send }) => {
  await settledMessages(place);
  await send("And again");
}), KEEP);
equalToNode("compact now with a compaction that never completes, then stopped", compactNow(async ({ place }) => {
  await waitFor(async () => (await place.calls()).some((call) => call.method === "thread/compact/start"), 30_000);
  await interrupt(place);
  await settledMessages(place);
}), { ...KEEP, fake: { FAKE_CODEX_COMPACT: "hang" } });
equalToNode("Codex compacts by itself during a turn", async ({ send }) => { await send("Say hello"); }, { fake: { FAKE_CODEX_COMPACTION: "1" } });
equalToNode("a command's output in the status line", async ({ send }) => { await send("Say hello"); }, {
  fake: {
    FAKE_CODEX_COMMAND_OUTPUT: JSON.stringify(["building\n", "export WORDS=quiet words\n", "done\n"]),
    FAKE_CODEX_COMMAND_OUTPUT_MS: "1100",
  },
});

const botModel = (place, body) => request(place.url, `/api/bots/${place.bot()}/model`, { method: "PATCH", headers: place.json, body: JSON.stringify(body) });
equalToNode("bot's model changed", async ({ place, send, pick, answers }) => {
  await pick({ modelSelection: OTHER });
  answers.push(await botModel(place, OTHER));
  await send("Say hello");
}, { status: 200 });
equalToNode("bot's model changed with a variant", async ({ place, answers }) => {
  answers.push(await botModel(place, { ...OTHER, variant: "high" }));
}, { status: 400 });
equalToNode("bot's model changed with a field that is none of a model's", async ({ place, answers }) => {
  answers.push(await botModel(place, { ...OTHER, approvalMode: "full" }));
}, { status: 400 });
equalToNode("model picked as the bot's new default", async ({ send, pick }) => {
  await pick({ modelSelection: OTHER, updateBotDefault: true });
  await send("Say hello");
}, { status: 200 });
equalToNode("model picked with the permissions reset to Ask", async ({ pick }) => {
  await pick({ modelSelection: OTHER, resetApprovalToAsk: true });
}, { status: 200 });
equalToNode("model picked as the default with the permissions reset to Ask", async ({ pick }) => {
  await pick({ modelSelection: OTHER, updateBotDefault: true, resetApprovalToAsk: true });
}, { status: 200 });

// The fake starts every mount the turn names over stdio, as codex-cli does, and lists its tools: a real MCP handshake with
// each of the OpenMausBot mounts. No tool is called through them here.
equalToNode("OpenMausBot mounts started by the engine", async ({ send }) => { await send("Say hello"); }, { fake: { FAKE_CODEX_MCP_START: "1" } });

// A plan with a usable token would have pinned Node call the real service, so only the signed-out plan is compared.
test("A signed-out ChatGPT plan offers the same models as on Node", { timeout: 120_000 }, async () => {
  const offered = async (kind) => {
    const place = await startCodexPlace(kind, 3, { config: { instances: { chatgpt: { driver: "codex", config: { authMode: "chatgpt-plan" } } } } });
    try {
      const { body } = await request(place.url, "/api/instances", { headers: place.desk });
      return body.instances.find((row) => row.instanceId === "chatgpt").models;
    } finally {
      await place.close();
    }
  };
  assert.deepEqual(await offered("rust"), await offered("node"));
});
