import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { cp, mkdtemp, readFile, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { freePortBlock } from "../../../../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../../../../scripts/control-omb.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const LEASE_FILE = "openmausbot-server.lease";
const INBOX_FILE = "place-inbox.json";
const SNAPSHOT = "/api/bots?messages=50";
const DAY = 24 * 60 * 60_000;
const run = promisify(execFile);

async function seed(root) {
  const { stdout } = await run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-conversation-writes", randomUUID(),
  ], { env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 20_000 });
  const seeded = JSON.parse(stdout.trim().split("\n").at(-1));
  const { held, unread } = seeded.conversation;
  const now = Date.now();
  const line = (fields) => ({ at: now - 60_000, kind: "message", from: "Fixture Starter", botId: seeded.bot, ...fields });
  // Keys deliberately out of Node's schema order, with an unknown key and duplicate seen asks.
  await writeFile(join(root, INBOX_FILE), JSON.stringify({
    seenAsks: ["ask-a", "ask-b", "ask-a"],
    lines: [
      line({ text: "News in the unread conversation", id: "line-unread", threadId: unread, extra: 1 }),
      line({ threadId: unread, id: "line-unread-result", kind: "result", text: "Finished work", job: unread }),
      line({ id: "line-held", threadId: held, text: "News in the held conversation", groupId: undefined }),
      line({ id: "line-main", threadId: seeded.active, text: "Main news", untilReply: false }),
      line({ id: "line-guest", threadId: unread, text: "Guest news", guest: "guest-key" }),
      line({ id: "line-old", threadId: seeded.firstTask, text: "Old news", at: now - 40 * DAY }),
      line({ id: "line-fraction", threadId: unread, text: "Fractional time", at: now - 120_000.5, seen: false, done: false }),
    ],
    version: 1,
  }), { mode: 0o600 });
  await writeFile(join(root, "environment-id"), randomUUID());
  return seeded;
}

async function copyWorkspace(source, target) {
  await cp(source, target, {
    recursive: true,
    filter: (path) => ![LEASE_FILE, "tmp"].some((name) => path === join(source, name)) && !path.endsWith(".sock"),
  });
}

async function fixture(t, prefix) {
  const root = await mkdtemp(join(tmpdir(), prefix));
  const children = [];
  const streams = [];
  t.after(async () => {
    streams.forEach((stream) => stream.close());
    await Promise.all(children.map((child) => waitForExit(child, { signal: "SIGTERM" })));
    await removeTempDir(root);
  });
  return { root, children, streams };
}

