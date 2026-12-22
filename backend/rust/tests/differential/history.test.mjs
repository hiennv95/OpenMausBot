import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, mkdirSync, realpathSync } from "node:fs";
import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual, promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";

const NOTE = "0123456789".repeat(10);
const SOUND = "abcdefghij".repeat(10);
const NOTE_NAME = "11111111-1111-4111-8111-111111111111.txt";
const SOUND_NAME = "22222222-2222-4222-8222-222222222222.mp3";
const OTHER_NAME = "33333333-3333-4333-8333-333333333333.txt";
const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR4nGNgYAAAAAMAASsJTYQAAAAASUVORK5CYII=", "base64");

const TIME_KEYS = new Set(["at", "createdAt", "updatedAt"]);
const timeless = (value) => {
  if (Array.isArray(value)) return value.map(timeless);
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).map(([key, inner]) =>
      [key, TIME_KEYS.has(key) && typeof inner === "number" ? "<ms>" : timeless(inner)]));
  }
  return value;
};

const KEPT_HEADERS = ["content-type", "content-length", "content-range", "content-disposition", "cache-control", "x-content-type-options", "accept-ranges"];

async function request(origin, path, { method = "GET", headers = {}, body } = {}) {
  const response = await fetch(origin + path, {
    method, headers, body, signal: AbortSignal.timeout(20_000), redirect: "manual",
  });
  const bytes = Buffer.from(await response.arrayBuffer());
  const type = response.headers.get("content-type") ?? "";
  let parsed;
  if (/json/.test(type)) {
    try { parsed = bytes.length ? JSON.parse(bytes.toString("utf8")) : null; } catch { parsed = bytes.toString("utf8"); }
  } else {
    parsed = bytes.toString("latin1");
  }
  const kept = {};
  for (const name of KEPT_HEADERS) {
    const value = response.headers.get(name);
    const transport = name === "content-length" && (/json/.test(type) || value === "0" || path.includes("/export"));
    const layered = response.status === 200 && path.includes("/export") && /json/.test(type) && ["cache-control", "x-content-type-options"].includes(name);
    if (value !== null && !transport && !layered) kept[name] = value;
  }
  return { status: response.status, headers: kept, body: parsed };
}

const seedModule = (bot) => `
  import { acquireDataDirLease } from ${JSON.stringify(upstreamPath("server/data-dir-lease.ts"))};
  import { Store } from ${JSON.stringify(upstreamPath("server/store.ts"))};
  import { closeThreadRows } from ${JSON.stringify(upstreamPath("server/registry-dual.ts"))};
  import { closeMessageDb } from ${JSON.stringify(upstreamPath("server/message-db.ts"))};
  import { flushLaterSaves } from ${JSON.stringify(upstreamPath("server/save-batch.ts"))};
  const lease = acquireDataDirLease(process.env.OMB_DATA_DIR);
  const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
  const bot = store.bot(${JSON.stringify(bot)});
  const other = store.createBot({ name: "Other bot" }, { seedMessages: false });
  const say = (threadId, role, text, extra = {}) => store.appendMessage(threadId, { role, kind: "text", text, ...extra });
  const mine = say(other.threadId, "user", "needle in the other bot\\n<attached-file path=\\"/api/attachments/${OTHER_NAME}\\" name=\\"other.txt\\" />");
  say(bot.threadId, "user", "needle with a file\\n<attached-file path=\\"/api/attachments/${NOTE_NAME}\\" name=\\"note.txt\\" />");
  say(bot.threadId, "bot", "needle reply", { attachments: [{ kind: "file", path: "/api/attachments/${SOUND_NAME}", name: "sound.mp3", bytes: 100, mime: "audio/mpeg" }] });
  const room = store.createGroup("History room", [bot.id], false, undefined, { completed: true });
  say(room.threadId, "user", "needle in the room");
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  lease.release();
  console.log(JSON.stringify({ other: other.id, otherThread: other.threadId, otherMessage: mine.id, room: room.id, roomThread: room.threadId, mainThread: bot.threadId }));
`;

