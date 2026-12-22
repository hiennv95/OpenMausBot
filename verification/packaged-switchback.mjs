import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { isDeepStrictEqual } from "node:util";
import { access, copyFile, cp, mkdir, mkdtemp, readdir, readFile, rm, stat, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { DatabaseSync } from "node:sqlite";
import { join, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { waitFor } from "../companion/test/e2e/wait.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../scripts/control-omb.ts";
import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";
import { freePortBlock } from "../server/testing/ports.ts";
import { upstreamPath } from "./upstream-source.mjs";

const binary = process.env.OMB_RUST_CONTRACT_BIN ?? fileURLToPath(
  new URL("../backend/rust/target/contract-fixture/release/omb-backend", import.meta.url),
);
const publishedArchive = process.env.OMB_PUBLISHED_NODE_ARCHIVE;

test(`${publishedArchive ? "Published Node 0.1.213" : "Pinned packaged Node"} can resume and write the workspace after Rust writes`, { timeout: 300_000 }, async (t) => {
  const source = upstreamPath(".");
  const scratch = await mkdtemp(join(tmpdir(), "omb-packaged-switchback-"));
  const data = join(scratch, "workspace");
  const bundle = join(scratch, "dist-server");
  let child;
  const stop = async () => {
    await waitForExit(child, { signal: "SIGTERM" });
    assert.equal(child.exitCode, 0);
    await assert.rejects(access(join(data, "openmausbot-server.lease")), { code: "ENOENT" });
  };
  t.after(async () => {
    await waitForExit(child, { signal: "SIGTERM" });
    await removeTempDir(scratch);
  });
  await mkdir(join(data, "tmp"), { recursive: true });
  if (publishedArchive) {
    const archive = resolve(publishedArchive);
    const digest = createHash("sha256").update(await readFile(archive)).digest("hex");
    assert.equal(digest, "717b354fa3b2889c54e6235779eb6f02da593f428ff32a70886b63d6425f3d9a");
    execFileSync("tar", ["-xf", archive, "-C", scratch, "--strip-components=1",
      "--exclude=package/dist-server/enterprise", "package/dist-server"]);
    t.diagnostic(`Published Node archive SHA-256 ${digest}`);
  } else {
    const build = { cwd: source, stdio: ["ignore", 2, 2], timeout: 180_000 };
    execFileSync("pnpm", ["--filter", ".", "install", "--frozen-lockfile", "--ignore-scripts"], build);
    execFileSync("pnpm", ["run", "build:server"], build);
    await cp(upstreamPath("dist-server"), bundle, { recursive: true });
  }
  await assert.rejects(access(join(bundle, "enterprise")), { code: "ENOENT" });
  const seed = JSON.parse(execFileSync(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), data, "seed-http", randomUUID(),
  ], { env: { HOME: data, OMB_DATA_DIR: data, OMB_THREAD_ROWS: "off" }, encoding: "utf8" }).trim().split("\n").at(-1));
  assert.equal(JSON.parse(await readFile(join(data, "data-format.json"), "utf8")).format, 3);
  await writeFile(join(data, "environment-id"), randomUUID());

  const token = randomBytes(32).toString("base64url");
  const entry = join(bundle, "index.js");
  const digest = createHash("sha256").update(await readFile(entry)).digest("hex");
  const launch = async (rust = false) => {
    const port = await freePortBlock([0, 1]);
    const env = verificationServerEnvironment({
      OMB_TEST_DESKTOP_OWNER_TOKEN: token, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
    }, data, port);
    const stdio = [rust ? "pipe" : "ignore", 2, 2];
    child = rust
      ? spawn(binary, [], { cwd: scratch, stdio, env: {
        OMB_DESKTOP_PARENT: "1", OMB_PORT: String(port), OMB_DATA_DIR: data, OMB_CONTRACT_TASK_WRITES: "1",
      } })
      : spawn(process.execPath, [...verificationServerArgs(env, source).slice(0, -1), entry], { cwd: scratch, stdio, env });
    if (rust) child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token }) + "\n");
    const base = `http://127.0.0.1:${port}`;
    await waitFor(async () => {
      assert.equal(child.exitCode, null, "server exited before readiness");
      const health = await fetch(base + "/api/health", { signal: AbortSignal.timeout(1_000) })
        .then((response) => response.json()).catch(() => null);
      return health?.app === "openmausbot" && health.pid === child.pid;
    }, 15_000);
    return base;
  };
  const request = async (base, path, body) => {
    const response = await fetch(base + path, {
      method: body ? "POST" : "GET",
      headers: { origin: base, "x-openmausbot-desktop-owner": token, "content-type": "application/json" },
      body: body && JSON.stringify(body),
      signal: AbortSignal.timeout(5_000),
    });
    return { status: response.status, body: await response.json() };
  };
  const post = (base, title, sendId) => request(base, `/api/bots/${seed.bot}/tasks`, {
    title, sendId, select: false, approvalMode: "ask",
  });
  const observe = async (base, tasks) => {
    const snapshot = await request(base, "/api/bots?messages=20&tail=20");
    assert.equal(snapshot.status, 200);
    const bot = snapshot.body.bots.find(({ id }) => id === seed.bot);
    assert.equal(bot.threadId, seed.active);
    assert.deepEqual(bot.messages.map(({ text }) => text), ["Persisted request", "Persisted reply"]);
    assert.deepEqual(bot.tasks.slice(0, tasks.length).map(({ threadId, title }) => ({ threadId, title })),
      tasks.map(({ threadId, title }) => ({ threadId, title })));
  };

  const before = await launch();
  const edition = await request(before, "/api/edition");
  assert.equal(edition.status, 200);
  assert.equal(edition.body.edition, "oss");
  const nodeWrite = await post(before, "Node before cutover", randomUUID());
  assert.equal(nodeWrite.status, 201);
  await stop();

  const rust = await launch(true);
  await observe(rust, [nodeWrite.body.task]);
  const receipt = randomUUID();
  const rustWrite = await post(rust, "Rust before switchback", receipt);
  assert.equal(rustWrite.status, 201);
  await stop();

  const reopened = await launch();
  await observe(reopened, [rustWrite.body.task, nodeWrite.body.task]);
  const retried = await post(reopened, "Ignored on retry", receipt);
  assert.equal(retried.status, 200);
  assert.deepEqual(retried.body.task, rustWrite.body.task);
  const resumed = await post(reopened, "Node after switchback", randomUUID());
  assert.equal(resumed.status, 201);
  await observe(reopened, [resumed.body.task, rustWrite.body.task, nodeWrite.body.task]);
  await stop();

  await observe(await launch(true), [resumed.body.task, rustWrite.body.task, nodeWrite.body.task]);
  await stop();
  assert.equal(createHash("sha256").update(await readFile(entry)).digest("hex"), digest);
  t.diagnostic(`Packaged Node server index.js SHA-256 ${digest}`);
});

