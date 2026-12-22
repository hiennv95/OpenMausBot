import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { cp, mkdir, mkdtemp, readFile, readdir, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { freePortBlock } from "../../../../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../../../../scripts/control-omb.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const generator = fileURLToPath(new URL("../fixtures/projection-corpus.mjs", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const LEASE_FILE = "openmausbot-server.lease";
const SNAPSHOTS = ["/api/bots?messages=50", "/api/bots?messages=0", "/api/bots?messages=200&tail=20", "/api/bots?messages=200&tail=50", "/api/bots?messages=100&tail=40"];
const tasksOf = (snapshot) => snapshot.bots.flatMap((bot) => bot.tasks);
const COVERAGE = {
  profiles: (snapshot) => {
    assert.deepEqual(new Set(snapshot.bots.map((bot) => bot.approvalMode)), new Set(["ask", "edits", "auto", "full", "custom"]));
    assert.ok(tasksOf(snapshot).some((task) => task.approvalMode === "custom" && task.alwaysAllow.length));
    assert.ok(tasksOf(snapshot).some((task) => !task.followsBotModel));
    assert.ok(snapshot.bots.some((bot) => bot.mascotMaterial === "fluffy" && bot.avatarZoom === 1.5));
  },
  apps: (snapshot) => {
    assert.ok(snapshot.bots.some((bot) => bot.hidden === true));
    assert.ok(snapshot.bots.some((bot) => bot.connectorTools?.notion && bot.mcpServers?.length && bot.composio === true));
    assert.ok(snapshot.bots.some((bot) => bot.installedPackage && bot.projects?.length));
  },
  chiefs: (snapshot) => {
    assert.deepEqual(snapshot.sections, ["Sales", "Ops", "Research"]);
    assert.equal(snapshot.departmentMeta.members.Sales.length, 3);
    assert.ok(snapshot.departmentMeta.coordination.enabled && snapshot.departmentMeta.defaults.Ops);
    assert.ok(snapshot.groups.some((group) => group.chiefAbsent));
  },
  threads: (snapshot) => {
    const tasks = tasksOf(snapshot);
    assert.ok(tasks.some((task) => task.snoozedUntil === 0) && tasks.some((task) => task.snoozedUntil > Date.now()));
    assert.ok(tasks.some((task) => task.surfaceAuto) && tasks.some((task) => task.archivedAt) && tasks.some((task) => task.botApi));
    assert.ok(snapshot.bots.some((bot) => bot.unread && bot.hasMore));
  },
  rooms: (snapshot) => {
    assert.ok(snapshot.groups.some((group) => group.dm && group.tasks === undefined));
    assert.ok(snapshot.groups.some((group) => group.hasMore && group.tasks.some((task) => task.archivedAt)));
    assert.ok(snapshot.groups.some((group) => group.chiefAbsent) && snapshot.groups.some((group) => group.defaultResponder.kind === "auto"));
  },
  legacy: (snapshot) => {
    assert.ok(snapshot.sections.includes("Unlisted"));
    assert.ok(snapshot.bots.some((bot) => bot.alwaysAllow?.includes("provider-tool:mcp__a__b")));
    assert.ok(snapshot.bots.some((bot) => bot.approvalMode === "ask" && bot.chiefOfStaff && bot.hidden === false));
    assert.ok(snapshot.groups.every((group) => group.busyBotId === null));
  },
};
const SCENARIOS = ["profiles", "profiles:inline", "apps", "chiefs", "threads", "threads:inline", "rooms", "legacy"];
const WRITABLE = new Set(["profiles", "apps", "chiefs", "threads", "rooms"]);
const run = promisify(execFile);

async function get(url, path, headers) {
  const response = await fetch(url + path, { headers, signal: AbortSignal.timeout(5_000) });
  const payload = await response.text();
  return { status: response.status, body: payload ? JSON.parse(payload) : null };
}

async function send(url, method, path, body, headers) {
  const response = await fetch(url + path, {
    method, signal: AbortSignal.timeout(5_000), headers: { ...headers, origin: url, "content-type": "application/json" },
    ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
  });
  const payload = await response.text();
  let parsed = payload;
  try {
    parsed = payload ? JSON.parse(payload) : null;
  } catch {}
  return { status: response.status, body: parsed };
}

async function startRust(fixture, dir, owner) {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1" } });
  fixture.children.push(child);
  const stdout = createInterface({ input: child.stdout });
  fixture.readers.push(stdout);
  const [line] = await Promise.race([
    once(stdout, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust refused the workspace: ${code ?? signal}`)),
  ]);
  const url = line.split(" ").at(-1);
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  await waitFor(async () => (await get(url, "/api/auth/session", {
    origin: url, "sec-fetch-site": "same-origin", [ownerHeader]: owner,
  })).status === 200, 3_000);
  return { child, url };
}

// node --test runs each file in its own process with no worker id, so a probed port can be taken by another file
// before Node binds it; a fresh port is tried when Node exits before serving.
async function startNode(fixture, dir, owner, attempts = 3, pickPort = () => freePortBlock([0, 1])) {
  for (let attempt = 1; ; attempt++) {
    const port = await pickPort();
    const env = verificationServerEnvironment({
      OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
    }, dir, port);
    const source = upstreamPath(".");
    const child = spawn(process.execPath, verificationServerArgs(env, source), { cwd: source, env, stdio: ["ignore", "ignore", "inherit"] });
    fixture.children.push(child);
    const url = `http://127.0.0.1:${port}`;
    try {
      await waitFor(async () => {
        assert.equal(child.exitCode, null, "pinned Node exited before serving the workspace");
        return (await get(url, "/api/health").catch(() => null))?.body?.pid === child.pid;
      }, 20_000);
      return { child, url };
    } catch (error) {
      if (child.exitCode === null || attempt >= attempts) throw error;
    }
  }
}

const copyable = (source) => (path) => path !== join(source, LEASE_FILE) && path !== join(source, "tmp") && !path.endsWith(".sock");

async function digests(dir) {
  const out = {};
  for (const entry of await readdir(dir, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile() || entry.name === LEASE_FILE || entry.name.endsWith("-shm")) continue;
    const path = join(entry.parentPath, entry.name);
    out[path.slice(dir.length)] = createHash("sha256").update(await readFile(path)).digest("hex");
  }
  return out;
}

const EMPTY = createHash("sha256").digest("hex");
// Both servers save the model lists they read at startup.
function assertUnchanged(before, after, nodeAfter) {
  for (const name of new Set([...Object.keys(before), ...Object.keys(after)])) {
    const initializedWal = name.endsWith("-wal") && before[name] === undefined && after[name] === EMPTY;
    const startupCatalog = name.startsWith("/providers/engine-models/") && nodeAfter[name] !== undefined;
    assert.ok(initializedWal || startupCatalog || before[name] === after[name], `${name} changed while Rust only read it`);
  }
}

async function hello(url, cursor, headers) {
  const frames = [];
  for (const since of [cursor, "stale:0"]) {
    const stream = await openSse(`${url}/api/events?window=1&frames=thread&since=${encodeURIComponent(since)}`, headers);
    try {
      const { cursor: current, ...frame } = await stream.until((one) => one.kind === "hello", 5_000);
      assert.equal(current, cursor);
      frames.push(frame);
    } finally {
      stream.close();
    }
  }
  return frames;
}

function threadIds(snapshot) {
  return [
    ...snapshot.bots.flatMap((bot) => [bot.threadId, ...(bot.tasks ?? []).map((task) => task.threadId)]),
    ...snapshot.groups.flatMap((group) => [group.threadId, ...(group.tasks ?? []).map((task) => task.threadId)]),
  ];
}

async function generate(t, scenario) {
  const base = await mkdtemp(join(tmpdir(), "omb-projection-corpus-"));
  const seed = join(base, "seed");
  const fixture = { base, seed, streams: [], children: [], readers: [] };
  t.after(async () => {
    for (const stream of fixture.streams) stream.close();
    await Promise.all(fixture.children.map((child) => waitForExit(child, { signal: "SIGTERM" })));
    for (const reader of fixture.readers) reader.close();
    await removeTempDir(base);
  });
  await mkdir(seed);
  await run(process.execPath, [generator, seed, scenario], {
    env: { ...process.env, HOME: seed, OMB_DATA_DIR: seed, OMB_THREAD_ROWS: "off" }, timeout: 60_000,
  });
  await writeFile(join(seed, "environment-id"), randomUUID());
  return fixture;
}

async function compareCorpusWorkspace(scenario, fixture) {
  const { base, seed } = fixture;
  const rustDir = join(base, "rust");
  await cp(seed, rustDir, { recursive: true, filter: copyable(seed) });
  const owner = randomBytes(32).toString("base64url");
  const desktop = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  const nodeDir = join(base, "node");
  await cp(seed, nodeDir, { recursive: true, filter: copyable(seed) });
  const node = await startNode(fixture, nodeDir, owner);
  const before = await digests(rustDir);
  const rust = await startRust(fixture, rustDir, owner);

  let snapshot;
  for (const path of SNAPSHOTS) {
    const [ours, theirs] = await Promise.all([get(rust.url, path, desktop), get(node.url, path, desktop)]);
    assert.equal(ours.status, theirs.status, `${scenario} ${path}`);
    const { cursor: rustCursor, ...rustProjection } = ours.body;
    const { cursor: _nodeCursor, ...nodeProjection } = theirs.body;
    assert.deepEqual(rustProjection, nodeProjection, `${scenario} ${path}`);
    if (path === SNAPSHOTS[0]) {
      snapshot = rustProjection;
      const [ourHello, theirHello] = await Promise.all([
        hello(rust.url, rustCursor, desktop), hello(node.url, _nodeCursor, desktop),
      ]);
      assert.deepEqual(ourHello, theirHello, `${scenario} hello`);
    }
  }
  for (const thread of threadIds(snapshot)) {
    const path = `/api/threads/${thread}/messages`;
    const [ours, theirs] = await Promise.all([get(rust.url, path, desktop), get(node.url, path, desktop)]);
    assert.deepEqual(ours, theirs, `${scenario} ${path}`);
  }
  await waitForExit(rust.child, { signal: "SIGTERM" });
  assert.equal(rust.child.exitCode, 0);
  assertUnchanged(before, await digests(rustDir), await digests(nodeDir));
  return snapshot;
}

async function views(url, headers) {
  const out = {};
  for (const path of [...SNAPSHOTS, "/api/notifications"]) {
    const { status, body } = await get(url, path, headers);
    const { cursor: _cursor, ...rest } = body;
    out[path] = { status, body: rest };
  }
  return out;
}

function writeScript(snapshot, notifications) {
  const script = [];
  const post = (path, body) => script.push(["POST", path, body]);
  const patch = (bot, thread, body) => script.push(["PATCH", `/api/bots/${bot}/tasks/${thread}`, body]);
  for (const [index, bot] of snapshot.bots.entries()) {
    const read = `/api/bots/${bot.id}/read`;
    for (const task of bot.tasks) {
      if (task.heldUnread) post(read, { threadId: task.threadId, reason: "seen" });
      if (task.heldUnread || task.unread) post(read, { threadId: task.threadId });
    }
    post(read, {});
    const main = bot.mainThreadId ?? bot.threadId;
    const other = bot.tasks.find((task) => task.threadId !== main) ?? bot.tasks[0];
    patch(bot.id, main, { archivedAt: 1_700_000_000_123 });
    patch(bot.id, other.threadId, { title: `\uFEFF  Renamed ${index}  ` });
    patch(bot.id, other.threadId, { pinned: true });
    patch(bot.id, other.threadId, { unread: true });
    patch(bot.id, other.threadId, { snoozedUntil: 0 });
    patch(bot.id, other.threadId, { snoozedUntil: null, link: "https://example.com/pull/1" });
    const pin = bot.messages.at(-1)?.id;
    if (pin) patch(bot.id, bot.threadId, { pinnedMessageId: pin });
    patch(bot.id, main, { archivedAt: null, pinned: false });
    if (pin) patch(bot.id, bot.threadId, { pinnedMessageId: null });
  }
  const [first] = notifications;
  if (first) {
    post(`/api/notifications/${first.id}/read`, {});
    post(`/api/notifications/${first.id}/read`, {});
  }
  post("/api/notifications/missing-note/read", {});
  post("/api/notifications/read-all", {});
  post("/api/notifications/clear?before=1700000000005", {});
  post("/api/notifications/clear", {});
  return script;
}

const frameShape = ({ seq: _seq, cursor: _cursor, ...frame }) => frame;

async function compareCorpusWrites(scenario, fixture) {
  const { base, seed } = fixture;
  const owner = randomBytes(32).toString("base64url");
  const desktop = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  const nodeDir = join(base, "node-writes"), rustDir = join(base, "rust-writes");
  await cp(seed, nodeDir, { recursive: true, filter: copyable(seed) });
  await cp(seed, rustDir, { recursive: true, filter: copyable(seed) });
  const [node, rust] = await Promise.all([startNode(fixture, nodeDir, owner), startRust(fixture, rustDir, owner)]);
  const before = await views(node.url, desktop);
  const opened = await Promise.allSettled(["", "?frames=thread"].flatMap((query) => [node, rust].map(
    (server) => openSse(`${server.url}/api/events${query}`, desktop))));
  for (const connection of opened) {
    if (connection.status === "fulfilled") fixture.streams.push(connection.value);
  }
  const streams = opened.map((connection) => {
    if (connection.status === "rejected") throw connection.reason;
    return connection.value;
  });
  await Promise.all(streams.map((stream) => stream.until((frame) => frame.kind === "hello")));

  const script = writeScript(before[SNAPSHOTS[0]].body, before["/api/notifications"].body.notifications);
  for (const [method, path, body] of script) {
    const expected = await send(node.url, method, path, body, desktop);
    const actual = await send(rust.url, method, path, body, desktop);
    assert.deepEqual(actual, expected, `${scenario} ${method} ${path} ${JSON.stringify(body)}`);
  }
  const [bot] = before[SNAPSHOTS[0]].body.bots;
  const marker = `${scenario} writes done`;
  for (const server of [node, rust]) {
    assert.equal((await send(server.url, "PATCH", `/api/bots/${bot.id}/tasks/${bot.threadId}`, { title: marker }, desktop)).status, 200);
  }
  const settled = (frame) => frame.kind === "bot" && frame.bot?.tasks?.some((task) => task.title === marker);
  await Promise.all(streams.map((stream) => stream.until(settled, 10_000)));
  const frames = streams.map((stream) => stream.frames.filter((frame) => !["hello", "ping"].includes(frame.kind)).map(frameShape));
  assert.deepEqual(frames[1], frames[0], `${scenario} whole bot frames`);
  assert.deepEqual(frames[3], frames[2], `${scenario} thread frames`);

  const after = await views(node.url, desktop);
  assert.deepEqual(await views(rust.url, desktop), after, `${scenario} after writes`);
  assert.notDeepEqual(after, before);
  streams.forEach((stream) => stream.close());
  await waitForExit(rust.child, { signal: "SIGTERM" });
  assert.equal(rust.child.exitCode, 0);
  const reopened = await startNode(fixture, rustDir, owner);
  assert.deepEqual(await views(reopened.url, desktop), after, `${scenario} Node reopening the Rust-written workspace`);
  return script.length;
}

for (const scenario of SCENARIOS) {
  test(`the default backend projects the ${scenario} corpus workspace as pinned Node does`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const generated = await generate(t, scenario);
    COVERAGE[scenario.split(":")[0]](await compareCorpusWorkspace(scenario, generated));
    if (WRITABLE.has(scenario)) assert.ok(await compareCorpusWrites(scenario, generated) > 10);
  });
}

test("pinned Node moves to a fresh port when another process took its first one", {
  skip: process.platform === "win32", timeout: 60_000,
}, async (t) => {
  const base = await mkdtemp(join(tmpdir(), "omb-projection-port-"));
  const fixture = { children: [] };
  const taken = createServer();
  await new Promise((resolve) => taken.listen(0, "127.0.0.1", resolve));
  t.after(async () => {
    await Promise.all(fixture.children.map((child) => waitForExit(child, { signal: "SIGTERM" })));
    taken.close();
    await removeTempDir(base);
  });
  let picks = 0;
  let fresh;
  const pickPort = async () => (++picks === 1 ? taken.address().port : (fresh ??= await freePortBlock([0, 1])));
  const node = await startNode(fixture, base, randomBytes(32).toString("base64url"), 3, pickPort);
  assert.equal(fixture.children.length, 2);
  assert.equal(new URL(node.url).port, String(fresh));
});
