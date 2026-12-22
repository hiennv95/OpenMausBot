import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { promisify } from "node:util";
import { copyVerificationWorkspace, importUpstream, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { http, json } from "../../../../companion/test/e2e/rig.ts";
import { pairReferencePhone } from "../../../../verification/fixtures/mobile-direct.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";

const binary = process.env.OMB_RUST_TASK_CREATE_BIN;
const run = promisify(execFile);
const tokenHeader = "x-openmausbot-desktop-owner";
const rollback = upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs");
const patchModule = `
  import { acquireDataDirLease } from ${JSON.stringify(upstreamPath("server/data-dir-lease.ts"))};
  import { closeMessageDb } from ${JSON.stringify(upstreamPath("server/message-db.ts"))};
  import { closeThreadRows } from ${JSON.stringify(upstreamPath("server/registry-dual.ts"))};
  import { flushLaterSaves } from ${JSON.stringify(upstreamPath("server/save-batch.ts"))};
  import { Store } from ${JSON.stringify(upstreamPath("server/store.ts"))};
  const [bot, options] = process.argv.slice(1);
  const { newThreadModel, modelSelection, project } = JSON.parse(options);
  const lease = acquireDataDirLease(process.env.OMB_DATA_DIR);
  const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
  if (modelSelection) store.patchBot(bot, { modelSelection });
  if (newThreadModel) store.patchBot(bot, { newThreadModel });
  const made = project ? store.createProject(bot, project) : null;
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  lease.release();
  console.log(JSON.stringify({ project: made?.id ?? null }));
`;
const snapshotPath = "/api/bots?messages=200&tail=20";

async function seed(root, format, options) {
  const env = { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH };
  const last = ({ stdout }) => JSON.parse(stdout.trim().split("\n").at(-1));
  const base = last(await run(process.execPath, [rollback, root, format === 2 ? "seed-task-defaults-inline" : "seed-task-defaults", randomUUID()], { env, timeout: 30_000 }));
  const patched = last(await run(process.execPath, ["--input-type=module", "--eval", patchModule, base.bot, JSON.stringify(options)], { env, timeout: 30_000 }));
  return { ...base, ...patched };
}

async function call(base, method, path, body, token) {
  const headers = { origin: base, [tokenHeader]: token, ...(body === undefined ? {} : { "content-type": "application/json" }) };
  const response = await fetch(base + path, {
    method, headers, signal: AbortSignal.timeout(10_000),
    body: body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body),
  });
  const text = await response.text();
  return { status: response.status, body: text ? JSON.parse(text) : null };
}

async function startRust(root, owner, env = {}, companionToken) {
  const child = spawn(binary, [], {
    env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: root, HOME: root, PATH: "/usr/bin:/bin", OMB_CLAUDE_DISPATCH: "0", ...env },
    stdio: ["pipe", "pipe", "inherit"],
  });
  const lines = createInterface({ input: child.stdout });
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner, companionToken }) + "\n");
  const [line] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  return { child, lines, url: line.split(" ").at(-1) };
}

const strip = (value, ids) => {
  if (Array.isArray(value)) return value.map((item) => strip(item, ids));
  if (typeof value === "string") return ids.has(value) ? "<created thread>" : value;
  if (value === null || typeof value !== "object") return value;
  const made = ids.has(value.threadId);
  return Object.fromEntries(Object.entries(value).map(([key, entry]) =>
    [key, made && ["createdAt", "updatedAt"].includes(key) ? 0 : strip(entry, ids)]));
};

function stored(dir, format, bot, thread) {
  if (format === 2) {
    return JSON.parse(require_(join(dir, "bots.json"))).find(({ id }) => id === bot).tasks.find((task) => task.threadId === thread);
  }
  const db = new DatabaseSync(join(dir, "registry.db"), { readOnly: true });
  try {
    const row = db.prepare("SELECT record FROM threads WHERE thread_id = ? AND deleted_at IS NULL").get(thread);
    return row && JSON.parse(row.record);
  } finally { db.close(); }
}
import { readFileSync } from "node:fs";
const require_ = (path) => readFileSync(path, "utf8");

const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";