async function seed(root, format) {
  const env = { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH };
  const last = ({ stdout }) => JSON.parse(stdout.trim().split("\n").at(-1));
  const base = last(await run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, format === 2 ? "seed-history-inline" : "seed-history", randomUUID(),
  ], { env, timeout: 30_000 }));
  const extra = last(await run(process.execPath, ["--input-type=module", "--eval", seedModule(base.bot)], { env, timeout: 30_000 }));
  const attachments = join(root, "attachments");
  await mkdir(attachments, { recursive: true });
  await writeFile(join(attachments, NOTE_NAME), NOTE);
  await writeFile(join(attachments, SOUND_NAME), SOUND);
  await writeFile(join(attachments, OTHER_NAME), "belongs to the other bot");
  return { ...base, ...extra };
}

async function rig(t, { format = 3, signIn, dispatch = true }) {
  const root = await mkdtemp(join(tmpdir(), "omb-history-"));
  const tools = await mkdtemp(join(tmpdir(), "omb-history-cli-"));
  const live = {};
  t.after(async () => {
    if (live.rust) { await waitForExit(live.rust.child, { signal: "SIGTERM" }); live.rust.lines.close(); }
    for (const node of live.nodes ?? []) await node.close();
    await removeTempDir(tools);
    await removeTempDir(root);
  });
  const seeded = await seed(root, format);
  await writeFile(join(root, "environment-id"), randomUUID());
  const cli = join(tools, "fake-claude");
  await writeFile(cli, `#!/bin/sh\nexport FAKE_CLAUDE_TOOL_CALLS='[]'\nexec ${quote(process.execPath)} ${quote(upstreamPath("server/testing/fake-claude-cli.ts"))} "$@"\n`, { mode: 0o700 });
  await writeFile(join(root, "config.json"), JSON.stringify({
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } }, ...(signIn ? { signIn } : {}),
  }));
  const owner = randomBytes(32).toString("base64url");
  live.nodes = [];
  const startNode = async (source) => {
    const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", FAKE_CLAUDE_TOOL_CALLS: "[]" },
      undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, copy) => {
        if (signIn) config.signIn = signIn;
        copyVerificationWorkspace(source, copy);
        copyFileSync(join(source, "environment-id"), join(copy, "environment-id"));
        mkdirSync(join(copy, "attachments"), { recursive: true });
        for (const name of [NOTE_NAME, SOUND_NAME, OTHER_NAME]) copyFileSync(join(source, "attachments", name), join(copy, "attachments", name));
      }, { starter: seeded.bot, members: [seeded.bot, seeded.other] });
    live.nodes.push(node);
    return { url: node.info.url, dir: node.info.dataDir, close: () => node.close() };
  };
  const startRust = async (dir) => {
    const child = spawn(binary, [], {
      stdio: ["pipe", "pipe", "inherit"],
      env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1", HOME: root, PATH: process.env.PATH, ...(dispatch ? { OMB_CLAUDE_DISPATCH: "1" } : {}) },
    });
    child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
    const lines = createInterface({ input: child.stdout });
    const [line] = await once(lines, "line", { signal: AbortSignal.timeout(15_000) });
    assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
    return { child, lines, url: line.split(" ").at(-1), dir };
  };
  live.node = await startNode(root);
  live.rust = await startRust(root);
  const stopRust = async () => {
    await waitForExit(live.rust.child, { signal: "SIGTERM" });
    live.rust.lines.close();
    live.rust = null;
  };
  return { root, owner, seeded, live, startNode, startRust, stopRust };
}

const sidesOf = (rigged) => [rigged.live.node, rigged.live.rust];

async function pair(rigged, scopes, label) {
  const phones = [];
  for (const side of sidesOf(rigged)) {
    const owned = { "content-type": "application/json", origin: side.url, [ownerHeader]: rigged.owner };
    const invite = await request(side.url, "/api/auth/pairing", { method: "POST", headers: owned, body: JSON.stringify({ scopes }) });
    assert.equal(invite.status, 200, JSON.stringify(invite));
    const paired = await request(side.url, "/api/auth/pair", {
      method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ code: invite.body.code, label, cookie: false, attemptId: randomUUID() }),
    });
    assert.equal(paired.status, 200, JSON.stringify(paired));
    phones.push({ token: paired.body.token, id: paired.body.session.id });
  }
  return phones;
}