const releaseBinary = process.env.OMB_RUST_RELEASE_BIN ?? fileURLToPath(
  new URL("../backend/rust/target/release/omb-backend", import.meta.url),
);
const SHA256_PUBLISHED = "717b354fa3b2889c54e6235779eb6f02da593f428ff32a70886b63d6425f3d9a";
const ownerHeader = "x-openmausbot-desktop-owner";
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
const sha = (bytes) => createHash("sha256").update(bytes).digest("hex");

/** Every file under `dir` with its mode, as the person's folder looks to `ls -l`. */
async function tree(dir, prefix = "") {
  const found = {};
  for (const entry of await readdir(join(dir, prefix), { withFileTypes: true })) {
    const path = prefix ? `${prefix}/${entry.name}` : entry.name;
    if (path === "tmp") continue;
    if (entry.isDirectory()) Object.assign(found, await tree(dir, path));
    else found[path] = (await stat(join(dir, path))).mode & 0o777;
  }
  return found;
}

/** The SQLite stores and JSON files of a stopped folder, read from copies so that reading changes nothing. */
async function disk(dir, scratch) {
  const copy = await mkdtemp(join(scratch, "copy-"));
  const rows = (db, sql) => db.prepare(sql).all().map((row) => ({ ...row }));
  const out = { tree: await tree(dir) };
  const json = async (name) => JSON.parse(await readFile(join(dir, name), "utf8"));
  out.marker = await json("data-format.json");
  out.bots = await json("bots.json");
  out.config = await json("config.json");
  out.sessions = (await json("sessions.json")).sessions.map(({ tokenHash, ...rest }) => ({ ...rest, tokenHash: sha(tokenHash) }));
  out.configBytes = sha(await readFile(join(dir, "config.json")));
  out.notes = {};
  for (const path of Object.keys(out.tree)) {
    if (/^workspaces\/[^/]+\/note\.md$/.test(path)) out.notes[path] = sha(await readFile(join(dir, path)));
  }
  for (const name of ["messages.db", "registry.db"]) {
    for (const suffix of ["", "-wal"]) await copyFile(join(dir, name + suffix), join(copy, name + suffix)).catch((error) => {
      if (error.code !== "ENOENT") throw error;
    });
  }
  const messages = new DatabaseSync(join(copy, "messages.db"));
  out.messages = rows(messages, "SELECT thread_id, id, at, role, kind, text, json FROM messages ORDER BY thread_id, at, id")
    .map((row) => ({ ...row, json: JSON.parse(row.json) }));
  for (const table of ["thread_state", "chat_followups", "command_receipts", "notification_log"]) {
    out[table] = rows(messages, `SELECT * FROM ${table} ORDER BY 1, 2`);
  }
  messages.close();
  try {
    const registry = new DatabaseSync(join(copy, "registry.db"));
    out.threads = rows(registry, "SELECT thread_id, owner_kind, owner_id, seq, record FROM threads ORDER BY thread_id")
      .map((row) => ({ ...row, record: JSON.parse(row.record) }));
    out.registryMeta = rows(registry, "SELECT key, value FROM registry_meta WHERE key IN ('layout')");
    registry.close();
  } catch {
    out.threads = null;
  }
  return out;
}

