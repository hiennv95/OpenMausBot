import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { cp, mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";
import { importUpstream, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { freePortBlock } from "../../../../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../../../../scripts/control-omb.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const { scanFileTexts, foldIdentity } = await importUpstream("server/bots-text.ts");

const contractBinary = process.env.OMB_RUST_CONTRACT_BIN ?? fileURLToPath(new URL("../../target/contract-fixture/release/omb-backend", import.meta.url));
const dispatchBinary = process.env.OMB_RUST_DISPATCH_BIN ?? contractBinary;
const ownerHeader = "x-openmausbot-desktop-owner";
const LEASE_FILE = "openmausbot-server.lease";
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
/** The only values masked before the byte comparison: wall-clock times, which no two runs share. */
const TIME_KEYS = ["at", "createdAt", "updatedAt", "askedAt", "lastThreadOrderAt", "writtenAt"];
const TIMES = new RegExp(`"(${TIME_KEYS.join("|")})":( ?)(?:\\d+(?:\\.\\d+)?|"\\d{4}-\\d\\d-\\d\\dT[0-9:.]+Z")`, "g");

/** The file's bytes with its workspace path, wall-clock times and fresh ids masked; ids keep their order of first
 * appearance, so two runs that mint different ids for the same records still compare equal. */
function masked(text, dir) {
  const ids = new Map();
  return text
    .replaceAll(dir, "<dir>")
    .replace(TIMES, (_, key, space) => `"${key}":${space}"<time>"`)
    .replace(UUID, (id) => {
      if (!ids.has(id)) ids.set(id, `<id${ids.size}>`);
      return ids.get(id);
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

async function call(server, method, path, body) {
  const response = await fetch(server.url + path, {
    method, signal: AbortSignal.timeout(5_000),
    headers: { [ownerHeader]: server.owner, origin: server.url, "content-type": "application/json" },
    ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
  });
  const text = await response.text();
  let parsed = text;
  try {
    parsed = text ? JSON.parse(text) : null;
  } catch {}
  return { status: response.status, body: parsed };
}

async function startRust(children, dir, owner, env) {
  const child = spawn(dispatchBinary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1", OMB_CLAUDE_DISPATCH: "1", ...env } });
  children.push(child);
  const stdout = createInterface({ input: child.stdout });
  child.once("close", () => stdout.close());
  const [line] = await Promise.race([
    once(stdout, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  const url = line.split(" ").at(-1);
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  await waitFor(async () => (await call({ url, owner }, "GET", "/api/auth/session")).status === 200, 3_000);
  return { child, url, owner };
}

async function startNode(children, dir, owner, rowsMode) {
  const port = await freePortBlock([0, 1]);
  const env = verificationServerEnvironment({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
  }, dir, port);
  if (rowsMode) env.OMB_THREAD_ROWS = rowsMode;
  const source = upstreamPath(".");
  const child = spawn(process.execPath, verificationServerArgs(env, source), { cwd: source, env, stdio: ["ignore", "ignore", "inherit"] });
  children.push(child);
  const url = `http://127.0.0.1:${port}`;
  await waitFor(async () => {
    assert.equal(child.exitCode, null, "pinned Node exited before serving the workspace");
    return (await call({ url, owner }, "GET", "/api/health").catch(() => null))?.body?.pid === child.pid;
  }, 20_000);
  return { child, url, owner };
}

const stop = (server) => waitForExit(server.child, { signal: "SIGTERM", graceMs: 10_000 });

async function claudeWorkspace(root) {
  const dir = join(root, "workspace");
  await mkdir(join(dir, "tmp"), { recursive: true });
  const cli = join(root, "claude");
  const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    "export FAKE_CLAUDE_STREAM_CADENCE=8:1 FAKE_CLAUDE_TOOL_CALLS='[]'",
    `export FAKE_CLAUDE_REPLIES=${quote(JSON.stringify(["Persisted reply."]))}`,
    `exec ${executable} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(dir, "config.json"), JSON.stringify({
    features: { smartSetupChoices: false },
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
  return dir;
}

async function turn(server, bot, thread, text) {
  const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: server.owner, "sec-fetch-site": "same-origin" });
  try {
    await stream.until((frame) => frame.kind === "hello");
    const sent = await call(server, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text, sendId: randomUUID() });
    assert.equal(sent.status, 202, JSON.stringify(sent.body));
    await stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 20_000)
      .catch(async (error) => {
        const rows = (await call(server, "GET", `/api/threads/${thread}/messages`)).body?.messages ?? [];
        error.message += `; rows: ${JSON.stringify(rows.slice(-3).map((row) => [row.role, row.kind, row.tool?.name, row.text?.slice(0, 80)]))}`;
        throw error;
      });
  } finally {
    stream.close();
  }
}

/** One format 2 workspace made by pinned Node: its bot has a model, a second conversation with a finished turn, and
 * the first conversation selected again. */
async function nodeWorkspace(t) {
  const { root, children } = await fixture(t, "omb-bytes-seed-");
  const dir = await claudeWorkspace(root);
  const node = await startNode(children, dir, randomBytes(32).toString("base64url"));
  const main = (await call(node, "GET", "/api/bots")).body.bots[0];
  const set = await call(node, "PATCH", `/api/bots/${main.id}/model`, { instanceId: "claude", model: "claude-opus-5" });
  assert.equal(set.status, 200, JSON.stringify(set.body));
  const created = await call(node, "POST", `/api/bots/${main.id}/tasks`, {});
  assert.equal(created.status, 201, JSON.stringify(created.body));
  const second = created.body.bot.threadId;
  await turn(node, main.id, second, "Second one.");
  const back = await call(node, "POST", `/api/bots/${main.id}/tasks/${main.threadId}?messages=0`);
  assert.equal(back.status, 200, JSON.stringify(back.body));
  await waitFor(async () => { try { await assertShadowMirror(dir); return true; } catch { return false; } }, 15_000);
  await stop(node);
  assert.equal(JSON.parse(await readFile(join(dir, "data-format.json"), "utf8")).format, 2);
  return { root, dir, ids: { bot: main.id, main: main.threadId, second } };
}

async function assertShadowMirror(dir) {
  const text = await readFile(join(dir, "bots.json"), "utf8");
  const scan = scanFileTexts(text);
  let next;
  do { next = scan.next(); } while (!next.done);
  const owners = next.value;
  const db = new DatabaseSync(join(dir, "registry.db"), { readOnly: true });
  try {
    assert.equal(db.prepare("PRAGMA user_version").get().user_version, 2);
    assert.equal(db.prepare("SELECT value FROM registry_meta WHERE key = 'identity.bots'").get().value, foldIdentity(owners), "mirror identity matches bots.json before Node can repair it");
    assert.equal(db.prepare("SELECT count(*) AS n FROM threads WHERE owner_kind = 'bot'").get().n, owners.reduce((sum, owner) => sum + (owner.tasks?.length ?? 0), 0), "mirror has no extra bot rows");
    for (const owner of owners) {
      const rows = db.prepare("SELECT thread_id, record FROM threads WHERE owner_kind = 'bot' AND owner_id = ? ORDER BY seq").all(owner.id);
      assert.deepEqual(rows.map(({ thread_id, record }) => ({ id: thread_id, record })), (owner.tasks ?? []).map((record, index) => ({ id: owner.ids[index], record })), "mirror rows and order match the saved file");
    }
    return db.prepare("SELECT thread_id, owner_kind, owner_id, seq, record FROM threads ORDER BY owner_kind,owner_id,seq").all().map((row) => ({ ...row, record: JSON.parse(row.record) }));
  } finally { db.close(); }
}

/** Runs `operate` on a copy of the seed under each backend and answers each copy's `bots.json`, masked. */
async function bothSides(t, seed, operate) {
  const result = {};
  for (const side of ["node", "rust"]) {
    const { root, children } = await fixture(t, `omb-bytes-${side}-`);
    const dir = join(root, "workspace");
    await cp(seed.dir, dir, { recursive: true, filter: (path) => path !== join(seed.dir, LEASE_FILE) && !path.endsWith(".sock") });
    const config = await readFile(join(dir, "config.json"), "utf8");
    await writeFile(join(dir, "config.json"), config.replaceAll(seed.root, root));
    await cp(join(seed.root, "claude"), join(root, "claude"));
    const owner = randomBytes(32).toString("base64url");
    const server = side === "node" ? await startNode(children, dir, owner)
      : await startRust(children, dir, owner, { HOME: root, PATH: process.env.PATH });
    const done = await operate(server, seed.ids).catch((error) => {
      error.message = `${side}: ${error.message}`;
      throw error;
    });
    if (side === "node") await waitFor(async () => { try { await assertShadowMirror(dir); return true; } catch { return false; } }, 15_000);
    await stop(server);
    const mirror = masked(JSON.stringify(await assertShadowMirror(dir)), dir);
    const savedBots = masked(await readFile(join(dir, "bots.json"), "utf8"), dir);
    if (side === "rust") {
      const restarted = await startRust(children, dir, owner, { HOME: root, PATH: process.env.PATH });
      await stop(restarted);
      assert.equal(masked(await readFile(join(dir, "bots.json"), "utf8"), dir), savedBots, "Rust restart preserves the file");
      assert.equal(masked(JSON.stringify(await assertShadowMirror(dir)), dir), mirror, "Rust restart preserves the mirror");
    }
    const reopened = await startNode(children, dir, owner);
    await waitFor(async () => { try { await assertShadowMirror(dir); return true; } catch { return false; } }, 15_000);
    await stop(reopened);
    assert.equal(masked(JSON.stringify(await assertShadowMirror(dir)), dir), mirror, "Node reopens without a mirror repair");
    result[side] = { done, mirror, bots: savedBots };
  }
  return result;
}

const sameBytes = (result) => {
  assert.deepEqual(result.rust.done, result.node.done);
  assert.equal(result.rust.bots, result.node.bots);
  assert.equal(result.rust.mirror, result.node.mirror);
};

test("bots.json after a format 2 send is byte-identical to pinned Node's", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const seed = await nodeWorkspace(t);
  sameBytes(await bothSides(t, seed, async (server, { bot, main }) => {
    await turn(server, bot, main, "Persist this.");
    return "sent";
  }));
});

test("bots.json after marking a conversation read on format 2 is byte-identical to pinned Node's", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const seed = await nodeWorkspace(t);
  sameBytes(await bothSides(t, seed, async (server, { bot, second }) =>
    (await call(server, "POST", `/api/bots/${bot}/read`, { threadId: second })).status));
});

test("bots.json after renaming and pinning a conversation on format 2 is byte-identical to pinned Node's", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const seed = await nodeWorkspace(t);
  sameBytes(await bothSides(t, seed, async (server, { bot, second }) =>
    (await call(server, "PATCH", `/api/bots/${bot}/tasks/${second}`, { title: "Renamed", pinned: true })).status));
});

test("bots.json after switching conversations on format 2 is byte-identical to pinned Node's", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const seed = await nodeWorkspace(t);
  sameBytes(await bothSides(t, seed, async (server, { bot, main, second }) => [
    (await call(server, "POST", `/api/bots/${bot}/tasks/${second}?messages=0`)).status,
    (await call(server, "POST", `/api/bots/${bot}/tasks/${main}?messages=0`)).status,
    (await call(server, "POST", `/api/bots/${bot}/tasks/${second}?messages=0`)).status,
  ]));
});

/** The first-boot files each backend writes in an empty data directory, masked. */
async function firstBoot(t, side, engine) {
  const { root, children } = await fixture(t, `omb-bytes-fresh-${side}-`);
  const dir = engine ? await claudeWorkspace(root) : join(root, "workspace");
  await mkdir(join(dir, "tmp"), { recursive: true });
  const owner = randomBytes(32).toString("base64url");
  if (side === "rust") await writeFile(join(dir, "environment-id"), randomUUID() + "\n");
  const server = side === "node" ? await startNode(children, dir, owner)
    : await startRust(children, dir, owner, { HOME: root, PATH: dirname(process.execPath) });
  await waitFor(async () => {
    const { status, body } = await call(server, "GET", "/api/bots");
    return status === 200 && body.bots?.length > 0;
  }, 5_000);
  await stop(server);
  const files = {};
  for (const name of ["bots.json", "default-bot.json", "data-format.json"]) files[name] = masked(await readFile(join(dir, name), "utf8"), dir);
  return files;
}

for (const [name, engine] of [["no engine", false], ["a ready Claude", true]]) {
  test(`first-boot files with ${name} are byte-identical to pinned Node's`, { timeout: 240_000 }, async (t) => {
    const node = await firstBoot(t, "node", engine);
    const rust = await firstBoot(t, "rust", engine);
    for (const file of Object.keys(node)) assert.equal(rust[file], node[file], file);
  });
}


test("format 2 writes leave an existing shadow mirror alone when rows are off like pinned Node", { skip: process.platform === "win32", timeout: 180_000 }, async (t) => {
  const seed = await nodeWorkspace(t);
  const outcomes = [];
  for (const side of ["node", "rust"]) {
    const { root, children } = await fixture(t, `omb-shadow-off-${side}-`);
    const dir = join(root, "workspace");
    await cp(seed.dir, dir, { recursive: true, filter: (path) => path !== join(seed.dir, LEASE_FILE) && !path.endsWith(".sock") });
    const config = await readFile(join(dir, "config.json"), "utf8");
    await writeFile(join(dir, "config.json"), config.replaceAll(seed.root, root));
    await cp(join(seed.root, "claude"), join(root, "claude"));
    const rows = () => {
      const db = new DatabaseSync(join(dir, "registry.db"), { readOnly: true });
      try { return { rows: db.prepare("SELECT * FROM threads ORDER BY thread_id").all(), meta: db.prepare("SELECT * FROM registry_meta ORDER BY key").all() }; }
      finally { db.close(); }
    };
    const before = rows();
    const owner = randomBytes(32).toString("base64url");
    const server = side === "node" ? await startNode(children, dir, owner, "off")
      : await startRust(children, dir, owner, { HOME: root, PATH: process.env.PATH, OMB_THREAD_ROWS: "off" });
    const result = await call(server, "PATCH", `/api/bots/${seed.ids.bot}/tasks/${seed.ids.second}`, { title: "Rows disabled" });
    assert.equal(result.status, 200);
    await stop(server);
    assert.deepEqual(rows(), before, `${side} leaves the disabled shadow mirror unchanged`);
    const bots = JSON.parse(await readFile(join(dir, "bots.json"), "utf8"));
    outcomes.push(bots[0].tasks.find((task) => task.threadId === seed.ids.second).title);
  }
  assert.deepEqual(outcomes, ["Rows disabled", "Rows disabled"]);
});
