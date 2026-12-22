import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync } from "node:fs";
import { copyFile, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);

const ACME = { id: "team-acme", name: "Acme" };
const BETA = { id: "team-beta", name: "Beta" };
const CLOUD = { id: "my-cloud", name: "My Cloud" };
const LAPTOP = { id: "computer-laptop", name: "Laptop" };
const GARAGE = { id: "place-s0a1b2c3d", name: "Garage" };
const SHED = { id: "place-s1f2e3d4c", name: "Shed" };

const TIME_KEYS = new Set(["at", "lapseAt", "hold"]);
const timeless = (value) => {
  if (Array.isArray(value)) return value.map(timeless);
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).map(([key, inner]) =>
      [key, TIME_KEYS.has(key) && typeof inner === "number" ? "<ms>" : timeless(inner)]));
  }
  return value;
};

async function request(origin, path, options = {}) {
  const response = await fetch(origin + path, { ...options, signal: AbortSignal.timeout(20_000) });
  const body = await response.text();
  let parsed = body;
  try { parsed = body ? JSON.parse(body) : null; } catch { /* a body that is not JSON compares as text */ }
  return { status: response.status, body: parsed };
}

const seedModule = (format) => `
  import { acquireDataDirLease } from ${JSON.stringify(upstreamPath("server/data-dir-lease.ts"))};
  import { Store } from ${JSON.stringify(upstreamPath("server/store.ts"))};
  import { closeThreadRows } from ${JSON.stringify(upstreamPath("server/registry-dual.ts"))};
  import { closeMessageDb } from ${JSON.stringify(upstreamPath("server/message-db.ts"))};
  import { flushLaterSaves } from ${JSON.stringify(upstreamPath("server/save-batch.ts"))};
  const directory = process.env.OMB_DATA_DIR;
  const lease = acquireDataDirLease(directory);
  const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
  const starter = store.bots[0].id;
  const make = (name) => store.createBot({ name }, { seedMessages: false }).id;
  const bots = {};
  for (const name of ${JSON.stringify(BOT_NAMES)}) bots[name] = make(name);
  store.patchBot(bots.returning, { mcpServers: ["alpha", "beta"] });
  const rooms = {
    shared: store.createGroup("Shared room", [bots.walk, bots.cloud, bots.stay], false, undefined, { defaultResponder: { kind: "member", botId: bots.cloud } }).id,
    gone: store.createGroup("Gone room", [bots.cloud, bots.walk], false, undefined, { defaultResponder: { kind: "auto", fallbackBotId: bots.cloud } }).id,
    direct: store.createGroup("Direct", [bots.cloud, bots.stay], true).id,
  };
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  lease.release();
  console.log(JSON.stringify({ starter, bots, rooms, format: ${format} }));
`;

const BOT_NAMES = [
  "walk", "cloud", "returning", "live", "arrive", "stay", "place", "busy", "lapse", "lapse2", "cross", "frame", "shape", "release",
];

function seedFixture(root, format) {
  const env = { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH };
  return run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root,
    format === 2 ? "seed-conversation-writes-inline" : "seed-conversation-writes", randomUUID(),
  ], { env, timeout: 30_000 }).then(() => run(process.execPath, ["--input-type=module", "--eval", seedModule(format)], { env, timeout: 30_000 }))
    .then(({ stdout }) => JSON.parse(stdout.trim().split("\n").at(-1)));
}