async function rollbackWorld(t, format) {
  const source = upstreamPath(".");
  const scratch = await mkdtemp(join(tmpdir(), `omb-rollback-${format}-`));
  const data = join(scratch, "workspace");
  const world = { format, scratch, data, children: [], sent: [], created: [] };
  t.after(async () => {
    await Promise.all(world.children.map((child) => waitForExit(child, { signal: "SIGKILL" })));
    await removeTempDir(scratch);
  });
  const archive = resolve(publishedArchive);
  assert.equal(sha(await readFile(archive)), SHA256_PUBLISHED);
  execFileSync("tar", ["-xf", archive, "-C", scratch, "--strip-components=1",
    "--exclude=package/dist-server/enterprise", "package/dist-server"]);
  await symlink(upstreamPath("node_modules"), join(scratch, "node_modules"));
  world.entry = join(scratch, "dist-server", "index.js");
  world.token = randomBytes(32).toString("base64url");
  await mkdir(join(data, "tmp"), { recursive: true });
  world.gate = join(scratch, "gate");
  world.launches = join(scratch, "launches.jsonl");
  world.engineEnv = join(scratch, "engine.env");
  const cli = join(scratch, "claude");
  await writeFile(cli, `#!/bin/sh\n. ${quote(world.engineEnv)}\nexec ${[process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ")} "$@"\n`, { mode: 0o700 });
  await writeFile(join(data, "config.json"), JSON.stringify({
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } }, threadTitles: { followUp: false },
  }), { mode: 0o600 });
  await writeFile(join(data, "environment-id"), randomUUID());
  world.engine = (mode) => writeFile(world.engineEnv, [
    "export FAKE_CLAUDE_TOOL_CALLS='[]'",
    `export FAKE_CLAUDE_LAUNCHES=${quote(world.launches)}`,
    `export FAKE_CLAUDE_REPLIES=${quote(JSON.stringify(Array.from({ length: 40 }, (_, i) => `Reply ${i + 1}`)))}`,
    `export FAKE_CLAUDE_REPLY_STATE=${quote(join(scratch, "reply-state"))}`,
    ...(mode === "ask" ? [`export FAKE_CLAUDE_PERMISSION_ASKS=${quote(JSON.stringify([{ tool_name: "Bash", input: { command: "echo rollback-approval" } }]))}`] : []),
    ...(mode === "slow" ? ["export FAKE_CLAUDE_MODE=slow", `export FAKE_CLAUDE_SLOW_FINISH_GATE=${quote(world.gate)}`] : []),
    "",
  ].join("\n"));
  await world.engine("happy");

  world.launch = async (side, dir = data) => {
    const port = await freePortBlock([0, 1]);
    const stdio = [side === "rust" ? "pipe" : "ignore", 2, 2];
    let child;
    if (side === "rust") {
      child = spawn(releaseBinary, [], { cwd: scratch, stdio, env: {
        OMB_DESKTOP_PARENT: "1", OMB_PORT: String(port), OMB_DATA_DIR: dir, OMB_CLAUDE_DISPATCH: "1",
        HOME: dir, PATH: "/usr/bin:/bin",
      } });
      child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: world.token }) + "\n");
    } else {
      const env = verificationServerEnvironment({
        OMB_TEST_DESKTOP_OWNER_TOKEN: world.token, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
      }, dir, port);
      child = spawn(process.execPath, [...verificationServerArgs(env, source).slice(0, -1), world.entry], { cwd: scratch, stdio, env });
    }
    world.children.push(child);
    const base = `http://127.0.0.1:${port}`;
    return { side, child, base, port, dir };
  };
  world.ready = async (server) => {
    await waitFor(async () => {
      assert.equal(server.child.exitCode, null, `${server.side} exited before readiness`);
      const health = await fetch(server.base + "/api/health", { signal: AbortSignal.timeout(1_000) })
        .then((response) => response.json()).catch(() => null);
      return health?.app === "openmausbot" && health.pid === server.child.pid;
    }, 30_000);
    return server;
  };
  world.start = async (side, dir) => world.ready(await world.launch(side, dir));
  world.stop = async (server) => {
    await waitForExit(server.child, { signal: "SIGTERM" });
    const exit = server.child.exitCode;
    await assert.rejects(access(join(server.dir, "openmausbot-server.lease")), { code: "ENOENT" });
    return exit;
  };
  world.call = async (server, method, path, body, headers = {}) => {
    const response = await fetch(server.base + path, {
      method, signal: AbortSignal.timeout(15_000),
      headers: { origin: server.base, [ownerHeader]: world.token, "content-type": "application/json", ...headers },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await response.text();
    return { status: response.status, body: text ? JSON.parse(text) : null };
  };
  return world;
}

/** Paths in `before` that `after` no longer has or has changed; keys named in `allowed` may change. */
function lost(before, after, allowed = new Set(), path = "") {
  if (before === null || typeof before !== "object") {
    return isDeepStrictEqual(before, after) ? [] : [`${path}: ${JSON.stringify(before)} -> ${JSON.stringify(after)}`];
  }
  if (after === null || typeof after !== "object") return [`${path}: ${JSON.stringify(before)} -> ${JSON.stringify(after)}`];
  if (Array.isArray(before) && before.length && before.every((item) => typeof item?.threadId === "string")) {
    const later = Object.fromEntries((Array.isArray(after) ? after : []).map((item) => [item.threadId, item]));
    return before.flatMap((item) => lost(item, later[item.threadId], allowed, `${path}[${item.threadId}]`));
  }
  if (Array.isArray(before)) {
    if (!Array.isArray(after) || after.length < before.length) return [`${path}: array ${before.length} -> ${after?.length}`];
    return before.flatMap((item, index) => lost(item, after[index], allowed, `${path}[${index}]`));
  }
  return Object.keys(before).flatMap((key) => {
    if (allowed.has(key)) return [];
    return key in after ? lost(before[key], after[key], allowed, `${path}.${key}`) : [`${path}.${key}: dropped`];
  });
}

const EPHEMERAL = /^(openmausbot-server\.lease|listen-url\.json|sessions\.json\.open|tmp\/|.*-(wal|shm)$|engine-runs\/|events\/|doctor-backups\/)/;
const CHANGES = new Set(["updatedAt", "lastThreadOrderAt", "unread", "lastSeenAt", "usage", "lastContextModel", "resumeCursors", "askedAt", "activity", "busy"]);
// Both backends rewrite the model catalogues with their own file mode.
const PERMITTED = [/^mode providers\/engine-models\/[^/]+\.json: /, /threadsIn\.generation: /];

/** What a person would lose between two stops: every line is a field or file that went, changed or was not expected. */
function compare(before, after, edits = []) {
  const problems = [];
  const note = (kind, list) => list.forEach((line) => problems.push(`${kind}${line}`));
  note("marker", lost(before.marker, after.marker));
  for (const [path, mode] of Object.entries(before.tree)) {
    if (EPHEMERAL.test(path)) continue;
    if (!(path in after.tree)) problems.push(`file gone: ${path}`);
    else if (after.tree[path] !== mode) problems.push(`mode ${path}: ${mode.toString(8)} -> ${after.tree[path].toString(8)}`);
  }
  note("config", lost(before.config, after.config));
  const byId = (rows, key) => Object.fromEntries(rows.map((row) => [key(row), row]));
  note("bots", lost(byId(before.bots, ({ id }) => id), byId(after.bots, ({ id }) => id), CHANGES));
  if (before.threads) {
    note("threads", lost(byId(before.threads, ({ thread_id }) => thread_id), byId(after.threads ?? [], ({ thread_id }) => thread_id), CHANGES));
  }
  const message = ({ thread_id, id }) => `${thread_id}/${id}`;
  note("messages", lost(byId(before.messages, message), byId(after.messages, message), new Set([...CHANGES, "search_text"])));
  const receipt = ({ kind, key }) => `${kind}/${key}`;
  note("receipts", lost(byId(before.command_receipts, receipt), byId(after.command_receipts, receipt)));
  const sends = new Set(after.messages.map(({ json }) => json.sendId).filter(Boolean));
  for (const row of before.chat_followups) {
    const kept = after.chat_followups.find(({ id }) => id === row.id);
    if (kept) note("followups", lost(row, kept));
    else if (!sends.has(row.send_id)) problems.push(`followups.${row.id}: neither queued nor sent`);
  }
  note("sessions", lost(byId(before.sessions, ({ id }) => id), byId(after.sessions, ({ id }) => id), CHANGES));
  note("note.md", lost(before.notes, after.notes));
  return problems.filter((line) => !PERMITTED.some((pattern) => pattern.test(line)) && !edits.some((pattern) => pattern.test(line)));
}

/** A row as the person sees it, with replies' counters and ids removed. */
const shape = (row) => [
  row.role, row.kind, row.text?.replace(/Reply \d+/, "Reply").replace(/^\[digest\].*/, "[digest]") ?? null,
  ...(row.card ? [{ answered: row.card.answered, dismissed: row.card.dismissed }] : []),
  ...(row.requestPending === undefined ? [] : [`pending=${row.requestPending}`]),
  ...(row.turnTerminal ? ["terminal"] : []),
];

/** The second server for the same folder starts, finds the first holding it, and leaves without touching it. */
async function refusesSecondHolder(w, side, holder) {
  const second = await w.launch(side);
  await Promise.race([
    once(second.child, "exit"),
    new Promise((_, reject) => setTimeout(() => reject(new Error(`${side} did not leave a folder held by ${holder.side}`)), 30_000)),
  ]);
  assert.notEqual(second.child.exitCode, 0, `${side} started on a folder ${holder.side} holds`);
  const health = await fetch(holder.base + "/api/health", { signal: AbortSignal.timeout(2_000) }).then((response) => response.json());
  assert.equal(health.pid, holder.child.pid);
}

/** Fields no release writes, standing in for a newer one's data, on a bot, a thread, a message and the settings. */
async function future(w) {
  const settings = JSON.parse(await readFile(join(w.data, "config.json"), "utf8"));
  await writeFile(join(w.data, "config.json"), JSON.stringify({ ...settings, futureSetting: { keep: true } }), { mode: 0o600 });
  const messages = new DatabaseSync(join(w.data, "messages.db"));
  messages.exec("UPDATE messages SET json = json_set(json, '$.futureRow', 'keep') WHERE role = 'user' AND text = 'edited question'");
  messages.close();
  if (w.format === 3) {
    const registry = new DatabaseSync(join(w.data, "registry.db"));
    registry.exec("UPDATE threads SET record = json_set(record, '$.futureThread', 'keep') WHERE json_extract(record, '$.title') IN ('Pinned plan', 'Needs approval')");
    registry.close();
    return;
  }
  const bots = JSON.parse(await readFile(join(w.data, "bots.json"), "utf8"));
  const mine = bots.find(({ name }) => name === "Rollback bot");
  mine.futureBot = "keep";
  for (const entry of mine.tasks.filter(({ title }) => ["Pinned plan", "Needs approval"].includes(title))) entry.futureThread = "keep";
  await writeFile(join(w.data, "bots.json"), JSON.stringify(bots), { mode: 0o600 });
}

/** Node 0.1.213 makes a bot with a settled branch, a pending approval and a turn cut by shutdown with one message queued. */
async function nodeWrites(w, { branches = true, approvalMode = "ask" } = {}) {
  const call = (server, ...args) => w.call(server, ...args);
  const node = await w.start("node");
  const bot = (await call(node, "POST", "/api/bots", { name: "Rollback bot" })).body.bot;
  const task = async (server, thread) => (await call(server, "GET", "/api/bots?messages=0")).body.bots
    .find(({ id }) => id === bot.id).tasks.find((entry) => entry.threadId === thread);
  const send = async (server, thread, text, extra = {}) => {
    const sendId = randomUUID();
    const response = await call(server, "POST", `/api/bots/${bot.id}/messages`, { threadId: thread, text, sendId, ...extra });
    assert.equal(response.status, 202, JSON.stringify(response));
    w.sent.push({ sendId, thread, text, body: response.body });
    return { sendId, ...response };
  };
  const messages = async (server, thread) => (await call(server, "GET", `/api/threads/${thread}/messages`)).body.messages;
  const digests = async (server, thread) => (await messages(server, thread)).filter((row) => row.kind === "digest").length;
  /** Runs `act`, then waits for the thread to settle one more turn. */
  const settled = async (server, thread, act) => {
    const before = await digests(server, thread);
    const result = await act();
    await waitFor(async () => (await digests(server, thread)) > before && (await task(server, thread)).busy !== true, 30_000);
    return result;
  };
  const idle = (server, thread) => waitFor(async () => (await task(server, thread)).busy !== true, 20_000);
  const create = async (server, title) => {
    const sendId = randomUUID();
    const response = await call(server, "POST", `/api/bots/${bot.id}/tasks`, { title, sendId, select: false });
    assert.equal(response.status, 201, JSON.stringify(response));
    w.created.push({ sendId, title, threadId: response.body.task.threadId });
    return response.body.task;
  };
  const made = { bot, node, task, send, idle, messages, call, create, settled };
  assert.equal((await call(node, "PATCH", `/api/bots/${bot.id}`, {
    approvalMode, modelSelection: { instanceId: "claude", model: "claude-opus-5" },
  })).status, 200);
  if (branches) {
    assert.equal((await call(node, "PUT", "/api/config", { rooms: { turnTimeoutMinutes: 7 } })).status, 200);
    const first = await settled(node, bot.threadId, () => send(node, bot.threadId, "first question"));
    const edit = await settled(node, bot.threadId, () => call(node, "POST", `/api/bots/${bot.id}/messages/${first.body.message.id}/edit`, {
      threadId: bot.threadId, text: "edited question", sendId: randomUUID(),
    }));
    assert.equal(edit.status, 202);
    made.edited = edit.body.message.id;
    assert.equal((await call(node, "PATCH", `/api/bots/${bot.id}/tasks/${bot.threadId}`, {
      title: "Pinned plan", pinned: true, pinnedMessageId: edit.body.message.id,
    })).status, 200);
    made.approval = await create(node, "Needs approval");
    await mkdir(join(w.data, "workspaces", bot.id), { recursive: true });
    await writeFile(join(w.data, "workspaces", bot.id, "note.md"), "my note\n");
    const offer = await call(node, "POST", "/api/auth/pairing", { scopes: ["client"] });
    const peer = { "x-forwarded-for": "192.0.2.42", "x-forwarded-proto": "https", "content-type": "application/json" };
    const paired = await fetch(node.base + "/api/auth/pair", {
      method: "POST", headers: peer, body: JSON.stringify({ code: offer.body.code, label: "Phone", cookie: false, attemptId: randomUUID() }),
    });
    assert.equal(paired.status, 200);
    const phone = { authorization: `Bearer ${(await paired.json()).token}`, ...peer };
    made.asPhone = async (server) => (await fetch(server.base + "/api/bots?messages=0", { headers: phone })).status;
    assert.equal(await made.asPhone(node), 200);
    await w.engine("ask");
    await send(node, made.approval.threadId, "needs a card");
    await waitFor(async () => (await messages(node, made.approval.threadId)).some((row) => row.card), 20_000);
  }
  made.slow = await create(node, "Cut by shutdown");
  await w.engine("slow");
  await send(node, made.slow.threadId, "slow turn");
  await waitFor(async () => (await task(node, made.slow.threadId)).busy === true, 20_000);
  const queued = await send(node, made.slow.threadId, "queued behind it", { followUp: "queue" });
  assert.equal(queued.body.queued, true, JSON.stringify(queued.body));
  return made;
}

for (const format of [2, 3]) {
  test(`Published Node 0.1.213 and the default Rust release hand format ${format} back and forth`, {
    skip: !publishedArchive, timeout: 280_000,
  }, async (t) => {
    const w = await rollbackWorld(t, format);
    const { bot, node, task, send, idle, messages, call, create, settled, approval, slow, asPhone, edited } = await nodeWrites(w);
    const main = bot.threadId;
    const rows = async (server, thread) => (await messages(server, thread)).map(shape);
    const launched = async () => (await readFile(w.launches, "utf8").catch(() => "")).trim().split("\n").filter(Boolean).length;
    const unchanged = async (server) => {
      const mine = (await call(server, "GET", "/api/bots?messages=0")).body.bots.find(({ id }) => id === bot.id);
      assert.deepEqual(mine.modelSelection, { instanceId: "claude", model: "claude-opus-5" });
      assert.equal(mine.approvalMode, "ask");
      const plan = mine.tasks.find((entry) => entry.threadId === main);
      assert.deepEqual([plan.title, plan.pinned, plan.pinnedMessageId], ["Pinned plan", true, edited]);
      assert.equal(await asPhone(server), 200, "the paired device still signs in");
    };
    const audit = (state) => {
      for (const path of Object.keys(state.tree).filter((name) => /^(sessions\.json|config\.json)$|^hook-tokens\//.test(name))) {
        assert.equal(state.tree[path], 0o600, `${path} is owner-only`);
      }
      assert.ok(state.sessions.length >= 1);
      if (format === 2) assert.ok(!Object.keys(state.tree).some((name) => name.startsWith("registry")), "format 2 keeps its threads in bots.json");
      else assert.deepEqual(state.registryMeta, [{ key: "layout", value: "rows" }]);
    };
    const patchTask = (server, thread, body) => call(server, "PATCH", `/api/bots/${bot.id}/tasks/${thread}`, body);
    const retries = async (server) => {
      for (const made of w.created) {
        const retry = await call(server, "POST", `/api/bots/${bot.id}/tasks`, { title: "Ignored on retry", sendId: made.sendId, select: false });
        assert.equal(retry.status, 200, `${server.side} created ${made.title} again`);
        assert.equal(retry.body.task.threadId, made.threadId);
      }
      for (const sent of w.sent) {
        const retry = await call(server, "POST", `/api/bots/${bot.id}/messages`, { threadId: sent.thread, text: sent.text, sendId: sent.sendId });
        assert.equal(retry.status, 202, `${server.side} refused to replay ${sent.text}`);
        if (sent.body.message) assert.equal(retry.body.message.id, sent.body.message.id, `${server.side} sent ${sent.text} again`);
        else assert.ok(retry.body.queued === true || retry.body.message?.sendId === sent.sendId, `${server.side} lost the receipt of ${sent.text}`);
      }
    };

    await refusesSecondHolder(w, "rust", node);
    assert.equal(await w.stop(node), 0);
    if (format === 3) {
      execFileSync(process.execPath, [upstreamPath("backend/rust/tests/fixtures/flip-folder.mjs"), w.data], {
        env: { HOME: w.data, OMB_DATA_DIR: w.data, PATH: process.env.PATH }, stdio: ["ignore", 2, 2],
      });
    }
    await future(w);
    const s0 = await disk(w.data, w.scratch);
    assert.equal(s0.marker.format, format);
    assert.equal(s0.chat_followups.length, 1, "the queued message waits in the store");
    assert.ok(s0.messages.some(({ json }) => json.card && !json.card.answered), "the approval card is unanswered");
    assert.ok(s0.command_receipts.length >= 2);
    await w.engine("happy");

    const control = join(w.scratch, "control");
    await cp(w.data, control, { recursive: true });
    const own = await w.start("node", control);
    await waitFor(async () => (await rows(own, slow.threadId)).length >= 5 && (await rows(own, approval.threadId)).length >= 5, 20_000);
    const nodeOwn = { approval: await rows(own, approval.threadId), slow: await rows(own, slow.threadId) };
    assert.equal(await w.stop(own), 0);

    const rust = await w.start("rust");
    await refusesSecondHolder(w, "node", rust);
    await unchanged(rust);
    await retries(rust);
    await waitFor(async () => (await rows(rust, slow.threadId)).length >= 4, 20_000);
    await idle(rust, slow.threadId);
    const [openedApproval, openedSlow] = [await rows(rust, approval.threadId), await rows(rust, slow.threadId)];
    assert.deepEqual(openedApproval, [
      ["user", "text", "needs a card", "pending=true"],
      ["bot", "options", null, { answered: "deny", dismissed: true }],
    ]);
    // Which of the two lands first depends on how fast the engine answers; either way one turn answers both.
    assert.deepEqual(openedSlow.filter((row) => !(row[0] === "bot" && row[1] === "text" && row.length === 3)), [
      ["user", "text", "slow turn", "pending=true"], ["user", "text", "queued behind it", "pending=false"],
      ["bot", "text", "Reply", "terminal"], ["bot", "digest", "[digest]"],
    ]);
    // Registry: "Node resumes a turn cut by a restart; Rust does not". Node settles the card, then answers it.
    assert.deepEqual(nodeOwn.approval, [
      ...openedApproval, ["bot", "activity", nodeOwn.approval[2][2]], ["bot", "text", "Reply", "terminal"], ["bot", "digest", "[digest]"],
    ]);
    assert.ok(nodeOwn.slow.some((row) => row[1] === "activity"), "Node notes the cut in the thread");
    assert.equal(nodeOwn.slow.filter((row) => row.includes("terminal")).length, 1);
    await create(rust, "Made by Rust");
    await settled(rust, main, () => send(rust, main, "rust question"));
    assert.equal((await patchTask(rust, approval.threadId, { title: "Approval renamed", pinned: true })).status, 200);
    await w.engine("slow");
    await rm(w.gate, { force: true });
    await send(rust, main, "rust cut turn");
    await waitFor(async () => (await task(rust, main)).busy === true, 20_000);
    await send(rust, main, "rust queued");
    assert.equal(await w.stop(rust), 0);
    await w.engine("happy");
    const s1 = await disk(w.data, w.scratch);
    assert.deepEqual(compare(s0, s1, [/^bots\..*\.tasks\[[^\]]+\]\.(title|pinned): /, /^threads\.[^.]+\.record\.(title|pinned): /]), []);

    const node2 = await w.start("node");
    await unchanged(node2);
    const afterRust = (await messages(node2, main)).map(shape);
    assert.deepEqual(afterRust.slice(-4), [
      ["user", "text", "rust cut turn", "pending=true"], ["user", "text", "rust queued"],
      ["bot", "activity", afterRust.at(-2)[2]], ["bot", "digest", "[digest]"],
    ]);
    await retries(node2);
    await settled(node2, main, () => send(node2, main, "node after switchback"));
    // Known open risk: Node's record of the cut stays open under Rust, so Node answers the slow turn a second time (the red test below).
    await waitFor(async () => (await rows(node2, approval.threadId)).length >= 5 && (await rows(node2, slow.threadId)).length >= 7, 30_000);
    await patchTask(node2, slow.threadId, { title: "Slow renamed" });
    assert.equal(await w.stop(node2), 0);
    const s2 = await disk(w.data, w.scratch);
    assert.deepEqual(compare(s1, s2, [
      /^bots\..*\.tasks\[[^\]]+\]\.title: /, /^threads\.[^.]+\.record\.title: /, /^messages\.[^.]+\/[^.]+\.json\.requestPending: /,
    ]), []);

    const rust2 = await w.start("rust");
    await unchanged(rust2);
    await retries(rust2);
    await settled(rust2, main, () => send(rust2, main, "rust again"));
    assert.equal(await w.stop(rust2), 0);
    const s3 = await disk(w.data, w.scratch);
    assert.deepEqual(compare(s2, s3), []);

    for (const state of [s0, s1, s2, s3]) audit(state);
    assert.equal(s1.configBytes, s0.configBytes, "Rust leaves the settings file as it found it");
    assert.equal(s3.configBytes, s2.configBytes);
    assert.deepEqual(s3.marker, s0.marker);
    assert.equal(s3.config.futureSetting.keep, true);
    assert.equal(s3.messages.find(({ text }) => text === "edited question").json.futureRow, "keep");
    const kept = format === 2
      ? s3.bots.find(({ name }) => name === "Rollback bot")
      : { futureBot: "keep", tasks: s3.threads.map(({ record }) => record) };
    assert.equal(kept.futureBot, "keep");
    assert.equal(kept.tasks.filter((entry) => entry.futureThread === "keep").length, 2);
    for (const { sendId } of w.sent) {
      assert.equal(s3.messages.filter(({ json }) => json.sendId === sendId).length, 1, `send ${sendId} stored once`);
    }
    t.diagnostic(`engine launches ${await launched()}`);
  });
}