function actors(rigged, phones) {
  const sides = sidesOf(rigged);
  const bearer = (list) => (index) => ({ authorization: `Bearer ${list[index].token}` });
  return {
    owner: (index) => ({ origin: sides[index].url, [ownerHeader]: rigged.owner }),
    anonymous: () => ({}),
    unknown: () => ({ authorization: `Bearer omb_sess_${"x".repeat(43)}` }),
    ...Object.fromEntries(Object.entries(phones).map(([name, list]) => [name, bearer(list)])),
  };
}

const scrub = (value, dirs) => {
  if (typeof value === "string") return [...dirs].reverse().reduce((text, dir) => text.replaceAll(dir, "<data>"), value);
  if (Array.isArray(value)) return value.map((item) => scrub(item, dirs));
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, inner]) => [key, scrub(inner, dirs)]));
  return value;
};

async function both(rigged, actor, method, path, { body, type, headers = {} } = {}) {
  const raw = body === undefined ? undefined : Buffer.isBuffer(body) || typeof body === "string" ? body : JSON.stringify(body);
  const contentType = type ?? (raw !== undefined && !Buffer.isBuffer(body) ? "application/json" : undefined);
  const [theirs, ours] = await Promise.all(sidesOf(rigged).map((side, index) => request(side.url, path, {
    method, body: raw, headers: { ...(contentType ? { "content-type": contentType } : {}), ...headers, ...actor(index) },
  })));
  const [nodeDirs, rustDirs] = [rigged.live.node.dir, rigged.live.rust.dir].map((dir) => [dir, realpathSync(dir)]);
  return { node: timeless(scrub(theirs, nodeDirs)), rust: timeless(scrub(ours, rustDirs)), label: `${method} ${path}` };
}

const divergences = [];
let who = "";
const brief = (value) => JSON.stringify(value, (_key, inner) => typeof inner === "string" && inner.length > 90 ? inner.slice(0, 90) + "…" : inner);

function agree(answer, expected) {
  if (!isDeepStrictEqual(answer.rust, answer.node)) divergences.push(`[${who}] ${answer.label}\n    node: ${brief(answer.node)}\n    rust: ${brief(answer.rust)}`);
  if (expected !== undefined) assert.equal(answer.node.status, expected, `${answer.label} ${JSON.stringify(answer.node)}`);
  return answer.node;
}

function noDivergence() {
  const found = divergences.splice(0);
  assert.equal(found.length, 0, `${found.length} answers differ from pinned Node:\n${found.join("\n")}`);
}

function readPaths(seeded) {
  const threads = [seeded.firstTask, seeded.active, seeded.otherThread, seeded.roomThread, "missing-thread"];
  const paths = [];
  for (const thread of threads) {
    for (const query of ["", "?limit=5", "?limit=0", "?limit=1", "?limit=2.5", "?limit=abc", "?limit=-1", "?limit=100000",
      "?limit=3&before=seed-line-40", "?before=missing", "?limit=3&around=seed-line-30", "?around=missing", "?before=seed-line-40&around=seed-line-30"]) {
      paths.push(`/api/threads/${thread}/messages${query}`);
    }
    for (const format of ["", "?format=json", "?format=markdown", "?format=csv"]) paths.push(`/api/threads/${thread}/export${format}`);
    paths.push(`/api/search?q=needle&threadId=${thread}`, `/api/threads/${thread}/messages/alternate-screen/image`, `/api/threads/${thread}/messages/alternate-step/tool`);
  }
  paths.push("/api/search?q=needle", "/api/search?q=needle&limit=1", "/api/search?q=needle&limit=0");
  for (const name of [NOTE_NAME, SOUND_NAME, OTHER_NAME, "missing.txt", "no-extension", ".hidden", "..%2Fconfig.json", "a..b.txt"]) paths.push(`/api/attachments/${name}`);
  return paths;
}

const ranges = ["bytes=0-9", "bytes=95-", "bytes=-5", "bytes=200-300", "bytes=5-2", "bytes=0-9,20-29", "items=0-1", "bytes=", "bytes=0-"];

async function readBattery(rigged, actor, name) {
  who = name;
  const seeded = rigged.seeded;
  let reached = 0;
  for (const path of readPaths(seeded)) {
    const answer = agree(await both(rigged, actor, "GET", path));
    if (answer.status === 200) reached++;
  }
  for (const range of ranges) agree(await both(rigged, actor, "GET", `/api/attachments/${SOUND_NAME}`, { headers: { range } }));
  return reached;
}