async function startRust(root, owner, env = {}) {
  const child = spawn(binary, [], {
    stdio: ["pipe", "pipe", "pipe"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", ...env },
  });
  const err = [];
  child.stderr.on("data", (chunk) => err.push(chunk));
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const lines = createInterface({ input: child.stdout });
  const [line] = await once(lines, "line", { signal: AbortSignal.timeout(15_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  return { child, lines, err, url: line.split(" ").at(-1), dir: root };
}

async function startNode(source, owner, seeded, env = {}, signIn, extra = []) {
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", ...env },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, copy) => {
      if (signIn) config.signIn = signIn;
      copyVerificationWorkspace(source, copy);
      copyFileSync(join(source, "environment-id"), join(copy, "environment-id"));
      for (const name of extra) copyFileSync(join(source, name), join(copy, name));
    }, { starter: seeded.starter, members: [seeded.starter, ...Object.values(seeded.bots)] });
    return { node, url: node.info.url, dir: node.info.dataDir };
}




const phoneHeaders = (token) => ({ authorization: `Bearer ${token}` });
const CLOUD_URL = "http://127.0.0.1:9";
const PEER = "0a1b2c3d";

const encode = (body) => body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
const stamp = (value) => JSON.parse(JSON.stringify(timeless(value)));

async function pairPhones(servers, owner, scopes, label) {
  const phones = [];
  for (const side of servers) {
    const post = (path, body, headers) => request(side.url, path, { method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(body) });
    const invite = await post("/api/auth/pairing", { scopes }, { origin: side.url, [ownerHeader]: owner });
    assert.equal(invite.status, 200, JSON.stringify(invite));
    const paired = await post("/api/auth/pair", { code: invite.body.code, label, cookie: false, attemptId: randomUUID() });
    assert.equal(paired.status, 200, JSON.stringify(paired));
    phones.push({ token: paired.body.token, id: paired.body.session.id });
  }
  return phones;
}

async function twin(format, { files = {}, config = {} } = {}) {
  const root = await mkdtemp(join(tmpdir(), "omb-bot-link-local-"));
  const owner = randomBytes(32).toString("base64url");
  const seeded = await seedFixture(root, format);
  const environment = randomUUID();
  await writeFile(join(root, "environment-id"), environment);
  for (const [name, content] of Object.entries(files)) await writeFile(join(root, name), typeof content === "function" ? content(environment) : content);
  const node = await startNode(root, owner, seeded, {}, config.signIn, Object.keys(files));
  let rust;
  try {
    if (config.signIn) await writeFile(join(root, "config.json"), JSON.stringify({ signIn: config.signIn }));
    rust = await startRust(root, owner);
  } catch (error) { await node.node.close(); throw error; }
  const close = async () => {
    await waitForExit(rust.child, { signal: "SIGTERM" }); rust.lines.close();
    await node.node.close();
    await removeTempDir(root);
  };
  return { root, owner, node, rust, environment, close, sides: [node, rust], ownerHeaders: (url) => ({ origin: url, [ownerHeader]: owner }) };
}

const callers = (live, phones) => ({
  "desktop owner": (url) => live.ownerHeaders(url),
  "no sign-in at all": () => ({}),
  "a page of a browser": (url) => ({ origin: url, "sec-fetch-site": "same-origin", "sec-fetch-dest": "empty" }),
  "the companion with the desktop's token": (url) => ({ ...live.ownerHeaders(url), "x-openmausbot-companion": "1" }),
  "the companion with nothing": () => ({ "x-openmausbot-companion": "1" }),
  "an admin phone": (url) => phoneHeaders(phones.admin[url === live.node.url ? 0 : 1].token),
  "a chat-only phone": (url) => phoneHeaders(phones.client[url === live.node.url ? 0 : 1].token),
  "an unknown token": () => phoneHeaders("omb_sess_unknown"),
});

async function ask(live, requests, headers) {
  const different = [];
  const answers = [];
  for (const [method, path, body] of requests) {
    const raw = encode(body);
    const [theirs, ours] = await Promise.all(live.sides.map((side) => request(side.url, path, {
      method, headers: raw === undefined ? headers(side.url) : { "content-type": "application/json", ...headers(side.url) }, body: raw,
    })));
    answers.push({ method, path, raw, theirs, ours });
    if (JSON.stringify(stamp(theirs)) !== JSON.stringify(stamp(ours))) {
      different.push(`${method} ${path} ${raw ?? ""}\n  node: ${JSON.stringify(theirs)}\n  rust: ${JSON.stringify(ours)}`);
    }
  }
  return { different, answers };
}

const tree = async (dir, rel = "") => {
  const out = [];
  for (const entry of await readdir(join(dir, rel), { withFileTypes: true }).catch(() => [])) {
    const path = join(rel, entry.name);
    if (entry.isDirectory()) out.push(...await tree(dir, path)); else out.push(path);
  }
  return out.sort();
};
const linkFiles = async (dir) => (await tree(dir)).filter((path) => path.startsWith("bot-link"));


import { createServer, request as httpRequest } from "node:http";
import { stat } from "node:fs/promises";

const linkHeaders = (token, extra = {}) => ({ "content-type": "application/json", authorization: `Bearer ${token}`, "x-omb-bot-link": "3", ...extra });
const syncOf = (url, token, body, extra) => fetch(`${url}/api/bot-link/sync`, { method: "POST", headers: linkHeaders(token, extra), body: typeof body === "string" ? body : JSON.stringify(body), signal: AbortSignal.timeout(40_000) })
  .then(async (response) => ({ status: response.status, level: response.headers.get("x-omb-bot-link"), body: await response.json().catch(() => null) }));
const pairOne = async (side, phone, computer, kind = "computer") => {
  const answer = await request(side.url, "/api/bot-link/pair", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(phone.token) }, body: JSON.stringify({ computer, name: "Desk", kind }) });
  assert.equal(answer.status, 200, JSON.stringify(answer));
  return answer.body.token;
};
const HELLO = (place, bots = []) => ({ t: "hello", place, bots });
const HANDOFF = (id, extra = {}) => ({ t: "handoff", id, to: "nobody-here", from: { botId: "far-bot", name: "Far", threadId: "far-thread" }, thread: "t1", text: "do it", mode: "work", origin: { kind: "person" }, ...extra });
const ownPlace = (name = "Laptop") => ({ id: LAPTOP.id, name });