async function wrapper(dir, name, env = {}) {
  const path = join(dir, name);
  await writeFile(path, [
    "#!/bin/sh",
    ...Object.entries(env).map(([key, value]) => `export ${key}=${quote(value)}`),
    `exec ${[process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ")} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  return path;
}

const claudeAt = (cli, extra = {}) => ({ driver: "claudeAgent", config: { cli }, ...extra });

// One Node and one Rust on the same seeded workspace; every case runs on both and the two must agree.
async function rig(t, { format, options = {}, instances, env = {}, phone = false }) {
  const root = await mkdtemp(join(tmpdir(), "omb-task-select-"));
  const tools = await mkdtemp(join(tmpdir(), "omb-task-select-cli-"));
  t.after(() => removeTempDir(tools));
  const wrap = async (name, vars, extra) => claudeAt(await wrapper(tools, name, vars), extra);
  const base = instances ? await instances(wrap, tools) : { claude: await wrap("claude") };
  const owner = randomBytes(32).toString("base64url");
  const live = {};
  t.after(async () => {
    await waitForExit(live.rust?.child, { signal: "SIGTERM" });
    live.rust?.lines.close();
    await removeTempDir(root);
  });
  const seeded = await seed(root, format, options);
  await writeFile(join(root, "environment-id"), randomUUID());
  const companionToken = phone ? randomBytes(32).toString("base64url") : undefined;
  if (phone) {
    await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs"), "seed-local"], {
      env: { HOME: root, OMB_COMPANION_DIR: join(root, "companion") }, timeout: 10_000,
    });
  }
  const startNode = async (source) => {
    const started = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
      ...(phone ? { OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken } : {}) },
      undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, dir) => {
        copyVerificationWorkspace(source, dir);
        config.instances = base;
      });
    t.after(() => started.close());
    return started;
  };
  const node = await startNode(root);
  await writeFile(join(root, "config.json"), JSON.stringify({ features: { smartSetupChoices: false }, instances: base }));
  live.rust = await startRust(root, owner, phone ? { ...env, OMB_COMPANION_DIR: join(root, "companion") } : env, companionToken);
  const sides = [{ url: node.info.url, dir: node.info.dataDir }, { url: live.rust.url, dir: root }];
  const path = `/api/bots/${seeded.bot}/tasks`;
  await Promise.all(sides.map((side) => call(side.url, "GET", "/api/instances?fresh=1", undefined, owner)));
  const both = async (method, route, body, token = owner) => {
    const [theirs, ours] = await Promise.all(sides.map((side) => call(side.url, method, route, body, token)));
    return { theirs, ours };
  };
  const made = new Set();
  const created = (reply) => [reply.body?.task?.threadId].filter(Boolean);
  const same = async (label, body, { token } = {}) => {
    const { theirs, ours } = await both("POST", path, body, token);
    const prestart = body?.prepare === true && body.select === false && body.cwd === undefined && body.approvalMode === undefined;
    if (prestart && !(theirs.status === 200 && theirs.body.prepared === null)) {
      assert.deepEqual(ours, { status: 200, body: { prepared: null } }, `${label}: Node prepares ahead, Rust never does`);
      return { theirs, ours };
    }
    for (const id of [...created(theirs), ...created(ours)]) made.add(id);
    const ids = made;
    const only = (reply) => reply.body?.bot ? { ...reply, body: { ...reply.body, bot: { ...reply.body.bot,
      tasks: reply.body.bot.tasks.filter(({ threadId }) => ids.has(threadId)) } } } : reply;
    assert.deepEqual(strip(only(ours), ids), strip(only(theirs), ids), label);
    const [a, b] = [theirs, ours].map((reply) => reply.body?.task?.threadId);
    if (a && b) {
      const records = sides.map((side, index) => stored(side.dir, format, seeded.bot, [a, b][index]));
      assert.deepEqual(strip(records[1], new Set([b])), strip(records[0], new Set([a])), `${label}: saved task`);
    }
    return { theirs, ours };
  };
  const restart = async () => {
    await waitForExit(live.rust.child, { signal: "SIGTERM" });
    live.rust.lines.close();
    live.rust = await startRust(root, owner, phone ? { ...env, OMB_COMPANION_DIR: join(root, "companion") } : env, companionToken);
    sides[1].url = live.rust.url;
  };
  const reopen = async () => {
    await waitForExit(live.rust.child, { signal: "SIGTERM" });
    live.rust.lines.close();
    const reopened = await startNode(root);
    return { url: reopened.info.url, dir: reopened.info.dataDir };
  };
  const phones = phone ? await Promise.all([pairNode(t, sides[0], companionToken), pairRust(t, owner, sides[1])]) : [];
  return { seeded, same, both, sides, path, owner, root, live, format, node, phones, made, restart, reopen };
}

async function pairNode(t, side, companionToken) {
  const { credentialHash, keyId, psk } = await importUpstream("companion/src/e2e/credentials.ts");
  void credentialHash; void keyId; void psk;
  const phone = await pairReferencePhone(t, side.url, companionToken);
  return connected(t, phone);
}

async function pairRust(t, owner, side) {
  const [{ credentialHash, keyId, psk }, { parseDescriptor }, { TRANSPORT_DIRECT }, { dial }] = await Promise.all([
    importUpstream("companion/src/e2e/credentials.ts"), importUpstream("companion/src/e2e/descriptor.ts"),
    importUpstream("companion/src/e2e/noise.ts"), importUpstream("companion/src/e2e/phone.ts"),
  ]);
  const invitation = await call(side.url, "POST", "/api/companion/pairing", undefined, owner);
  assert.equal(invitation.status, 201);
  const remoteStatic = parseDescriptor(invitation.body.e2e.descriptor).transportKey;
  const connect = (token) => dial({
    url: side.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
    remoteStatic, psk: psk(credentialHash(token), keyId(remoteStatic)), app: "OpenMausBot",
  });
  const pairing = await connect(invitation.body.token);
  let token;
  try {
    const paired = await http(pairing, "POST", "/api/pair", {
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ credential: invitation.body.token, deviceName: "Task fixture phone" }),
    });
    assert.equal(paired.status, 201);
    token = json(paired).token;
  } finally { pairing.shutdown(); }
  return connected(t, { token, connect });
}

async function connected(t, phone) {
  const session = await phone.connect(phone.token);
  t.after(() => session.shutdown());
  return async (method, path, body) => {
    const reply = await http(session, method, path, {
      token: phone.token, headers: { "content-type": "application/json" },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
    return { status: reply.status, body: json(reply) };
  };
}

const skip = process.platform === "win32" || !binary;
const send = () => ({ sendId: randomUUID() });

for (const format of [2, 3]) {
  test(`saved new-thread model on format ${format} matches pinned Node`, { skip, timeout: 120_000 }, async (t) => {
    const gone = { instanceId: "gone", model: "gone-model" };
    const r = await rig(t, { format, options: { newThreadModel: { instanceId: "claude", model: "claude-opus-5" } } });
    await t.test("explicit select false and ask", () => r.same("explicit", { select: false, approvalMode: "ask", ...send() }));
    await t.test("implicit", () => r.same("implicit", { ...send() }));
    const removed = await rig(t, { format, options: { newThreadModel: gone }, instances: async (wrap) => ({ claude: await wrap("claude") }) });
    await t.test("pick on a provider that was removed, explicit", () => removed.same("removed explicit", { select: false, approvalMode: "ask", ...send() }));
    await t.test("pick on a provider that was removed, implicit", () => removed.same("removed implicit", send()));
    const others = {
      "signed out": [(wrap) => wrap("signed-out", { FAKE_CLAUDE_AUTH: "out" })],
      "disabled": [(wrap) => wrap("disabled", {}, { enabled: false })],
      "without its CLI": [(_wrap, tools) => claudeAt(join(tools, "missing"))],
    };
    for (const [name, [make]] of Object.entries(others)) {
      const picked = await rig(t, { format, options: { newThreadModel: { instanceId: "other", model: "claude-opus-5" } },
        instances: async (wrap, tools) => ({ claude: await wrap("claude"), other: await make(wrap, tools) }) });
      await t.test(`pick on an engine ${name}, explicit`, () => picked.same(name, { select: false, approvalMode: "ask", ...send() }));
      await t.test(`pick on an engine ${name}, implicit`, () => picked.same(name, send()));
    }
    const botGone = await rig(t, { format, options: { modelSelection: gone }, instances: async (wrap) => ({ replacement: await wrap("replacement") }) });
    await t.test("bot model on a removed provider", () => botGone.same("bot gone", send()));
  });

  test(`working folder and project on format ${format} match pinned Node`, { skip, timeout: 120_000 }, async (t) => {
    const r = await rig(t, { format, options: { project: "Fixture project" } });
    const work = await mkdtemp(join(tmpdir(), "omb-task-select-work-"));
    t.after(() => removeTempDir(work));
    const dir = join(work, "a-folder");
    await mkdir(dir);
    await writeFile(join(work, "a-file"), "x");
    const project = (await r.both("GET", snapshotPath)).theirs.body.bots[0].projects?.[0]?.id;
    const base = { select: false, approvalMode: "ask" };
    for (const [name, cwd] of [["folder", dir], ["missing", join(work, "nope")], ["file", join(work, "a-file")], ["relative", "a/b"],
      ["empty", ""], ["blank", "  "], ["null", null], ["number", 5], ["trailing slash", dir + "/"], ["dot segments", dir + "/../a-folder"]]) {
      await t.test(`cwd ${name}`, () => r.same(name, { ...base, cwd, ...send() }));
    }
    await t.test("cwd with the default approval", () => r.same("cwd implicit", { cwd: dir, ...send() }));
    for (const [name, projectId] of [["known", project], ["unknown", "nope"], ["number", 3], ["null", null]]) {
      await t.test(`projectId ${name}`, () => r.same(name, { ...base, projectId, ...send() }));
    }
    await t.test("project and folder", () => r.same("both", { ...base, projectId: project, cwd: dir, ...send() }));
  });

  test(`prepared tasks and body variants on format ${format} match pinned Node`, { skip, timeout: 120_000 }, async (t) => {
    const r = await rig(t, { format });
    const ask = { select: false, approvalMode: "ask" };
    const cases = {
      "prepare": { prepare: true, select: false, ...send() },
      "prepare with no id": { prepare: true, select: false },
      "prepare selecting": { prepare: true, select: true, ...send() },
      "prepare with cwd": { prepare: true, select: false, cwd: "/tmp", ...send() },
      "prepare false": { prepare: false, select: false, ...send() },
      "quiet": { ...ask, quiet: true, ...send() },
      "quiet false": { ...ask, quiet: false, ...send() },
      "full": { select: false, approvalMode: "full", ...send() },
      "bogus approval": { select: false, approvalMode: "bogus", ...send() },
      "title": { ...ask, title: "  Named  ", ...send() },
      "long title": { ...ask, title: "t".repeat(200), ...send() },
      "number title": { ...ask, title: 7, ...send() },
      "unknown key": { ...ask, bogus: 1, ...send() },
      "array body": [],
      "null body": "null",
      "string body": '"x"',
    };
    for (const [name, body] of Object.entries(cases)) await t.test(name, () => r.same(name, body));
    await t.test("unknown bot", async () => {
      const { theirs, ours } = await r.both("POST", "/api/bots/nobody/tasks", { ...ask, ...send() });
      assert.deepEqual(ours, theirs);
    });
  });
}

for (const format of [2, 3]) {
  test(`a paired phone and the owner create tasks like pinned Node on format ${format}`, { skip, timeout: 120_000 }, async (t) => {
    const r = await rig(t, { format, phone: true });
    const [nodePhone, rustPhone] = r.phones;
    const phoneBoth = async (body) => {
      const [theirs, ours] = await Promise.all([nodePhone, rustPhone].map((callPhone, index) =>
        callPhone("POST", r.path, body).catch((error) => ({ status: 0, body: String(error) , index }))));
      return { theirs, ours };
    };
    const keyless = (reply) => JSON.parse(JSON.stringify(reply, (key, value) => key === "creationKey" ? undefined : value));
    const compare = (label, { theirs, ours }) => {
      for (const reply of [theirs, ours]) if (reply.body?.task) r.made.add(reply.body.task.threadId);
      assert.deepEqual(strip(keyless(ours), r.made), strip(keyless(theirs), r.made), label);
    };
    const keys = (reply) => reply.body.task.creationKey;
    const sendId = randomUUID();
    const body = { select: false, approvalMode: "ask", sendId };
    const first = await phoneBoth(body);
    compare("phone create", first);
    const retry = await phoneBoth({ ...body, title: "Ignored" });
    compare("phone retry", retry);
    for (const side of ["theirs", "ours"]) {
      assert.equal(retry[side].status, 200);
      assert.equal(keys(retry[side]), keys(first[side]));
    }
    const owner = await r.both("POST", r.path, body);
    compare("owner with the same id", owner);
    for (const side of ["theirs", "ours"]) {
      assert.equal(owner[side].status, 201);
      assert.notEqual(keys(owner[side]), keys(first[side]));
      assert.notEqual(owner[side].body.task.threadId, first[side].body.task.threadId);
    }
    compare("phone folder", await phoneBoth({ ...body, sendId: randomUUID(), cwd: tmpdir() }));
    compare("phone implicit", await phoneBoth({ sendId: randomUUID() }));
  });
}

for (const format of [2, 3]) {
  test(`created tasks survive a Rust restart and a Node reopen on format ${format}`, { skip, timeout: 180_000 }, async (t) => {
    const r = await rig(t, { format, options: { project: "Fixture project", newThreadModel: { instanceId: "claude", model: "claude-opus-5" } } });
    const work = await mkdtemp(join(tmpdir(), "omb-task-select-work-"));
    t.after(() => removeTempDir(work));
    const project = (await r.both("GET", snapshotPath)).theirs.body.bots[0].projects[0].id;
    const bodies = [
      { select: true, approvalMode: "ask", cwd: work, projectId: project, quiet: true, sendId: randomUUID() },
      { select: false, approvalMode: "ask", sendId: randomUUID() },
      { sendId: randomUUID(), title: "Picked model" },
    ];
    const replies = [];
    for (const body of bodies) replies.push((await r.same("create", body)).ours);
    const read = async (url) => (await call(url, "GET", snapshotPath, undefined, r.owner)).body.bots;
    const before = await read(r.sides[1].url);
    await r.restart();
    assert.deepEqual(await read(r.sides[1].url), before);
    for (const [index, body] of bodies.entries()) {
      const again = await call(r.sides[1].url, "POST", r.path, { ...body, title: "Ignored on retry" }, r.owner);
      assert.deepEqual(again, { status: 200, body: { bot: before[0], task: replies[index].body.task } }, "retry after restart");
    }
    const node = await r.reopen();
    const reopened = await read(node.url);
    assert.deepEqual(reopened[0].tasks.slice(0, 3), before[0].tasks.slice(0, 3));
    assert.equal(reopened[0].threadId, before[0].threadId);
    for (const [index, body] of bodies.entries()) {
      const again = await call(node.url, "POST", r.path, { ...body, title: "Ignored on retry" }, r.owner);
      assert.equal(again.status, 200);
      assert.deepEqual(again.body.task, replies[index].body.task);
    }
  });
}

test("a task the database refuses leaves nothing behind and can be created again", { skip, timeout: 120_000 }, async (t) => {
  const r = await rig(t, { format: 3, options: { project: "Fixture project" } });
  const work = await mkdtemp(join(tmpdir(), "omb-task-select-work-"));
  t.after(() => removeTempDir(work));
  const project = (await r.both("GET", snapshotPath)).theirs.body.bots[0].projects[0].id;
  for (const side of r.sides) {
    const db = new DatabaseSync(join(side.dir, "registry.db"));
    try {
      db.exec(`CREATE TRIGGER fixture_reject_task BEFORE INSERT ON threads
        WHEN json_extract(NEW.record, '$.title') = 'Rejected by SQLite'
        BEGIN SELECT RAISE(ABORT, 'fixture refuses this task'); END`);
    } finally { db.close(); }
  }
  await r.restart();
  const read = async (side) => (await call(side.url, "GET", snapshotPath, undefined, r.owner)).body.bots;
  const before = await Promise.all(r.sides.map(read));
  const body = { title: "Rejected by SQLite", select: true, approvalMode: "ask", cwd: work, projectId: project, quiet: true, sendId: randomUUID() };
  const { theirs, ours } = await r.both("POST", r.path, body);
  assert.equal(theirs.status, 500);
  assert.deepEqual(ours, theirs);
  assert.deepEqual(await Promise.all(r.sides.map(read)), before);
  const retried = await r.same("same id, new title", { ...body, title: "Accepted" });
  assert.equal(retried.theirs.status, 201);
  assert.equal(retried.ours.body.bot.threadId, retried.ours.body.task.threadId);
});
