import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { cp, mkdir, mkdtemp, readFile, readdir, writeFile } from "node:fs/promises";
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
const SNAPSHOTS = ["/api/bots?messages=50", "/api/bots?messages=0", "/api/bots?messages=200&tail=20"];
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
const run = promisify(execFile);

async function get(url, path, headers) {
  const response = await fetch(url + path, { headers, signal: AbortSignal.timeout(5_000) });
  const payload = await response.text();
  return { status: response.status, body: payload ? JSON.parse(payload) : null };
}

async function startRust(t, dir, owner) {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1" } });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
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

async function startNode(t, dir, owner) {
  const port = await freePortBlock([0, 1]);
  const env = verificationServerEnvironment({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
  }, dir, port);
  const source = upstreamPath(".");
  const child = spawn(process.execPath, verificationServerArgs(env, source), { cwd: source, env, stdio: ["ignore", "ignore", "inherit"] });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const url = `http://127.0.0.1:${port}`;
  await waitFor(async () => {
    assert.equal(child.exitCode, null, "pinned Node exited before serving the workspace");
    return (await get(url, "/api/health").catch(() => null))?.body?.pid === child.pid;
  }, 20_000);
  return { child, url };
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
function assertUnchanged(before, after) {
  for (const name of new Set([...Object.keys(before), ...Object.keys(after)])) {
    const initializedWal = name.endsWith("-wal") && before[name] === undefined && after[name] === EMPTY;
    assert.ok(initializedWal || before[name] === after[name], `${name} changed while Rust only read it`);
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

async function compareCorpusWorkspace(t, scenario) {
  const base = await mkdtemp(join(tmpdir(), "omb-projection-corpus-"));
  t.after(() => removeTempDir(base));
  const seed = join(base, "seed");
  await mkdir(seed);
  await run(process.execPath, [generator, seed, scenario], {
    env: { ...process.env, HOME: seed, OMB_DATA_DIR: seed, OMB_THREAD_ROWS: "off" }, timeout: 60_000,
  });
  await writeFile(join(seed, "environment-id"), randomUUID());
  const rustDir = join(base, "rust");
  await cp(seed, rustDir, { recursive: true, filter: copyable(seed) });
  const owner = randomBytes(32).toString("base64url");
  const desktop = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  const nodeDir = join(base, "node");
  await cp(seed, nodeDir, { recursive: true, filter: copyable(seed) });
  const node = await startNode(t, nodeDir, owner);
  const before = await digests(rustDir);
  const rust = await startRust(t, rustDir, owner);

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
  assertUnchanged(before, await digests(rustDir));
  return snapshot;
}

for (const scenario of SCENARIOS) {
  test(`the default backend projects the ${scenario} corpus workspace as pinned Node does`, {
    skip: process.platform === "win32", timeout: 120_000,
  }, async (t) => {
    COVERAGE[scenario.split(":")[0]](await compareCorpusWorkspace(t, scenario));
  });
}
