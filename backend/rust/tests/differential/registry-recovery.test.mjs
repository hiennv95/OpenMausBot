import assert from "node:assert/strict";
import { execFile, spawn, spawnSync } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { once } from "node:events";
import { cp, mkdir, mkdtemp, readFile, readdir, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { after, before, test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { importUpstream, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { freePortBlock } from "../../../../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../../../../scripts/control-omb.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const [{ readGenerationFile }, { hashFileText }] = await Promise.all([
  importUpstream("server/registry-generation.ts"),
  importUpstream("server/registry-flipped-io.ts"),
]);

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const crashChild = fileURLToPath(new URL("../fixtures/registry-crash.mjs", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const LEASE_FILE = "openmausbot-server.lease";
const SNAPSHOTS = ["/api/bots?messages=50", "/api/bots?messages=0"];
const run = promisify(execFile);
const childEnv = (dir) => ({ HOME: dir, OMB_DATA_DIR: dir, OMB_THREAD_ROWS: "off", PATH: process.env.PATH });
const copyable = (source) => (path) => path !== join(source, LEASE_FILE) && path !== join(source, "tmp") && !path.endsWith(".sock");

async function get(url, path, headers) {
  const response = await fetch(url + path, { headers, signal: AbortSignal.timeout(5_000) });
  const payload = await response.text();
  return { status: response.status, body: payload ? JSON.parse(payload) : null };
}

async function startRust(fixture, dir, owner) {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "pipe"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1" } });
  fixture.children.push(child);
  let stderr = "";
  child.stderr.on("data", (chunk) => { stderr += chunk; });
  const stdout = createInterface({ input: child.stdout });
  fixture.readers.push(stdout);
  const [line] = await Promise.race([
    once(stdout, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust refused the workspace (${code ?? signal}): ${stderr.trim()}`)),
  ]);
  const url = line.split(" ").at(-1);
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  await waitFor(async () => (await get(url, "/api/auth/session", {
    origin: url, "sec-fetch-site": "same-origin", [ownerHeader]: owner,
  })).status === 200, 3_000);
  return { child, url };
}

async function startNode(fixture, dir, owner) {
  const port = await freePortBlock([0, 1]);
  const env = verificationServerEnvironment({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
  }, dir, port);
  const source = upstreamPath(".");
  const child = spawn(process.execPath, verificationServerArgs(env, source), { cwd: source, env, stdio: ["ignore", "ignore", "pipe"] });
  fixture.children.push(child);
  let stderr = "";
  child.stderr.on("data", (chunk) => { stderr += chunk; });
  const url = `http://127.0.0.1:${port}`;
  await waitFor(async () => {
    assert.equal(child.exitCode, null, `pinned Node exited before serving the workspace: ${stderr.trim()}`);
    return (await get(url, "/api/health").catch(() => null))?.body?.pid === child.pid;
  }, 20_000);
  return { child, url, stderr: () => stderr };
}

function metaOf(dir, key) {
  const db = new DatabaseSync(join(dir, "registry.db"), { readOnly: true });
  try {
    return db.prepare("SELECT value FROM registry_meta WHERE key = ?").get(key)?.value;
  } finally {
    db.close();
  }
}

function threadIds(snapshot) {
  return [
    ...snapshot.bots.flatMap((bot) => [bot.threadId, ...(bot.tasks ?? []).map((task) => task.threadId)]),
    ...snapshot.groups.flatMap((group) => [group.threadId, ...(group.tasks ?? []).map((task) => task.threadId)]),
  ];
}

async function views(url, headers) {
  const out = {};
  for (const path of SNAPSHOTS) {
    const { status, body } = await get(url, path, headers);
    const { cursor: _cursor, ...rest } = body;
    out[path] = { status, body: rest };
  }
  for (const thread of [...new Set(threadIds(out[SNAPSHOTS[0]].body))]) {
    const path = `/api/threads/${thread}/messages`;
    out[path] = await get(url, path, headers);
  }
  return out;
}

const fixture = { base: "", seeds: {}, children: [], readers: [] };

before(async () => {
  fixture.base = await mkdtemp(join(tmpdir(), "omb-registry-recovery-"));
  for (const mode of ["seed", "seed-inline"]) {
    const dir = join(fixture.base, mode);
    await mkdir(dir);
    await run(process.execPath, [crashChild, dir, mode], { env: { ...process.env, ...childEnv(dir) }, timeout: 60_000 });
    await writeFile(join(dir, "environment-id"), randomUUID());
    fixture.seeds[mode] = dir;
  }
});

async function cleanup() {
  await Promise.all(fixture.children.splice(0).map((child) => waitForExit(child, { signal: "SIGTERM" })));
  for (const reader of fixture.readers.splice(0)) reader.close();
}

function crash(dir, mode) {
  const result = spawnSync(process.execPath, [crashChild, dir, mode], {
    encoding: "utf8", timeout: 60_000, env: { ...process.env, ...childEnv(dir) },
  });
  assert.equal(result.signal, "SIGKILL", `${mode} was not killed: ${result.stdout}${result.stderr}`);
}

async function copyOf(source, name) {
  const dir = join(fixture.base, name);
  await cp(source, dir, { recursive: true, filter: copyable(source) });
  return dir;
}

async function compareAfterRecovery(t, crashed, label) {
  t.after(cleanup);
  const owner = randomBytes(32).toString("base64url");
  const desktop = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  const nodeDir = await copyOf(crashed, `${label}-node`);
  const rustDir = await copyOf(crashed, `${label}-rust`);
  const node = await startNode(fixture, nodeDir, owner);
  const expected = await views(node.url, desktop);
  const rust = await startRust(fixture, rustDir, owner);
  assert.deepEqual(await views(rust.url, desktop), expected, `${label}: Rust serves what Node serves after its own recovery`);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  assert.equal(rust.child.exitCode, 0);
  return { owner, desktop, nodeDir, rustDir, expected };
}

async function nodeReopens(rustDir, owner, desktop, expected, label) {
  const reopened = await startNode(fixture, rustDir, owner);
  assert.deepEqual(await views(reopened.url, desktop), expected, `${label}: pinned Node reopens the folder Rust settled`);
  assert.doesNotMatch(reopened.stderr(), /a save that was cut off|startup failed/);
}

const botNames = (snapshot) => snapshot.bots.map((bot) => bot.name).sort();

const UNDO_STATES = [
  ["record-before-rename", "undone", (snapshot) => assert.deepEqual(botNames(snapshot), ["Nova", "Sol"])],
  ["record-after-rename", "accepted", (snapshot) => assert.deepEqual(botNames(snapshot), ["Renamed in the crashed save", "Sol"])],
  ["task-before-rename", "undone", (snapshot) => assert.ok(!snapshot.bots.some((bot) => (bot.tasks ?? []).some((task) => task.title === "Made in the crashed save")))],
  ["delete-bot-before-rename", "undone", (snapshot) => assert.deepEqual(botNames(snapshot), ["Nova", "Sol"])],
  ["delete-room-before-rename", "undone", (snapshot) => assert.ok(snapshot.groups.some((group) => group.name === "Crash room"))],
  ["between-two-renames", "undone", (snapshot) => {
    assert.deepEqual(botNames(snapshot), ["Nova", "Sol"]);
    assert.ok(snapshot.groups.some((group) => group.name === "Crash room"));
  }],
];

for (const [mode, outcome, check] of UNDO_STATES) {
  test(`a format-3 save pinned Node was killed in (${mode}) is ${outcome} by Rust as Node does`, {
    skip: process.platform === "win32", timeout: 180_000,
  }, async (t) => {
    const crashed = await copyOf(fixture.seeds.seed, mode);
    crash(crashed, mode);
    const undo = JSON.parse(metaOf(crashed, "undo"));
    const renamed = undo.files.map((entry) => {
      try {
        return hashFileText(readFileSync(join(crashed, `${entry.file}.json`), "utf8")) === entry.pendingHash;
      } catch {
        return false;
      }
    });
    assert.equal(renamed.every(Boolean), outcome === "accepted", `${mode} left ${JSON.stringify(renamed)} renamed`);
    if (mode === "between-two-renames") assert.deepEqual(renamed, [true, false]);

    const { owner, desktop, rustDir, nodeDir, expected } = await compareAfterRecovery(t, crashed, mode);
    check(expected[SNAPSHOTS[0]].body);
    assert.equal(metaOf(rustDir, "undo"), undefined);
    for (const key of ["generation", "history.bots", "history.groups"]) {
      assert.equal(metaOf(rustDir, key), metaOf(nodeDir, key), `${mode}: ${key}`);
    }
    const marker = readGenerationFile(rustDir);
    assert.deepEqual(marker, { database: metaOf(rustDir, "database_id"), generation: Number(metaOf(rustDir, "generation")) });
    await nodeReopens(rustDir, owner, desktop, expected, mode);
  });
}

test("a format-3 commit pinned Node was killed after, with no record to settle, starts in both", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const crashed = await copyOf(fixture.seeds.seed, "after-row-commit");
  crash(crashed, "after-row-commit");
  assert.equal(metaOf(crashed, "undo"), undefined);
  const { owner, desktop, rustDir, expected } = await compareAfterRecovery(t, crashed, "after-row-commit");
  assert.ok(expected[SNAPSHOTS[0]].body.bots.some((bot) => (bot.tasks ?? []).some((task) => task.title === "Retitled just before the crash")));
  await nodeReopens(rustDir, owner, desktop, expected, "after-row-commit");
});

test("a flipped folder whose marker says 2 is stamped 3 and settled by Rust as Node does", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const crashed = await copyOf(fixture.seeds.seed, "marker-2");
  crash(crashed, "record-before-rename");
  assert.ok(metaOf(crashed, "undo"));
  await writeFile(join(crashed, "data-format.json"), `${JSON.stringify({ format: 2, writtenBy: "fixture", writtenAt: new Date(0).toISOString() }, null, 2)}\n`);
  const { owner, desktop, rustDir, nodeDir, expected } = await compareAfterRecovery(t, crashed, "marker-2");
  for (const dir of [nodeDir, rustDir]) assert.equal(JSON.parse(await readFile(join(dir, "data-format.json"), "utf8")).format, 3);
  assert.equal(metaOf(rustDir, "undo"), undefined);
  await nodeReopens(rustDir, owner, desktop, expected, "marker-2");
});

test("a format-2 JSON save killed before its rename leaves a temp file both servers start past", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const crashed = await copyOf(fixture.seeds["seed-inline"], "inline-temp");
  const text = await readFile(join(crashed, "bots.json"), "utf8");
  await writeFile(join(crashed, `bots.json.${process.pid}.${randomUUID()}.tmp`), text.replace("Nova", "Unsaved").slice(0, -7), { mode: 0o600 });
  const { owner, desktop, rustDir, expected } = await compareAfterRecovery(t, crashed, "inline-temp");
  assert.deepEqual(botNames(expected[SNAPSHOTS[0]].body), ["Nova", "Sol"]);
  await nodeReopens(rustDir, owner, desktop, expected, "inline-temp");
});

test("Rust reopens a settled folder a second time and changes nothing", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const crashed = await copyOf(fixture.seeds.seed, "reopen-twice");
  crash(crashed, "between-two-renames");
  const { owner, desktop, rustDir, expected } = await compareAfterRecovery(t, crashed, "reopen-twice");
  const settled = ["generation", "history.bots", "history.groups", "database_id"].map((key) => metaOf(rustDir, key));
  const again = await startRust(fixture, rustDir, owner);
  const second = await views(again.url, desktop);
  assert.deepEqual(second, expected, "the second Rust start serves the same folder");
  for (const [path, page] of Object.entries(second).filter(([path]) => path.startsWith("/api/threads/"))) {
    const ids = page.body.messages.map((row) => row.id);
    assert.equal(new Set(ids).size, ids.length, `${path} stores no message twice`);
    assert.ok(ids.length > 0, `${path} kept its messages`);
  }
  assert.deepEqual(botNames(second[SNAPSHOTS[0]].body), ["Nova", "Sol"]);
  await waitForExit(again.child, { signal: "SIGTERM" });
  assert.deepEqual(["generation", "history.bots", "history.groups", "database_id"].map((key) => metaOf(rustDir, key)), settled);
  await nodeReopens(rustDir, owner, desktop, expected, "reopen-twice");
});

const REFUSED = [
  ["a Node undo record of an unknown shape", "record-before-rename", (undo) => ({ ...undo, moved: [] })],
  ["a Node undo record naming one roster file twice", "between-two-renames", (undo) => ({ ...undo, files: [undo.files[0], undo.files[0]] })],
  ["a Node undo record whose saved text is not a roster", "between-two-renames", (undo) => ({
    ...undo, files: [{ ...undo.files[0], previousText: "{" }, ...undo.files.slice(1)],
  })],
];

for (const [name, mode, tamper] of REFUSED) {
  test(`${name} keeps Rust refusing and the folder as it was`, {
    skip: process.platform === "win32", timeout: 120_000,
  }, async (t) => {
    t.after(cleanup);
    const crashed = await copyOf(fixture.seeds.seed, `refused-${mode}-${REFUSED.findIndex(([label]) => label === name)}`);
    crash(crashed, mode);
    const db = new DatabaseSync(join(crashed, "registry.db"));
    const undo = JSON.parse(db.prepare("SELECT value FROM registry_meta WHERE key = 'undo'").get().value);
    db.prepare("UPDATE registry_meta SET value = ? WHERE key = 'undo'").run(JSON.stringify(tamper(undo)));
    db.close();
    const undoBefore = metaOf(crashed, "undo");
    const content = async () => Promise.all((await readdir(crashed))
      .filter((file) => file !== LEASE_FILE && !file.startsWith(`${LEASE_FILE}.reap-`) && !/\.db-(wal|shm)$/.test(file) && file !== "tmp")
      .sort()
      .map(async (file) => [file, file.endsWith(".json") ? await readFile(join(crashed, file), "utf8") : null]));
    const before = await content();
    const child = spawn(binary, [], { stdio: ["pipe", "pipe", "pipe"], env: { OMB_DATA_DIR: crashed, OMB_DESKTOP_PARENT: "1" } });
    fixture.children.push(child);
    let stderr = "";
    child.stderr.on("data", (chunk) => { stderr += chunk; });
    child.stdin.end();
    const [code] = await once(child, "exit");
    assert.notEqual(code, 0);
    assert.match(stderr, /pending registry recovery/);
    assert.equal(metaOf(crashed, "undo"), undoBefore);
    assert.deepEqual(await content(), before);
  });
}

after(async () => {
  await cleanup();
  if (fixture.base) await removeTempDir(fixture.base);
});