// What Rust says where it will not run the work, and what it offers, differ from a Node place that has bots.
const plain = (answer) => JSON.parse(JSON.stringify(answer, (key, value) => {
  if (key === "session") return "<session>";
  if (key === "bots" && Array.isArray(value)) return "<bots>";
  if (key === "text" && typeof value === "string" && value.length > 0 && value !== "Coordinated work was stopped") return "<words>";
  return value;
}));

for (const format of [2, 3]) {
  test(`a place that asks is answered like pinned Node: hello, hand-off refused, replays, acks, goodbye on format ${format}`, {
    skip: process.platform === "win32", timeout: 900_000,
  }, async (t) => {
    const live = await twin(format);
    t.after(() => live.close());
    await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
    const phones = await pairPhones(live.sides, live.owner, ["admin", "client"], "Admin phone");
    const tokens = [];
    for (const [i, side] of live.sides.entries()) tokens.push(await pairOne(side, phones[i], LAPTOP));
    const both = async (body, extra) => {
      const [theirs, ours] = await Promise.all(live.sides.map((side, i) => syncOf(side.url, tokens[i], body, extra)));
      return { theirs, ours };
    };
    const same = async (what, body, extra) => {
      const { theirs, ours } = await both(body, extra);
      assert.deepEqual(plain(ours), plain(theirs), what);
      return { theirs, ours };
    };
    const record = async (side) => redact(JSON.parse(await readFile(join(side.dir, "bot-link.json"), "utf8")));
    let ack = 0;

    const first = await same("a new session starts with the place's hello", { fresh: true, ack: 0, frames: [HELLO(ownPlace("Laptop 2"), [{ id: "far-bot", name: "Far bot", level: "ask", chief: true }])], wait: 0 });
    assert.equal(first.ours.body.frames[0].frame.t, "hello");
    assert.equal(first.ours.level, "3");
    assert.deepEqual(first.ours.body.frames[0].frame.bots, [], "Rust offers none of its bots until it can run their work");
    ack = first.ours.body.frames.at(-1).seq;
    assert.deepEqual(await record(live.rust), await record(live.node), "the hello changed the record the same way");

    const refused = await same("a hand-off is refused, not started", { ack, frames: [HANDOFF("h1", { person: "Pat" })], wait: 0 });
    const result = refused.ours.body.frames.find((one) => one.frame.t === "result");
    assert.deepEqual([result.frame.ok, result.frame.outcome], [false, "refused"]);
    assert.deepEqual(await record(live.rust), await record(live.node), "the refusal is kept the same way");

    await same("the same hand-off again is answered from the record", { ack, frames: [HANDOFF("h1", { person: "Pat" })], wait: 0 });
    await same("a replay after a lost answer sends the same frames", { ack, frames: [], wait: 0 });
    await same("a cancel for work never seen is stopped", { ack, frames: [{ t: "cancel", id: "never" }], wait: 0 });
    await same("a result nobody waits for is told it is done", { ack, frames: [{ t: "result", id: "x", ok: true, text: "yes" }], wait: 0 });
    await same("a frame that does not parse is dropped, and so is a hello of another place", { ack, frames: [{ t: "nope" }, { t: "handoff", id: "bad" }, HELLO({ id: "someone-else", name: "Else" }), { t: "done", id: "h1" }], wait: 0 });
    assert.deepEqual(await record(live.rust), await record(live.node), "the acknowledgment is kept the same way");
    await same("an id that reads as a root of this place is dropped", { ack, frames: [HANDOFF("room-1")], wait: 0 });
    const later = await same("what is acknowledged is not sent again", { ack: 100, frames: [], wait: 0 });
    assert.deepEqual(later.ours.body.frames, []);
    for (const level of ["1", "2"]) {
      const { theirs, ours } = await both({ ack: 100, frames: [], wait: 0 }, { "x-omb-bot-link": level });
      assert.deepEqual(plain(ours), plain(theirs), `level ${level}`);
    }
    await same("a new session sends the results not yet acknowledged again", { fresh: true, ack: 0, frames: [], wait: 0 });

    await t.test("an answer is held for the wait the place asked", async () => {
      const started = Date.now();
      const { theirs, ours } = await both({ ack: 1_000, frames: [], wait: 1200 });
      assert.deepEqual(plain(ours), plain(theirs));
      assert.ok(Date.now() - started >= 1000, "held");
    });

    await t.test("bodies and limits", async () => {
      const bad = [{}, { ack: 0, frames: [], wait: 25_001 }, { ack: 0, frames: Array(501).fill({ t: "bye" }), wait: 0 }, { ack: 1.5, frames: [], wait: 0 }, { ack: 0, frames: [], wait: 0, fresh: "yes" }, "not json", "", "[]", { ack: 0, frames: [], wait: 0, more: 1 }];
      for (const body of bad) await same(JSON.stringify(body), body);
      const big = JSON.stringify({ ack: 0, frames: [{ t: "result", id: "big", ok: true, text: "x".repeat(4 * 1024 * 1024) }], wait: 0 });
      await same("a body over 4 MiB", big);
      await same("500 frames of nothing that parses", { ack: 0, frames: Array(500).fill({ t: "x" }), wait: 0 });
    });

    await t.test("goodbye ends the link, its sign-in and its record", async () => {
      await same("bye", { ack: 0, frames: [{ t: "bye" }], wait: 0 });
      assert.ok(await gone(live.node.dir) && await gone(live.rust.dir));
      await same("after it", { ack: 0, frames: [], wait: 0 });
    });
  });
}