async function fileBattery(rigged, actor, name) {
  who = name;
  const { seeded } = rigged;
  const fileRoute = (thread, message) => `/api/threads/${thread}/messages/${message}/file`;
  const messages = (await request(rigged.live.node.url, `/api/threads/${seeded.active}/messages?limit=200`, { headers: { origin: rigged.live.node.url, [ownerHeader]: rigged.owner } })).body.messages;
  const withNote = messages.find((message) => message.text?.includes(NOTE_NAME));
  const withSound = messages.find((message) => message.attachments?.length);
  assert.ok(withNote && withSound, `${name}: seeded messages are missing`);
  for (const [thread, message, href] of [
    [seeded.active, withNote.id, `/api/attachments/${NOTE_NAME}`],
    [seeded.active, withNote.id, `/api/attachments/${OTHER_NAME}`],
    [seeded.active, withNote.id, "/etc/hosts"],
    [seeded.active, withNote.id, "../../config.json"],
    [seeded.active, withSound.id, `/api/attachments/${SOUND_NAME}`],
    [seeded.active, withSound.id, `/api/attachments/${NOTE_NAME}`],
    [seeded.otherThread, seeded.otherMessage, `/api/attachments/${OTHER_NAME}`],
    [seeded.otherThread, seeded.otherMessage, `/api/attachments/${NOTE_NAME}`],
    [seeded.active, seeded.otherMessage, `/api/attachments/${OTHER_NAME}`],
    [seeded.active, "missing", `/api/attachments/${NOTE_NAME}`],
    ["missing-thread", withNote.id, `/api/attachments/${NOTE_NAME}`],
  ]) {
    agree(await both(rigged, actor, "POST", fileRoute(thread, message), { body: { path: href } }));
  }
  agree(await both(rigged, actor, "POST", fileRoute(seeded.active, withNote.id), { body: "{" }));
  agree(await both(rigged, actor, "POST", fileRoute(seeded.active, withNote.id), { body: { path: `/api/attachments/${NOTE_NAME}` }, type: "text/plain" }));
}

async function writeBattery(rigged, actor, tag, name = tag) {
  who = name;
  const seeded = rigged.seeded;
  const bot = `/api/bots/${seeded.bot}`;
  const post = (path, body) => both(rigged, actor, "POST", path, { body });
  const outcomes = [];
  for (const [message, thread] of [["missing", seeded.firstTask], ["alternate-screen", seeded.active], ["alternate-screen", seeded.otherThread],
    ["alternate-screen", seeded.roomThread], ["alternate-screen", "wrong-thread"], ["alternate-screen", null], [null, seeded.firstTask]]) {
    outcomes.push(agree(await post(`${bot}/active-branch`, { threadId: thread, messageId: message })).status);
  }
  for (const [message, body] of [
    ["seed-line-26", { threadId: seeded.firstTask, text: "", sendId: randomUUID() }],
    ["seed-line-26", { threadId: seeded.firstTask, text: 42, sendId: randomUUID() }],
    ["seed-line-27", { threadId: seeded.firstTask, text: "bot lines cannot be edited", sendId: randomUUID() }],
    ["seed-line-26", { threadId: seeded.otherThread, text: "another bot's conversation", sendId: randomUUID() }],
    ["seed-line-26", { threadId: seeded.roomThread, text: "a room", sendId: randomUUID() }],
    ["missing", { threadId: seeded.firstTask, text: "no such message", sendId: randomUUID() }],
  ]) {
    outcomes.push(agree(await post(`${bot}/messages/${message}/edit`, body)).status);
  }
  const png = (id) => both(rigged, actor, "POST", `/api/attachments?uploadId=${id}`, { body: PNG, type: "image/png" });
  const text = (id, name = "note.txt") => both(rigged, actor, "POST", `/api/files?name=${name}&uploadId=${id}`, { body: Buffer.from("hello"), type: "text/plain" });
  const ids = [randomUUID(), randomUUID(), randomUUID()].map((id, index) => `${tag}${index}${id.slice(2)}`.slice(0, 36));
  const image = agree(await png(ids[0]));
  outcomes.push(image.status);
  outcomes.push(agree(await png(ids[0])).status);
  outcomes.push(agree(await both(rigged, actor, "POST", "/api/attachments", { body: Buffer.from("x"), type: "text/plain" })).status);
  outcomes.push(agree(await both(rigged, actor, "POST", "/api/attachments?uploadId=bad", { body: PNG, type: "image/png" })).status);
  const file = agree(await text(ids[1]));
  outcomes.push(file.status);
  for (const name of ["../evil.txt", "a%2Fb.txt", "map.xmind"]) outcomes.push(agree(await text(ids[2], name)).status);
  for (const saved of [image.body?.path, file.body?.path]) {
    if (typeof saved !== "string") continue;
    const stored = `/api/attachments/${saved.split("/").at(-1)}`;
    outcomes.push(agree(await both(rigged, actor, "GET", stored)).status);
    outcomes.push(agree(await both(rigged, actor, "DELETE", stored)).status);
    outcomes.push(agree(await both(rigged, actor, "DELETE", stored)).status);
  }
  for (const name of [NOTE_NAME, SOUND_NAME, "missing.txt"]) outcomes.push(agree(await both(rigged, actor, "DELETE", `/api/attachments/${name}`)).status);
  return outcomes;
}

