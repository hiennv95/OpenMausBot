import assert from "node:assert/strict";
import { mkdir, readdir, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { http } from "../../../../companion/test/e2e/rig.ts";
import { call, JSON_HEADERS, rig, TOPOLOGIES } from "./companion-rig.mjs";

const skip = process.platform === "win32";
const VOLATILE = new Set(["id", "parentId", "threadId", "at", "createdAt", "updatedAt", "turnCompletedAt", "activeLeafId", "lastReadMessageId", "messageId"]);

const parsed = (answer) => {
  const text = answer.body.toString();
  try { return { status: answer.status, body: text ? JSON.parse(text) : null }; } catch { return { status: answer.status, body: text }; }
};
const steady = (value) => JSON.parse(JSON.stringify(value), (key, field) => VOLATILE.has(key) && field !== null ? `<${key}>` : field);
const workspace = (r) => join(dirname(r.companionDir), "workspace");
const rows = async (r, thread = r.thread) => (await call(r.api, "GET", `/api/threads/${thread}/messages`)).body.messages;

test("a phone forks a bot's conversation as pinned Node forks it, and a room's stays closed", {
  skip, timeout: 240_000,
}, async (t) => {
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply: "Unused reply.", cadence: "8:100" });
    const [phone] = r.devices;
    const session = await r.connect(phone.token);
    const fork = (path, body) => http(session, "POST", path, { token: phone.token, headers: JSON_HEADERS, body }).then(parsed);
    const tasks = async () => (await call(r.api, "GET", "/api/bots")).body.bots.find((bot) => bot.id === r.bot).tasks;
    const before = (await tasks()).length;
    const latest = await fork(`/api/bots/${r.bot}/tasks/${r.thread}/forks`, JSON.stringify({ latest: true }));
    const forked = latest.status === 201 ? await rows(r, latest.body.task.threadId) : [];
    const after = (await tasks()).length;
    const badBody = await fork(`/api/bots/${r.bot}/tasks/${r.thread}/forks`, JSON.stringify({ latest: "yes" }));
    const notJson = await fork(`/api/bots/${r.bot}/tasks/${r.thread}/forks`, "{");
    const missing = await fork(`/api/bots/${r.bot}/tasks/no-such-thread/forks`, JSON.stringify({ latest: true }));
    const missingMessage = await fork(`/api/bots/${r.bot}/tasks/${r.thread}/forks`, JSON.stringify({ messageId: "no-such-message" }));
    const side = await fork(`/api/bots/${r.bot}/tasks/${r.thread}/forks`, JSON.stringify({ side: "ended-side" }));
    const room = await fork(`/api/groups/no-such-room/tasks/${r.thread}/forks`, JSON.stringify({ latest: true }));
    session.shutdown();
    results[topology] = {
      latest: latest.status === 201
        ? { status: 201, keys: Object.keys(latest.body).sort(), task: steady(latest.body.task), copied: steady(forked.map(({ role, kind, text }) => ({ role, kind, text }))) }
        : latest,
      added: after - before, badBody, notJson, missing, missingMessage, side, room,
    };
    t.diagnostic(JSON.stringify({ topology, ...results[topology] }));
  }
  assert.equal(results.T1.latest.status, 201);
  assert.equal(results.T1.added, 1);
  assert.deepEqual(results.T2, results.T1);
  assert.deepEqual(results.T3, results.T1);
});