const redact = (value) => JSON.parse(JSON.stringify(stamp(value), (key, inner) => {
  if ((key === "sessionId" || key === "id") && typeof inner === "string" && /^[0-9a-f-]{36}$/.test(inner)) return "<id>";
  if (["seenAt", "at", "ackedAt"].includes(key) && typeof inner === "number") return "<ms>";
  if (key === "bots" && Array.isArray(inner) && inner.length > 0 && inner[0]?.name === undefined) return inner;
  if (key === "text" && typeof inner === "string" && inner.length > 0 && inner !== "Coordinated work was stopped") return "<words>";
  return inner;
}));
const gone = async (dir) => (await linkFiles(dir)).length === 0;

async function rustOnly(format, computers) {
  const root = await mkdtemp(join(tmpdir(), "omb-bot-link-sync-"));
  const owner = randomBytes(32).toString("base64url");
  await seedFixture(root, format);
  await writeFile(join(root, "environment-id"), randomUUID());
  const rust = await startRust(root, owner);
  await waitFor(async () => (await request(rust.url, "/api/bots?messages=0", { headers: { origin: rust.url, [ownerHeader]: owner } })).status === 200, 10_000);
  const phone = (await pairPhones([rust], owner, ["admin", "client"], "Admin phone"))[0];
  const tokens = [];
  for (let n = 0; n < computers; n += 1) tokens.push(await pairOne(rust, phone, { id: `computer-${n}`, name: `Computer ${n}` }, "server"));
  const close = async () => { await waitForExit(rust.child, { signal: "SIGTERM" }); rust.lines.close(); await removeTempDir(root); };
  return { root, owner, rust, phone, tokens, close, desk: { origin: rust.url, [ownerHeader]: owner } };
}