for (const format of [2, 3]) {
  test(`Published Node 0.1.213 does not answer a request again after Rust finished it on format ${format}`, {
    skip: !publishedArchive, timeout: 120_000,
  }, async (t) => {
    const w = await rollbackWorld(t, format);
    const { node, slow, idle, messages } = await nodeWrites(w, { branches: false });
    assert.equal(await w.stop(node), 0);
    if (format === 3) {
      execFileSync(process.execPath, [upstreamPath("backend/rust/tests/fixtures/flip-folder.mjs"), w.data], {
        env: { HOME: w.data, OMB_DATA_DIR: w.data, PATH: process.env.PATH }, stdio: ["ignore", 2, 2],
      });
    }
    await w.engine("happy");
    const replies = async (server) => (await messages(server, slow.threadId)).filter((row) => row.role === "bot" && row.kind === "text").length;
    const rust = await w.start("rust");
    await waitFor(async () => (await replies(rust)) > 0, 20_000);
    await idle(rust, slow.threadId);
    assert.equal(await replies(rust), 1, "Rust answers the cut turn and its queued message once");
    assert.equal(await w.stop(rust), 0);
    const copy = await mkdtemp(join(w.scratch, "runtime-"));
    for (const suffix of ["", "-wal"]) await copyFile(join(w.data, "runtime.db" + suffix), join(copy, "runtime.db" + suffix)).catch(() => {});
    const runtime = new DatabaseSync(join(copy, "runtime.db"));
    t.diagnostic(`runtime.db assignments once Rust has answered: ${JSON.stringify(runtime.prepare("SELECT status, finished_at FROM assignments").all().map((row) => ({ ...row })))}`);
    runtime.close();
    const reopened = await w.start("node");
    const answeredAgain = await waitFor(async () => (await replies(reopened)) > 1, 10_000).then(() => true, () => false);
    assert.equal(answeredAgain, false, "Node ran the turn again from its own record of the cut");
  });
}