test("a phone exports a conversation as pinned Node exports it", {
  skip, timeout: 240_000,
}, async (t) => {
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply: "Unused reply.", cadence: "8:100" });
    const [phone] = r.devices;
    const session = await r.connect(phone.token);
    const read = async (path) => {
      const answer = await http(session, "GET", path, { token: phone.token });
      const type = answer.headers["content-type"];
      const text = answer.body.toString();
      return {
        status: answer.status, type, disposition: answer.headers["content-disposition"] ?? null,
        body: String(type).startsWith("application/json") ? steady(JSON.parse(text)) : text,
      };
    };
    results[topology] = {
      markdown: await read(`/api/threads/${r.thread}/export`),
      json: await read(`/api/threads/${r.thread}/export?format=json`),
      badFormat: await read(`/api/threads/${r.thread}/export?format=csv`),
      missing: await read("/api/threads/no-such-thread/export"),
      badPath: await read("/api/threads/a.b/export"),
    };
    session.shutdown();
    t.diagnostic(JSON.stringify({ topology, ...results[topology] }));
  }
  assert.equal(results.T1.markdown.status, 200);
  assert.deepEqual(results.T2, results.T1);
  assert.deepEqual(results.T3, results.T1);
});

test("a phone reads and discards attachments by the names pinned Node takes", {
  skip, timeout: 240_000,
}, async (t) => {
  const results = {};
  const planted = ["Photo_1.PNG", "photo.PNG", "photo_1.png", "note_1.txt"];
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply: "Unused reply.", cadence: "8:100" });
    const attachments = join(workspace(r), "attachments");
    await mkdir(attachments, { recursive: true, mode: 0o700 });
    for (const name of planted) await writeFile(join(attachments, name), Buffer.from("planted"), { mode: 0o600 });
    const [a, b] = r.devices;
    const sessionA = await r.connect(a.token);
    const sessionB = await r.connect(b.token);
    const as = (session, token) => (method, path, options = {}) => http(session, method, path, { token, ...options }).then(parsed);
    const phoneA = as(sessionA, a.token);
    const phoneB = as(sessionB, b.token);
    const reads = {};
    for (const name of planted) reads[name] = await phoneA("GET", `/api/attachments/${name}`);
    const discards = {};
    for (const name of ["note_1.txt", "Photo_1.PNG"]) discards[name] = await phoneA("DELETE", `/api/attachments/${name}`);
    const uploaded = await phoneA("POST", "/api/attachments", { headers: { "content-type": "image/png" }, body: Buffer.from([1, 2, 3, 4]) });
    const name = uploaded.status === 201 ? uploaded.body.path.split("/").at(-1) : null;
    const otherPhone = name ? await phoneB("DELETE", `/api/attachments/${name}`) : null;
    const own = name ? await phoneA("DELETE", `/api/attachments/${name}`) : null;
    const left = (await readdir(attachments)).filter((file) => planted.includes(file) || file === name).sort();
    sessionA.shutdown();
    sessionB.shutdown();
    results[topology] = {
      reads: Object.fromEntries(Object.entries(reads).map(([key, { status, body }]) => [key, { status, body: typeof body === "string" ? "<bytes>" : body }])),
      discards, uploaded: uploaded.status, otherPhone, own, left,
    };
    t.diagnostic(JSON.stringify({ topology, ...results[topology] }));
  }
  assert.deepEqual(results.T1.reads["Photo_1.PNG"], { status: 404, body: { error: "no such attachment" } });
  assert.deepEqual(results.T1.discards["note_1.txt"], { status: 404, body: { error: "no such attachment" } });
  assert.deepEqual(results.T1.own, { status: 200, body: { ok: true } });
  assert.deepEqual(results.T1.left, [...planted].sort());
  assert.deepEqual(results.T2, results.T1);
  assert.deepEqual(results.T3, results.T1);
});