test("ten places held at once starve nothing, and unlinking ends a held request", { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
  const rig = await rustOnly(3, 10);
  t.after(() => rig.close());
  const holds = rig.tokens.map((token) => syncOf(rig.rust.url, token, { fresh: true, ack: 0, frames: [], wait: 0 }).then(() => syncOf(rig.rust.url, token, { ack: 1, frames: [], wait: 6000 })));
  await new Promise((resolve) => setTimeout(resolve, 800));
  const started = Date.now();
  const answers = await Promise.all([
    request(rig.rust.url, "/api/bot-link", { headers: rig.desk }),
    request(rig.rust.url, "/api/bots?messages=0", { headers: rig.desk }),
    request(rig.rust.url, "/api/bot-link/bots", { headers: rig.desk }),
    request(rig.rust.url, "/api/bot-link/pair?computer=computer-9", { method: "DELETE", headers: { ...phoneHeaders(rig.phone.token) } }),
  ]);
  assert.deepEqual(answers.map((one) => one.status), [200, 200, 200, 200]);
  assert.ok(Date.now() - started < 2000, `other requests were answered at once (${Date.now() - started} ms)`);
  assert.equal(answers[0].body.online, true);
  const results = await Promise.all(holds);
  assert.equal(results[9].status, 403, "the unlinked place's held request ended with the link off");
  assert.ok(results.slice(0, 9).every((one) => one.status === 200 && one.body.frames.length === 0));
});

test("a client that vanishes while held frees the request and the place can ask again", { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
  const rig = await rustOnly(3, 1);
  t.after(() => rig.close());
  await syncOf(rig.rust.url, rig.tokens[0], { fresh: true, ack: 0, frames: [], wait: 0 });
  const url = new URL(rig.rust.url);
  const req = httpRequest({ host: url.hostname, port: url.port, path: "/api/bot-link/sync", method: "POST", headers: linkHeaders(rig.tokens[0]) });
  req.on("error", () => {});
  req.end(JSON.stringify({ ack: 1, frames: [], wait: 25_000 }));
  await new Promise((resolve) => setTimeout(resolve, 500));
  req.destroy();
  const started = Date.now();
  const again = await syncOf(rig.rust.url, rig.tokens[0], { ack: 1, frames: [], wait: 300 });
  assert.equal(again.status, 200);
  assert.ok(Date.now() - started < 3000);
  const slow = httpRequest({ host: url.hostname, port: url.port, path: "/api/bot-link/sync", method: "POST", headers: linkHeaders(rig.tokens[0]) });
  slow.on("error", () => {});
  slow.write('{"ack":1,"frames":[');
  const other = await request(rig.rust.url, "/api/bot-link", { headers: rig.desk });
  assert.equal(other.status, 200, "a half-sent body holds nothing up");
  slow.destroy();
});

test("a hand-off to a bot of this place is refused and starts nothing", { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
  const rig = await rustOnly(3, 1);
  t.after(() => rig.close());
  const before = await request(rig.rust.url, "/api/bots", { headers: rig.desk });
  const bot = before.body.bots?.[0] ?? before.body[0];
  assert.ok(bot?.id, JSON.stringify(before.body).slice(0, 200));
  await syncOf(rig.rust.url, rig.tokens[0], { fresh: true, ack: 0, frames: [], wait: 0 });
  const answer = await syncOf(rig.rust.url, rig.tokens[0], { ack: 1, frames: [HANDOFF("real-1", { to: bot.id, mode: "notify" })], wait: 0 });
  const result = answer.body.frames.find((one) => one.frame.t === "result").frame;
  assert.deepEqual([result.ok, result.outcome], [false, "refused"]);
  const after = await request(rig.rust.url, "/api/bots", { headers: rig.desk });
  assert.deepEqual(after.body, before.body, "no thread, message or turn was made");
  const state = JSON.parse(await readFile(join(rig.root, "bot-link.json"), "utf8"));
  assert.equal(state.work["real-1"].done.outcome, "refused");
});