for (const format of [2, 3]) {
  test(`Rust cannot start a bot outside Ask, loses nothing it was sent, and Node answers it afterwards on format ${format}`, {
    skip: !publishedArchive, timeout: 120_000,
  }, async (t) => {
    const w = await rollbackWorld(t, format);
    const { bot, node, slow, messages, call } = await nodeWrites(w, { branches: false, approvalMode: "full" });
    assert.equal(await w.stop(node), 0);
    if (format === 3) {
      execFileSync(process.execPath, [upstreamPath("backend/rust/tests/fixtures/flip-folder.mjs"), w.data], {
        env: { HOME: w.data, OMB_DATA_DIR: w.data, PATH: process.env.PATH }, stdio: ["ignore", 2, 2],
      });
    }
    await w.engine("happy");
    const failures = async (server) => (await messages(server, slow.threadId))
      .filter((row) => row.kind === "activity" && row.tool?.ok === false && row.tool.name === "error: Could not start Claude.").length;
    const replies = async (server) => (await messages(server, slow.threadId)).filter((row) => row.role === "bot" && row.kind === "text").length;
    const rust = await w.start("rust");
    await waitFor(async () => (await failures(rust)) === 1, 20_000);
    const sent = await call(rust, "POST", `/api/bots/${bot.id}/messages`, { threadId: slow.threadId, text: "hello from rust", sendId: randomUUID() });
    assert.equal(sent.status, 202);
    await waitFor(async () => (await failures(rust)) === 2, 20_000);
    assert.equal(await replies(rust), 0);
    assert.equal(await w.stop(rust), 0);
    const left = await disk(w.data, w.scratch);
    for (const text of ["slow turn", "queued behind it", "hello from rust"]) {
      assert.equal(left.messages.filter((row) => row.thread_id === slow.threadId && row.text === text).length, 1, `${text} is kept once`);
    }
    const back = await w.start("node");
    await waitFor(async () => (await replies(back)) === 1, 30_000);
    assert.equal(await w.stop(back), 0);
  });
}