const DEFAULT_ACTORS = ["owner", "admin", "client", "revoked", "anonymous", "unknown"];

for (const format of [3, 2]) {
  test(`every history read answers like pinned Node for each caller on format ${format}`, {
    skip: process.platform === "win32", timeout: 300_000,
  }, async (t) => {
    const rigged = await rig(t, { format });
    const phones = { admin: await pair(rigged, ["admin", "client"], "Admin phone"), client: await pair(rigged, ["client"], "Chat phone"),
      revoked: await pair(rigged, ["admin", "client"], "Lost phone") };
    for (const [index, side] of sidesOf(rigged).entries()) {
      const gone = await request(side.url, `/api/auth/sessions/${phones.revoked[index].id}`, {
        method: "DELETE", headers: { origin: side.url, [ownerHeader]: rigged.owner },
      });
      assert.equal(gone.status, 200, JSON.stringify(gone));
    }
    const callers = actors(rigged, phones);
    const reached = {};
    for (const name of DEFAULT_ACTORS) reached[name] = await readBattery(rigged, callers[name], name);
    noDivergence();
    assert.ok(reached.owner > 40 && reached.admin > 40, JSON.stringify(reached));
    assert.ok(reached.client > 0, JSON.stringify(reached));
    assert.equal(reached.revoked + reached.unknown, 0, JSON.stringify(reached));
  });

  test(`every history write answers like pinned Node for each caller on format ${format}`, {
    skip: process.platform === "win32", timeout: 300_000,
  }, async (t) => {
    const rigged = await rig(t, { format });
    const phones = { admin: await pair(rigged, ["admin", "client"], "Admin phone"), client: await pair(rigged, ["client"], "Chat phone"),
      revoked: await pair(rigged, ["admin", "client"], "Lost phone") };
    for (const [index, side] of sidesOf(rigged).entries()) {
      await request(side.url, `/api/auth/sessions/${phones.revoked[index].id}`, {
        method: "DELETE", headers: { origin: side.url, [ownerHeader]: rigged.owner },
      });
    }
    const callers = actors(rigged, phones);
    const statuses = {};
    for (const [tag, name] of ["owner", "admin", "client", "revoked", "anonymous", "unknown"].entries()) {
      statuses[name] = await writeBattery(rigged, callers[name], String(tag), name);
    }
    noDivergence();
    assert.ok(statuses.owner.includes(200) && statuses.owner.includes(201), JSON.stringify(statuses.owner));
    assert.ok(statuses.admin.includes(200), JSON.stringify(statuses.admin));
    const refused = [...statuses.revoked, ...statuses.anonymous, ...statuses.unknown];
    assert.ok(refused.every((status) => status === 401 || status === 403), JSON.stringify(statuses));
  });
}