async function startRust(children, dir, owner) {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1" } });
  children.push(child);
  const stdout = createInterface({ input: child.stdout });
  child.once("close", () => stdout.close());
  const [line] = await Promise.race([
    once(stdout, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  const url = line.split(" ").at(-1);
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  await waitFor(async () => (await call({ url }, "GET", "/api/auth/session", undefined, {
    origin: url, "sec-fetch-site": "same-origin", [ownerHeader]: owner,
  })).status === 200, 3_000);
  return { child, url };
}

async function startNode(children, dir, owner) {
  const port = await freePortBlock([0, 1]);
  const env = verificationServerEnvironment({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
  }, dir, port);
  const source = upstreamPath(".");
  const child = spawn(process.execPath, verificationServerArgs(env, source), { cwd: source, env, stdio: ["ignore", "ignore", "inherit"] });
  children.push(child);
  const url = `http://127.0.0.1:${port}`;
  await waitFor(async () => {
    assert.equal(child.exitCode, null, "pinned Node exited before serving the workspace");
    return (await call({ url }, "GET", "/api/health").catch(() => null))?.body?.pid === child.pid;
  }, 20_000);
  return { child, url };
}

async function call(server, method, path, body, headers) {
  const response = await fetch(server.url + path, {
    method, signal: AbortSignal.timeout(5_000),
    headers: headers ?? { [ownerHeader]: server.owner, origin: server.url, "content-type": "application/json" },
    ...(body !== undefined ? { body: typeof body === "string" ? body : JSON.stringify(body) } : {}),
  });
  const text = await response.text();
  let parsed = text;
  try {
    parsed = text ? JSON.parse(text) : null;
  } catch {}
  return { status: response.status, body: parsed };
}

function withoutCursor({ status, body }) {
  const { cursor: _cursor, ...rest } = body;
  return { status, body: rest };
}

async function views(server, seeded) {
  return {
    snapshot: withoutCursor(await call(server, "GET", SNAPSHOT)),
    notifications: await call(server, "GET", "/api/notifications"),
    inbox: await call(server, "GET", "/api/inbox"),
    count: await call(server, "GET", "/api/inbox/count"),
    search: await call(server, "GET", `/api/search?q=persisted`),
    unreadPage: await call(server, "GET", `/api/threads/${seeded.conversation.unread}/messages`),
  };
}

const frameShape = ({ seq: _seq, cursor: _cursor, ...frame }) => frame;

function writeScript(seeded, owner) {
  const { bot, firstTask, conversation: { held, unread } } = seeded;
  const read = `/api/bots/${bot}/read`;
  const task = (thread) => `/api/bots/${bot}/tasks/${thread}`;
  const refused = (path, method, body) => [
    [method, path, body, { [ownerHeader]: "x".repeat(43), "content-type": "application/json" }],
    [method, path, body, { "content-type": "application/json" }],
    [method, path, body, { [ownerHeader]: owner, origin: "https://elsewhere.example", "content-type": "application/json" }],
    [method, path, body, { [ownerHeader]: owner, "sec-fetch-site": "cross-site", "content-type": "application/json" }],
  ];
  return [
    ...refused(read, "POST", { threadId: unread }),
    ...refused(task(firstTask), "PATCH", { title: "Forged" }),
    ...refused("/api/notifications/read-all", "POST", {}),
    ...refused("/api/notifications/clear", "POST", {}),
    ...refused("/api/notifications/note-held/read", "POST", {}),
    ["POST", read, { threadId: held, reason: "seen" }],
    ["POST", read, { threadId: unread, reason: "seen" }],
    ["POST", read, { threadId: held }],
    ["POST", read, {}],
    ["POST", read, { threadId: "not a task" }],
    ["POST", read, { threadId: "missing-thread" }],
    ["POST", "/api/bots/missing-bot/read", {}],
    ["POST", read, "{not json"],
    ["PATCH", task(firstTask), { title: "\uFEFF  Renamed persisted conversation  " }],
    ["PATCH", task(firstTask), { pinned: true }],
    ["PATCH", task(firstTask), { archivedAt: 1_700_000_000_123 }],
    ["PATCH", task(firstTask), { archivedAt: null, pinned: false }],
    ["PATCH", task(unread), { snoozedUntil: 0 }],
    ["PATCH", task(firstTask), { title: 5 }],
    ["PATCH", task(firstTask), { unread: true }],
    ["PATCH", task(firstTask), { archivedAt: -1 }],
    ["PATCH", task(firstTask), []],
    ["PATCH", task("missing-thread"), { title: "Nobody" }],
    ["POST", "/api/notifications/note-held/read", {}],
    ["POST", "/api/notifications/note-held/read", {}],
    ["POST", "/api/notifications/missing-note/read", {}],
    ["POST", "/api/notifications/read-all", {}],
    ["POST", "/api/notifications/clear?before=1700000000004", {}],
    ["POST", "/api/notifications/clear?before=soon", {}],
    ["POST", "/api/notifications/clear", {}],
  ];
}

async function replay(server, script) {
  const answers = [];
  for (const [method, path, body, headers] of script) {
    answers.push({ request: `${method} ${path}`, ...await call(server, method, path, body, headers) });
  }
  return answers;
}

test("desktop selection persists a different conversation in the default Rust backend", {
  skip: process.platform === "win32", timeout: 85_000,
}, async (t) => {
  const { root, children, streams } = await fixture(t, "omb-production-selection-");
  const nodeDir = await mkdtemp(join(root, "node-"));
  const rustDir = join(root, "rust");
  const seeded = await seed(nodeDir);
  await copyWorkspace(nodeDir, rustDir);
  const owner = randomBytes(32).toString("base64url");
  const node = { ...await startNode(children, nodeDir, owner), owner };
  const rust = { ...await startRust(children, rustDir, owner), owner };
  const { bot, active, firstTask, conversation: { unread, held } } = seeded;
  const task = (thread) => `/api/bots/${bot}/tasks/${thread}`;
  const before = await Promise.all([node, rust].map((server) => views(server, seeded)));
  assert.deepEqual(before[1], before[0]);
  const reads = [];
  for (const [server, directory] of [[node, nodeDir], [rust, rustDir]]) {
    const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner });
    streams.push(stream);
    await stream.until((frame) => frame.kind === "hello");
    const atStart = await call(server, "POST", task(unread) + "?seen=0&seen=1&messages=0&messages=-1", {});
    assert.equal(atStart.status, 200);
    assert.equal(atStart.body.bot.threadId, unread);
    assert.equal(atStart.body.bot.mainThreadId, active);
    assert.equal(atStart.body.bot.messages, undefined);
    assert.deepEqual(await call(server, "GET", "/api/notifications"), before[0].notifications);
    assert.deepEqual(await call(server, "GET", "/api/inbox"), before[0].inbox);
    await stream.until((frame) => frame.kind === "bot" && frame.bot?.threadId === unread);
    const denied = await call(server, "POST", task(held), {}, { [ownerHeader]: owner, origin: "https://elsewhere.example" });
    assert.equal(denied.status, 403);
    assert.equal((await call(server, "GET", SNAPSHOT)).body.bots.find((row) => row.id === bot).threadId, unread);

    const selected = await call(server, "POST", task(unread) + "?seen=0&messages=1", {});
    assert.equal(selected.status, 200);
    assert.equal(selected.body.bot.messages.length, 1);
    const cursorTask = await call(server, "POST", task(firstTask) + "?seen=0&messages=0", {});
    assert.equal(cursorTask.status, 200);
    assert.ok(!JSON.stringify(cursorTask).includes("fixture-private-provider-cursor"));
    let savedBot;
    await waitFor(async () => {
      savedBot = JSON.parse(await readFile(join(directory, "bots.json"), "utf8")).find(({ id }) => id === bot);
      return savedBot.threadId === firstTask;
    }, 3_000);
    const registry = new DatabaseSync(join(directory, "registry.db"), { readOnly: true });
    try {
      const { record } = registry.prepare("SELECT record FROM threads WHERE owner_kind = 'bot' AND owner_id = ? AND thread_id = ?").get(bot, firstTask);
      assert.deepEqual(JSON.parse(record).resumeCursors, { claude: "fixture-private-provider-cursor" });
    } finally {
      registry.close();
    }
    if (server === rust) {
      assert.deepEqual(savedBot.resumeCursors, { claude: "fixture-private-provider-cursor" });
      assert.equal(savedBot.mainThreadKept.id, active);
    }
    const full = await call(server, "POST", task(held), {});
    assert.equal(full.status, 200);
    assert.equal(full.body.bot.messages.length, 2);
    assert.equal(full.body.bot.tasks.find((task) => task.threadId === held).heldUnread, seeded.conversation.heldReply);
    assert.notDeepEqual(await call(server, "GET", "/api/inbox"), before[0].inbox);
    assert.notDeepEqual(await call(server, "GET", "/api/notifications"), before[0].notifications);
    const edited = await call(server, "PATCH", task(unread), { title: "Later conversation" });
    assert.equal(edited.status, 200);
    assert.equal(edited.body.bot.threadId, held, "metadata write must keep the newly selected thread");
    const absent = await call(server, "POST", task("no-such-thread"), {});
    assert.equal(absent.status, 404);
    const bad = await call(server, "POST", task(active) + "?messages=-1", {});
    assert.equal(bad.status, 400);
    reads.push({ atStart, selected, full, edited, views: await views(server, seeded) });
  }
  assert.deepEqual(reads[1], reads[0]);
  const leaseFile = join(rustDir, LEASE_FILE);
  const leaseRecord = await readFile(leaseFile);
  const generationPath = join(rustDir, "registry.generation");
  const generation = await readFile(generationPath);
  await writeFile(leaseFile, "{}");
  try {
    const lost = await call(rust, "POST", task(active) + "?seen=0&messages=0", {});
    assert.equal(lost.status, 500);
    assert.deepEqual(await readFile(generationPath), generation);
  } finally {
    await writeFile(leaseFile, leaseRecord);
  }
  assert.deepEqual(await views(rust, seeded), reads[0].views);
  streams.forEach((stream) => stream.close());
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = { ...await startNode(children, rustDir, owner), owner };
  assert.deepEqual(await views(reopened, seeded), reads[0].views);
});

test("desktop conversation writes match pinned Node and survive switchback", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const { root, children, streams } = await fixture(t, "omb-conversation-writes-");
  const source = await mkdtemp(join(root, "seed-"));
  const seeded = await seed(source);
  const owner = randomBytes(32).toString("base64url");
  const nodeDir = join(root, "node"), rustDir = join(root, "rust");
  await copyWorkspace(source, nodeDir);
  await copyWorkspace(source, rustDir);

  const node = { ...await startNode(children, nodeDir, owner), owner };
  const rust = { ...await startRust(children, rustDir, owner), owner };
  const before = await Promise.all([node, rust].map((server) => views(server, seeded)));
  assert.deepEqual(before[1], before[0]);
  assert.equal(before[0].inbox.body.rows.filter((row) => row.unread).length >= 3, true);
  const desktop = { [ownerHeader]: owner, "sec-fetch-site": "same-origin" };
  await Promise.all(["", "?frames=thread"].flatMap((query) => [node, rust].map(async (server, index) => {
    const position = (query ? 2 : 0) + index;
    streams[position] = await openSse(`${server.url}/api/events${query}`, desktop);
  })));
  await Promise.all(streams.map((stream) => stream.until((frame) => frame.kind === "hello")));

  const script = writeScript(seeded, owner);
  const expected = await replay(node, script);
  const actual = await replay(rust, script);
  for (const [index, answer] of expected.entries()) assert.deepEqual(actual[index], answer, answer.request);
  assert.ok(expected.filter(({ status }) => status === 200).length >= 12);

  const marker = "PATCH-DONE";
  for (const server of [node, rust]) {
    assert.equal((await call(server, "PATCH", `/api/bots/${seeded.bot}/tasks/${seeded.firstTask}`, { title: marker })).status, 200);
  }
  const settled = (frame) => frame.kind === "bot" && frame.bot?.tasks?.some((task) => task.title === marker);
  await Promise.all(streams.map((stream) => stream.until(settled, 10_000)));
  const frames = streams.map((stream) => stream.frames.filter((frame) => !["hello", "ping"].includes(frame.kind)).map(frameShape));
  assert.ok(frames[0].some((frame) => frame.kind === "notifications.read"));
  assert.ok(frames[2].some((frame) => frame.tasksPartial));
  assert.deepEqual(frames[1], frames[0], "whole bot frames");
  assert.deepEqual(frames[3], frames[2], "thread frames");

  const after = await Promise.all([node, rust].map((server) => views(server, seeded)));
  assert.deepEqual(after[1], after[0]);
  assert.notDeepEqual(after[0].snapshot, before[0].snapshot);
  const [nodeInbox, rustInbox] = await Promise.all([nodeDir, rustDir].map((dir) => readFile(join(dir, INBOX_FILE), "utf8")));
  assert.equal(rustInbox, nodeInbox);
  assert.ok(!nodeInbox.includes("line-old") && nodeInbox.includes(".5,"));
  assert.equal((await stat(join(rustDir, INBOX_FILE))).mode & 0o777, 0o600);

  streams.forEach((stream) => stream.close());
  await waitForExit(rust.child, { signal: "SIGTERM" });
  assert.equal(rust.child.exitCode, 0);
  const reopened = { ...await startNode(children, rustDir, owner), owner };
  assert.deepEqual(await views(reopened, seeded), after[0]);
  const next = await call(reopened, "PATCH", `/api/bots/${seeded.bot}/tasks/${seeded.firstTask}`, { pinned: true });
  assert.equal(next.status, 200);
  assert.equal(next.body.task.title, marker);
});