// A real pinned Node dialer, over a loopback proxy that counts what crosses.
async function dialRig(format) {
  const rig = await rustOnly(format, 0);
  const calls = [];
  let target = rig.rust.url;
  const proxy = createServer((req, res) => {
    calls.push(`${req.method} ${req.url.split("?")[0]}`);
    const url = new URL(target);
    const upstream = httpRequest({ host: url.hostname, port: url.port, path: req.url, method: req.method, headers: req.headers }, (answer) => { res.writeHead(answer.statusCode, answer.headers); answer.pipe(res); });
    upstream.on("error", () => res.destroy());
    res.on("close", () => upstream.destroy());
    req.pipe(upstream);
  });
  await new Promise((resolve) => proxy.listen(0, "127.0.0.1", resolve));
  const origin = `http://127.0.0.1:${proxy.address().port}`;
  const rootB = await mkdtemp(join(tmpdir(), "omb-bot-link-dialer-"));
  const ownerB = randomBytes(32).toString("base64url");
  const seededB = await seedFixture(rootB, format);
  await writeFile(join(rootB, "environment-id"), randomUUID());
  const dialer = await startNode(rootB, ownerB, seededB);
  const desk = { origin: dialer.url, [ownerHeader]: ownerB };
  const dialerId = (await request(dialer.url, "/.well-known/openmausbot/environment", {})).body.environmentId;
  const rustId = (await request(rig.rust.url, "/.well-known/openmausbot/environment", {})).body.environmentId;
  const token = await pairOne(rig.rust, rig.phone, { id: dialerId, name: "Dialer" });
  const turnOn = () => request(dialer.url, "/api/bot-link", { method: "PUT", headers: { "content-type": "application/json", ...desk }, body: JSON.stringify({ on: true, kind: "computer", origin, token, name: "Dialer", peer: { id: rustId, name: "Desk" }, environmentId: rustId }) });
  const status = () => request(dialer.url, "/api/bot-link", { headers: desk });
  const close = async () => { await dialer.node.close(); proxy.closeAllConnections(); proxy.close(); await removeTempDir(rootB); await rig.close(); };
  return { ...rig, dialer, desk, dialerDesk: desk, calls, turnOn, status, close, retarget: (url) => { target = url; }, token, dialerId, rustDesk: rig.desk };
}