for (const format of [3, 2]) {
  test(`a file a message shares is opened only through its own conversation like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 300_000,
  }, async (t) => {
    const rigged = await rig(t, { format });
    const phones = { admin: await pair(rigged, ["admin", "client"], "Admin phone"), client: await pair(rigged, ["client"], "Chat phone") };
    const callers = actors(rigged, phones);
    for (const name of ["owner", "admin", "client", "anonymous", "unknown"]) await fileBattery(rigged, callers[name], name);
    noDivergence();
  });
}

for (const [name, signIn] of [
  ["one admin is named", { admins: ["ada@example.test"] }],
  ["members sign in too", { members: ["bo@example.test"] }],
  ["two admins are named", { admins: ["ada@example.test", "bo@example.test"] }],
  ["a whole domain is admin", { admins: ["@example.test"] }],
]) {
  test(`history authority matches pinned Node for admin and chat phones when ${name}`, {
    skip: process.platform === "win32", timeout: 300_000,
  }, async (t) => {
    const rigged = await rig(t, { signIn });
    const phones = { admin: await pair(rigged, ["admin", "client"], "Admin phone"), client: await pair(rigged, ["client"], "Chat phone") };
    const callers = actors(rigged, phones);
    const statuses = {};
    for (const [tag, who] of ["admin", "client"].entries()) {
      await readBattery(rigged, callers[who], `${name} ${who}`);
      statuses[who] = await writeBattery(rigged, callers[who], String(tag), `${name}: ${who}`);
    }
    noDivergence();
    assert.ok(statuses.admin.length > 0);
  });
}

const sendBody = (rigged, text, sendId) => ({ threadId: rigged.seeded.firstTask, text, sendId });
const SEEDED_ID = /^(seed-line-|alternate-)/;

for (const format of [3, 2]) {
  test(`a send ID retried after a leaf change keeps its receipt on format ${format} like pinned Node`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const rigged = await rig(t, { format });
    const { seeded } = rigged;
    const owner = (index) => ({ origin: sidesOf(rigged)[index].url, [ownerHeader]: rigged.owner });
    const bot = `/api/bots/${seeded.bot}`;
    const page = `/api/threads/${seeded.firstTask}/messages?limit=300`;
    const names = [new Map(), new Map()];
    const name = (side, id) => {
      if (typeof id !== "string" || SEEDED_ID.test(id)) return id;
      if (!names[side].has(id)) names[side].set(id, `<id ${names[side].size}>`);
      return names[side].get(id);
    };
    const canonical = (side, value) => JSON.parse(JSON.stringify(value, (key, inner) =>
      ["id", "parentId", "activeLeafId", "requestMessageId"].includes(key) ? name(side, inner) : inner));
    const settle = async () => {
      for (const side of sidesOf(rigged)) {
        await waitFor(async () => {
          const bots = (await request(side.url, "/api/bots?messages=0", { headers: { origin: side.url, [ownerHeader]: rigged.owner } })).body.bots;
          return !bots.find((candidate) => candidate.id === seeded.bot).busy;
        }, 20_000);
      }
    };
    const compare = async (method, path, body) => {
      const answer = await both(rigged, owner, method, path, { body });
      who = "owner";
      if (!isDeepStrictEqual(canonical(1, answer.rust), canonical(0, answer.node))) {
        divergences.push(`${answer.label}\n    node: ${brief(canonical(0, answer.node))}\n    rust: ${brief(canonical(1, answer.rust))}`);
      }
      return answer;
    };
    const transcript = async () => {
      const pages = await Promise.all(sidesOf(rigged).map((side, index) => request(side.url, page, { headers: owner(index) })));
      const rows = (side) => canonical(side, pages[side].body.messages.map(({ id, parentId, sendId, text }) => ({ id, parentId, sendId, text })));
      const leaves = [name(0, pages[0].body.activeLeafId), name(1, pages[1].body.activeLeafId)];
      return { node: { rows: rows(0), leaf: leaves[0] }, rust: { rows: rows(1), leaf: leaves[1] } };
    };
    const edit = (message, text = "Edited words", sendId = editId) =>
      compare("POST", `${bot}/messages/${message}/edit`, sendBody(rigged, text, sendId));
    const editId = randomUUID();
    const sendId = randomUUID();

    const first = await edit("seed-line-26");
    assert.equal(first.node.status, 202, JSON.stringify(first.node));
    await settle();
    const sent = await compare("POST", `${bot}/messages`, sendBody(rigged, "After the edit", sendId));
    assert.equal(sent.node.status, 202, JSON.stringify(sent.node));
    await settle();
    noDivergence();

    for (const leaf of ["seed-line-224", "alternate-screen"]) {
      agree(await both(rigged, owner, "POST", `${bot}/active-branch`, { body: { threadId: seeded.firstTask, messageId: leaf } }), 200);
      const retried = await edit("seed-line-26");
      assert.equal(retried.node.status, 202, JSON.stringify(retried.node));
      assert.equal(retried.node.body.message.id, first.node.body.message.id);
      assert.equal(retried.rust.body.message.id, first.rust.body.message.id);
      assert.equal((await edit("seed-line-26", "Different words")).node.status, 409);
      assert.equal((await edit("seed-line-28")).node.status, 409);
      await edit("seed-line-26", "Edited words", randomUUID());
      await settle();
      const resent = await compare("POST", `${bot}/messages`, sendBody(rigged, "After the edit", sendId));
      await compare("POST", `${bot}/messages`, sendBody(rigged, "Other words", sendId));
      await settle();
      assert.ok([202, 409].includes(resent.node.status), JSON.stringify(resent.node));
      const after = await transcript();
      assert.deepEqual(after.rust, after.node, `transcript after choosing ${leaf}`);
    }
    noDivergence();

    await rigged.stopRust();
    rigged.live.rust = await rigged.startRust(rigged.root);
    await compare("POST", `${bot}/messages/seed-line-26/edit`, sendBody(rigged, "Edited words", editId));
    await compare("POST", `${bot}/messages`, sendBody(rigged, "After the edit", sendId));
    noDivergence();
    await rigged.stopRust();
    const node = await rigged.startNode(rigged.root);
    const post = (path, body) => request(node.url, path, {
      method: "POST", headers: { origin: node.url, [ownerHeader]: rigged.owner, "content-type": "application/json" }, body: JSON.stringify(body),
    });
    const replay = await post(`${bot}/messages/seed-line-26/edit`, sendBody(rigged, "Edited words", editId));
    assert.equal(replay.status, 202, JSON.stringify(replay.body));
    assert.equal(replay.body.message.id, first.rust.body.message.id);
    const again = await post(`${bot}/messages`, sendBody(rigged, "After the edit", sendId));
    assert.equal(again.status, 202, JSON.stringify(again.body));
    assert.equal(again.body.message.id, sent.rust.body.message.id);
  });
}

for (const format of [3, 2]) {
  test(`forking a conversation copies its history like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const rigged = await rig(t, { format });
    const { seeded } = rigged;
    const owner = (index) => ({ origin: sidesOf(rigged)[index].url, [ownerHeader]: rigged.owner });
    const route = (thread) => `/api/bots/${seeded.bot}/tasks/${thread}/forks`;
    who = "owner";
    const created = [];
    for (const [thread, body] of [
      [seeded.firstTask, "not json"], [seeded.firstTask, {}], [seeded.firstTask, { messageId: 42 }],
      [seeded.firstTask, { messageId: "seed-line-27", extra: true }], [seeded.firstTask, { latest: false }],
      ["missing-thread", { latest: true }], [seeded.otherThread, { latest: true }], [seeded.firstTask, { messageId: "missing" }],
      [seeded.firstTask, { messageId: "alternate-step" }], [seeded.firstTask, { latest: true }],
      [seeded.firstTask, { messageId: "seed-line-27" }], [seeded.firstTask, { messageId: "seed-line-27" }],
    ]) {
      const answer = await both(rigged, owner, "POST", route(thread), { body: typeof body === "string" ? body : body });
      const made = [answer.node, answer.rust].map((side) => side.body?.task?.threadId);
      if (made[0]) created.push(made);
      const same = (side, index) => JSON.parse(JSON.stringify(side, (key, value) =>
        value === made[index] ? "<fork>" : key === "bot" && value && typeof value === "object" ? { tasks: value.tasks?.length } : value));
      assert.deepEqual(same(answer.rust, 1), same(answer.node, 0), answer.label + " " + JSON.stringify(body));
    }
    assert.ok(created.length >= 3, "Node made no forks");
    for (const [index, side] of sidesOf(rigged).entries()) {
      const copy = created[0][index];
      const [forked, source] = await Promise.all([copy, seeded.firstTask].map((thread) =>
        request(side.url, `/api/threads/${thread}/messages?limit=300`, { headers: owner(index) })));
      assert.equal(forked.status, 200, JSON.stringify(forked.body));
      assert.equal(forked.body.messages.at(-1).text, "Line 224");
      assert.ok(source.body.messages.length > 200);
    }
  });
}
