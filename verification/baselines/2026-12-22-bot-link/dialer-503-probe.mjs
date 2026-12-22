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
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../server/testing/cleanup.ts";
import { openSse } from "../../../server/testing/sse.ts";
import { waitFor } from "../../../companion/test/e2e/wait.ts";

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


test("a real pinned Node dialer keeps its link and asks again while Rust answers 503", { timeout: 300_000 }, async (t) => {
  const rig = await dialRig(3);
  t.after(() => rig.close());
  assert.equal((await rig.turnOn()).status, 200);
  await waitFor(async () => rig.calls.filter((call) => call === "POST /api/bot-link/sync").length >= 3, 40_000);
  const status = (await rig.status()).body;
  console.log(JSON.stringify({ calls: rig.calls, link: status.links[0] }));
  assert.equal(status.on, true);
  assert.equal(status.links[0].needsPairing, false);
  assert.equal(status.links[0].online, false);
});