for (const format of [2, 3]) {
  test(`a real pinned Node dialer links, takes Rust's hello, sends its bots and keeps asking on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const rig = await dialRig(format);
    t.after(() => rig.close());
    const on = await rig.turnOn();
    assert.equal(on.status, 200, JSON.stringify(on));
    await waitFor(async () => (await rig.status()).body.links?.[0]?.online === true, 20_000);
    const seen = (await rig.status()).body;
    assert.equal(seen.links[0].needsPairing, false);
    assert.equal(seen.links[0].bots, 0, "Rust offers none of its bots");
    await waitFor(async () => (await request(rig.rust.url, "/api/bot-link", { headers: rig.rustDesk })).body.bots > 0, 20_000);
    const ours = (await request(rig.rust.url, "/api/bot-link", { headers: rig.rustDesk })).body;
    assert.equal(ours.online, true);
    const listed = (await request(rig.rust.url, "/api/bot-link/bots", { headers: rig.rustDesk })).body.bots;
    assert.ok(listed.length > 0 && listed.every((bot) => bot.id.startsWith(`link-${ours.links[0].key}-`) && bot.home.online === true));
    const own = (await request(rig.dialer.url, "/api/bots?messages=0", { headers: rig.dialerDesk })).body;
    const names = (own.bots ?? own).map((bot) => bot.name);
    for (const bot of listed) assert.ok(names.includes(bot.name), bot.name);

    await t.test("Rust restarts: the dialer starts a new session and is online again", async () => {
      await waitForExit(rig.rust.child, { signal: "SIGTERM" });
      rig.rust.lines.close();
      const again = await startRust(rig.root, rig.owner);
      rig.rust.child = again.child; rig.rust.lines = again.lines; rig.rust.url = again.url;
      rig.retarget(again.url);
      await waitFor(async () => (await request(again.url, "/api/bot-link", { headers: rig.rustDesk })).body.online === true, 40_000);
      assert.equal((await rig.status()).body.links[0].online, true);
    });

    await t.test("unlinking from Rust while the dialer holds ends the dialer's link as unpaired", async () => {
      const phone = rig.phone;
      const answer = await request(rig.rust.url, "/api/bot-link/pair", { method: "DELETE", headers: phoneHeaders(phone.token) });
      assert.equal(answer.status, 200);
      await waitFor(async () => (await rig.status()).body.links?.[0]?.needsPairing === true, 30_000);
    });
  });
}

test("a real Node dialer keeps its link and retries when Rust cannot answer, and a dead link is not retried as paired", { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
  const rig = await dialRig(3);
  t.after(() => rig.close());
  rig.retarget("http://127.0.0.1:9");
  assert.equal((await rig.turnOn()).status, 200);
  await waitFor(async () => rig.calls.filter((call) => call.includes("environment")).length >= 3, 30_000);
  const status = (await rig.status()).body;
  assert.equal(status.links[0].needsPairing, false);
  assert.equal(status.links[0].online, false);
});

test("what is kept for a place stays bounded, a level is each place's own, and a loop of new sessions writes nothing", { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
  const rig = await rustOnly(3, 2);
  t.after(() => rig.close());
  const [a, b] = rig.tokens;
  const hello = (token, level) => syncOf(rig.rust.url, token, { fresh: true, ack: 0, frames: [], wait: 0 }, { "x-omb-bot-link": level });
  assert.equal((await hello(a, "3")).body.frames[0].frame.place.kind, "computer");
  assert.equal((await hello(b, "1")).body.frames[0].frame.place.kind, undefined, "one place's level is not another's");
  assert.equal((await syncOf(rig.rust.url, "omb_sess_unknown", { fresh: true, ack: 0, frames: [], wait: 0 }, { "x-omb-bot-link": "3" })).status, 401);

  const written = async () => (await Promise.all(["bot-link.json", "sessions.json"].map((name) => stat(join(rig.root, name))))).map((one) => one.mtimeMs);
  const before = await written();
  for (let n = 0; n < 200; n += 1) await hello(a, "3");
  assert.deepEqual(await written(), before, "sessions that start again write no file");

  for (let round = 0; round < 6; round += 1) {
    const frames = Array.from({ length: 500 }, (_, n) => HANDOFF(`bulk-${round}-${n}`));
    const answer = await syncOf(rig.rust.url, a, { ack: 0, frames, wait: 0 });
    assert.ok(answer.body.frames.length <= 500);
  }
  const rest = await syncOf(rig.rust.url, a, { ack: 0, frames: [], wait: 0 });
  assert.ok(rest.body.frames.length <= 500 && rest.body.frames[0].seq > 1000, "frames nobody collected were dropped, oldest first");
  const state = JSON.parse(await readFile(join(rig.root, "bot-link.json"), "utf8"));
  assert.ok(Object.keys(state.work).length <= 1000, `kept results stay within what Node keeps (${Object.keys(state.work).length})`);
});

for (const format of [2, 3]) {
  test(`a place unlinked and linked again hears nothing meant for its old session on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const live = await twin(format);
    t.after(() => live.close());
    await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
    const phones = await pairPhones(live.sides, live.owner, ["admin", "client"], "Admin phone");
    const first = await Promise.all(live.sides.map((side, i) => pairOne(side, phones[i], LAPTOP)));
    await Promise.all(live.sides.map((side, i) => syncOf(side.url, first[i], { fresh: true, ack: 0, frames: [HANDOFF("old")], wait: 0 })));
    await Promise.all(live.sides.map((side, i) => request(side.url, "/api/bot-link/pair", { method: "DELETE", headers: phoneHeaders(phones[i].token) })));
    const second = await Promise.all(live.sides.map((side, i) => pairOne(side, phones[i], LAPTOP)));
    const answers = await Promise.all(live.sides.map((side, i) => syncOf(side.url, second[i], { ack: 0, frames: [], wait: 0 })));
    assert.deepEqual(plain(answers[1]), plain(answers[0]));
    assert.deepEqual(answers[1].body.frames, [], "nothing of the old link crosses");
  });
}