test("a phone's reactions are stored, cleared and refused as pinned Node does, up to a bot being asked", {
  skip, timeout: 240_000,
}, async (t) => {
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply: "Reply to a thumbs up.", cadence: "8:100" });
    const [phone] = r.devices;
    const session = await r.connect(phone.token);
    const start = await rows(r);
    const reply = start.find((row) => row.role === "bot" && row.text === "Persisted reply").id;
    const asked = start.find((row) => row.role === "user" && row.text === "Persisted request").id;
    const path = (message, thread = r.thread) => `/api/threads/${thread}/messages/${message}/reactions`;
    const react = async (message, body, raw) => {
      const answer = parsed(await http(session, "POST", path(message), { token: phone.token, headers: JSON_HEADERS, body: raw ?? JSON.stringify(body) }));
      return shape(answer);
    };
    const shape = ({ status, body }) => status === 200
      ? { status, delivery: body.delivery, text: body.message?.text, reactions: reactionsOf(body.message) }
      : { status, body };
    const reactionsOf = (row) => row?.reactions?.map(({ at, ...rest }) => ({ ...rest, at: typeof at })) ?? null;
    const stored = async () => {
      const now = await rows(r);
      return { reply: reactionsOf(now.find((row) => row.id === reply)), asked: reactionsOf(now.find((row) => row.id === asked)) };
    };
    const steps = {
      heart: await react(reply, { emoji: "❤️" }),
      heartAgain: await react(reply, { emoji: "❤" }),
      offWhenNone: await react(reply, { emoji: "👀", on: false }),
      slackDown: await react(reply, { emoji: ":-1:" }),
      onUserLine: await react(asked, { emoji: "👍" }),
      unknownEmoji: await react(reply, { emoji: "🔥" }),
      badOn: await react(reply, { emoji: "👀", on: "yes" }),
      notJson: await react(reply, undefined, "{"),
      noEmoji: await react(reply, {}),
      missingMessage: await react("no-such-message", { emoji: "👀" }),
      missingThread: shape(parsed(await http(session, "POST", path(reply, "no-such-thread"), { token: phone.token, headers: JSON_HEADERS, body: JSON.stringify({ emoji: "👀" }) }))),
      badPath: shape(parsed(await http(session, "POST", path("a.b"), { token: phone.token, headers: JSON_HEADERS, body: JSON.stringify({ emoji: "👀" }) }))),
    };
    const afterPhone = await stored();
    const desktop = await call(r.api, "POST", path(reply), { emoji: "🎉" });
    steps.desktop = shape(desktop);
    const afterDesktop = await stored();
    steps.thumbsUp = await react(reply, { emoji: "👍" });
    const afterThumbsUp = await stored();
    session.shutdown();
    results[topology] = { steps, afterPhone, afterDesktop, afterThumbsUp };
    t.diagnostic(JSON.stringify({ topology, ...results[topology] }));
  }
  const node = results.T1;
  assert.deepEqual(node.steps.heart, { status: 200, delivery: "noted", text: "Persisted reply", reactions: [{ emoji: "❤️", by: "user", at: "number" }] });
  assert.deepEqual(node.steps.heartAgain, { status: 200, delivery: "none", text: "Persisted reply", reactions: null });
  assert.deepEqual(node.afterPhone, { reply: [{ emoji: "👎", by: "user", at: "number" }], asked: [{ emoji: "👍", by: "user", at: "number" }] });
  assert.deepEqual(node.afterDesktop.reply, [{ emoji: "🎉", by: "user", at: "number" }]);
  assert.equal(node.steps.thumbsUp.status, 200);
  assert.ok(["started", "queued"].includes(node.steps.thumbsUp.delivery));
  for (const topology of ["T2", "T3"]) {
    const { thumbsUp, ...steps } = results[topology].steps;
    const { thumbsUp: _nodeThumbsUp, ...nodeSteps } = node.steps;
    assert.deepEqual(steps, nodeSteps, `${topology} steps`);
    assert.deepEqual(results[topology].afterPhone, node.afterPhone, `${topology} stored after the phone`);
    assert.deepEqual(results[topology].afterDesktop, node.afterDesktop, `${topology} stored after the desktop`);
    // Gap (B4): a 👍 on a bot's line is the person's reply and starts or queues a turn in pinned Node; Rust answers 501
    // and keeps the reaction that was there.
    assert.equal(thumbsUp.status, 501, `${topology} thumbs up`);
    assert.deepEqual(results[topology].afterThumbsUp, node.afterDesktop, `${topology} stored after the thumbs up`);
  }
});