test("a Rust write survives SIGKILL and both backends reopen the same workspace", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const { root, children } = await fixture(t, "omb-conversation-kill-");
  const seeded = await seed(root);
  const owner = randomBytes(32).toString("base64url");
  const { conversation: { unread } } = seeded;

  const rust = { ...await startRust(children, root, owner), owner };
  const marked = await call(rust, "POST", `/api/bots/${seeded.bot}/read`, { threadId: unread });
  assert.equal(marked.status, 200);
  assert.equal(marked.body.bot.tasks.find((task) => task.threadId === unread).unread, false);
  const renamed = await call(rust, "PATCH", `/api/bots/${seeded.bot}/tasks/${unread}`, { title: "Killed after rename" });
  assert.equal(renamed.status, 200);
  assert.equal((await call(rust, "POST", "/api/notifications/read-all", {})).status, 200);
  rust.child.kill("SIGKILL");
  await once(rust.child, "exit");

  const restarted = { ...await startRust(children, root, owner), owner };
  const rustViews = await views(restarted, seeded);
  const task = rustViews.snapshot.body.bots[0].tasks.find((one) => one.threadId === unread);
  assert.equal(task.unread, false);
  assert.equal(task.title, "Killed after rename");
  assert.ok(rustViews.notifications.body.notifications.every((entry) => entry.read));
  restarted.child.kill("SIGKILL");
  await once(restarted.child, "exit");

  const node = { ...await startNode(children, root, owner), owner };
  assert.deepEqual(await views(node, seeded), rustViews);
});
