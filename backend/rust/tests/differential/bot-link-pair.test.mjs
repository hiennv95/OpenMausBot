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


const statusOf = async (url, options) => {
  const response = await fetch(url, { ...options, signal: AbortSignal.timeout(20_000) });
  const text = response.headers.get("content-type")?.includes("event-stream") ? "" : await response.text();
  await response.body?.cancel().catch(() => {});
  let body = null;
  try { body = text ? JSON.parse(text) : null; } catch { body = text; }
  return { status: response.status, body };
};
const SRC = fileURLToPath(new URL("../../src/", import.meta.url));
const secrets = ["token", "tokenHash"];
const redact = (value, seen = new Map()) => JSON.parse(JSON.stringify(stamp(value), (key, inner) => {
  if (key === "token" && typeof inner === "string") return "<token>";
  if ((key === "sessionId" || key === "id") && typeof inner === "string" && /^[0-9a-f-]{36}$/.test(inner)) return "<id>";
  if (key === "seenAt" && typeof inner === "number") return "<ms>";
  if (key === "session" && typeof inner === "string") return "<session>";
  return inner;
}));

async function declaredRoutes(dir = SRC) {
  const found = new Set();
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) { for (const route of await declaredRoutes(path)) found.add(route); continue; }
    if (!entry.name.endsWith(".rs")) continue;
    for (const match of (await readFile(path, "utf8")).matchAll(/\.route\(\s*"(\/[^"]*)"/g)) found.add(match[1]);
  }
  return [...found].sort();
}
const concrete = (route) => route.replace(/\{\*?[^}]+\}/g, "x");

const stateOf = async (dir) => JSON.parse(await readFile(join(dir, "bot-link.json"), "utf8"));
const gone = async (dir) => (await linkFiles(dir)).length === 0;

const pairBody = (computer, extra = {}) => ({ computer, name: "Desk", kind: "computer", ...extra });
const post = (live, headers, path, body, method = "POST") => Promise.all(live.sides.map((side, i) => request(side.url, path, {
  method, headers: { "content-type": "application/json", ...headers(side.url, i) }, body: body === undefined ? undefined : JSON.stringify(body),
})));

for (const format of [2, 3]) {
  test(`the accepting side of pairing keeps one record and ends sign-ins like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 900_000,
  }, async (t) => {
    const live = await twin(format);
    t.after(() => live.close());
    await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
    const phones = { admin: await pairPhones(live.sides, live.owner, ["admin", "client"], "Admin phone"), client: await pairPhones(live.sides, live.owner, ["client"], "Chat phone") };
    const admin = (url, i) => phoneHeaders(phones.admin[i].token);
    const desk = (url) => live.ownerHeaders(url);
    const same = async (what, theirs, ours) => assert.deepEqual(redact(ours), redact(theirs), what);
    const links = [];
    const status = async (what) => {
      const [theirs, ours] = await post(live, desk, "/api/bot-link", undefined, "GET");
      await same(`${what}: status`, theirs, ours);
      const state = [await stateOf(live.node.dir).catch(() => null), await stateOf(live.rust.dir).catch(() => null)];
      await same(`${what}: file`, state[0], state[1]);
      assert.equal(JSON.stringify(state[1]).includes("omb_sess_"), false, "the record holds no token");
    };

    await t.test("pairing is refused to everyone but an admin phone, writing nothing", async () => {
      const who = { "chat phone": (url, i) => phoneHeaders(phones.client[i].token), "desktop": desk, "nobody": () => ({}) };
      for (const [name, headers] of Object.entries(who)) {
        const [theirs, ours] = await post(live, headers, "/api/bot-link/pair", pairBody(LAPTOP));
        await same(name, theirs, ours);
      }
      for (const body of [{}, { computer: LAPTOP }, pairBody(LAPTOP, { kind: "other" }), pairBody(LAPTOP, { invite: true }), { computer: LAPTOP, name: "Desk" }]) {
        const [theirs, ours] = await post(live, admin, "/api/bot-link/pair", body);
        await same(JSON.stringify(body), theirs, ours);
      }
      assert.ok(await gone(live.node.dir) && await gone(live.rust.dir));
    });

    const tokens = [];
    await t.test("a phone pairs a computer and the record is the same", async () => {
      const [theirs, ours] = await post(live, admin, "/api/bot-link/pair", pairBody(LAPTOP));
      assert.equal(theirs.status, 200, JSON.stringify(theirs));
      await same("answer", theirs, ours);
      assert.match(ours.body.token, /^omb_sess_/);
      tokens.push([theirs.body.token, ours.body.token]);
      await status("one computer");
    });

    await t.test("pairing again replaces the sign-in and a second computer adds one", async () => {
      const [theirs, ours] = await post(live, admin, "/api/bot-link/pair", pairBody(LAPTOP, { name: "Desk 2" }));
      await same("again", theirs, ours);
      tokens.push([theirs.body.token, ours.body.token]);
      const [t2, o2] = await post(live, admin, "/api/bot-link/pair", pairBody(GARAGE, { kind: "server" }));
      await same("second", t2, o2);
      tokens.push([t2.body.token, o2.body.token]);
      await status("two computers");
      const [old, now] = await Promise.all(live.sides.map((side, i) => request(side.url, "/api/bot-link/sync", {
        method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(tokens[0][i]) }, body: JSON.stringify({ ack: 0, frames: [], wait: 0 }),
      })));
      assert.equal(now.status, old.status, "a replaced sign-in ends the same way");
    });

    await t.test("the link's sign-in reaches only sync and file, on every route", async () => {
      const routes = await declaredRoutes();
      assert.ok(routes.length > 90, `routes found: ${routes.length}`);
      const methods = ["GET", "POST", "PUT", "PATCH", "DELETE"];
      const refused = "This sign-in is only for the link between a computer and its Cloud.";
      const allowed = (method, path) => (path === "/api/bot-link/sync" && method === "POST") || (path === "/api/bot-link/file" && (method === "GET" || method === "PUT"));
      const [link] = [1].map(() => tokens[2]);
      const loose = [];
      const invite = await request(live.rust.url, "/api/auth/pairing", { method: "POST", headers: { "content-type": "application/json", ...live.ownerHeaders(live.rust.url) }, body: JSON.stringify({ scopes: ["client"] }) });
      const cookied = await fetch(`${live.rust.url}/api/auth/pair`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ code: invite.body.code, label: "Browser", cookie: true, attemptId: randomUUID() }) });
      const cookieName = (cookied.headers.getSetCookie()[0] ?? "").split("=")[0];
      assert.match(cookieName, /^omb_session_/);
      const ways = {
        "a bearer": () => phoneHeaders(link[1]),
        "a bearer from the companion": () => ({ ...phoneHeaders(link[1]), "x-openmausbot-companion": "1" }),
        "a cookie": () => ({ cookie: `${cookieName}=${link[1]}` }),
        "a ticket in the address only": () => ({}),
      };
      for (const route of routes) {
        const path = concrete(route);
        for (const method of methods) {
          if (allowed(method, path)) continue;
          for (const [way, headers] of Object.entries(ways)) {
            for (const query of way === "a ticket in the address only" ? [`?ticket=${link[1]}&token=${link[1]}&access_token=${link[1]}`] : ["", `?ticket=${link[1]}&token=${link[1]}&access_token=${link[1]}`]) {
              const response = await statusOf(live.rust.url + path + query, {
                method, headers: { "content-type": "application/json", ...headers(), ...(path.includes("events") ? { accept: "text/event-stream" } : {}) }, body: method === "GET" ? undefined : "{}",
              });
              const bare = way === "a ticket in the address only" ? await statusOf(live.rust.url + path, { method, headers: { "content-type": "application/json" }, body: method === "GET" ? undefined : "{}" }) : null;
              const asked = bare ? response.status === bare.status || [400, 401, 403].includes(response.status) : response.status === 403 && response.body?.error === refused;
              if (!asked) loose.push(`${method} ${path}${query ? " (ticket in the address)" : ""} by ${way} -> ${response.status} ${JSON.stringify(response.body)}`);
            }
          }
        }
      }
      assert.deepEqual(loose, []);
      const [theirs, ours] = await Promise.all(live.sides.map((side, i) => request(side.url, "/api/bots?messages=0", { headers: phoneHeaders(tokens[2][i]) })));
      assert.equal(theirs.status, 403);
      await same("Node says the same", theirs, ours);
    });

    await t.test("a link asking to exchange is served, and a body Node refuses is refused alike", async () => {
      const asked = await Promise.all(live.sides.map((side, i) => request(side.url, "/api/bot-link/sync", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(tokens[2][i]) }, body: JSON.stringify({ fresh: true, ack: 0, frames: [], wait: 0 }) })));
      assert.equal(asked[1].status, 200);
      assert.equal(asked[1].body.frames[0].frame.t, "hello");
      assert.equal(asked[0].body.frames[0].frame.t, "hello");
      for (const bad of [{}, { ack: -1, frames: [], wait: 0 }, { ack: 0, frames: [], wait: 25001 }, { ack: 0, frames: [], wait: 0, more: 1 }]) {
        const [theirs, ours] = await Promise.all(live.sides.map((side, i) => request(side.url, "/api/bot-link/sync", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(tokens[2][i]) }, body: JSON.stringify(bad) })));
        await same(JSON.stringify(bad), theirs, ours);
      }
    });

    await t.test("unlinking one computer ends its sign-in only, unlinking all removes the record", async () => {
      const [theirs, ours] = await post(live, admin, "/api/bot-link/pair?computer=" + LAPTOP.id, undefined, "DELETE");
      await same("one", theirs, ours);
      await status("one left");
      const ended = await Promise.all(live.sides.map((side, i) => request(side.url, "/api/bot-link/sync", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(tokens[1][i]) }, body: JSON.stringify({ ack: 0, frames: [], wait: 0 }) })));
      await same("the unlinked sign-in", ended[0], ended[1]);
      const [t2, o2] = await post(live, admin, "/api/bot-link/pair", undefined, "DELETE");
      await same("all", t2, o2);
      await status("none left");
      assert.ok(await gone(live.node.dir) && await gone(live.rust.dir));
      const [after, rust] = await Promise.all(live.sides.map((side, i) => request(side.url, "/api/bot-link/sync", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(tokens[2][i]) }, body: JSON.stringify({ ack: 0, frames: [], wait: 0 }) })));
      await same("the last sign-in", after, rust);
    });

    await t.test("ten computers fit and the eleventh is refused", async () => {
      for (let n = 0; n < 10; n += 1) {
        const [theirs, ours] = await post(live, admin, "/api/bot-link/pair", pairBody({ id: `computer-${n}`, name: `Computer ${n}` }, { kind: "server" }));
        await same(`place ${n}`, theirs, ours);
      }
      const [theirs, ours] = await post(live, admin, "/api/bot-link/pair", pairBody({ id: "computer-10", name: "Computer 10" }, { kind: "server" }));
      await same("the eleventh", theirs, ours);
      await status("full");
    });

    await t.test("a second admin ends every link at the next ask, like Node", async () => {
      await pairPhones(live.sides, live.owner, ["admin", "client"], "Second admin");
      const [theirs, ours] = await post(live, admin, "/api/bot-link/pair", pairBody({ id: "computer-x", name: "X" }));
      await same("pair", theirs, ours);
      await status("after the second admin");
    });

    await t.test("no token reaches the logs", async () => {
      const text = Buffer.concat(live.rust.err).toString();
      for (const [, mine] of tokens) assert.equal(text.includes(mine), false);
    });
  });
}

for (const format of [2, 3]) {
  test(`each side reopens the other's link on format ${format}`, {
    skip: process.platform === "win32", timeout: 900_000,
  }, async (t) => {
    const first = await twin(format);
    t.after(() => first.close());
    await waitFor(async () => (await request(first.rust.url, "/api/bots?messages=0", { headers: first.ownerHeaders(first.rust.url) })).status === 200, 10_000);
    const phones = await pairPhones(first.sides, first.owner, ["admin", "client"], "Admin phone");
    const paired = await Promise.all(first.sides.map((side, i) => request(side.url, "/api/bot-link/pair", {
      method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(phones[i].token) }, body: JSON.stringify(pairBody(LAPTOP)),
    })));
    assert.deepEqual(paired.map((answer) => answer.status), [200, 200]);
    const carried = async (from) => {
      const name = (await readdir(from.dir)).find((entry) => entry === "bot-link.json");
      assert.ok(name, "the record is there");
      return { "bot-link.json": await readFile(join(from.dir, "bot-link.json")), "sessions.json": await readFile(join(from.dir, "sessions.json")) };
    };
    for (const [writer, index] of [["Rust", 1], ["Node", 0]]) {
      await t.test(`both open the record ${writer} wrote`, async (t) => {
        const files = await carried(first.sides[index]);
        const second = await twin(format, { files: Object.fromEntries(Object.entries(files).map(([name, bytes]) => [name, name === "bot-link.json" ? (environment) => JSON.stringify({ ...JSON.parse(bytes), self: { ...JSON.parse(bytes).self, id: environment } }) : () => bytes])) });
        t.after(() => second.close());
        await waitFor(async () => (await request(second.rust.url, "/api/bots?messages=0", { headers: second.ownerHeaders(second.rust.url) })).status === 200, 10_000);
        const [theirs, ours] = await Promise.all(second.sides.map((side) => request(side.url, "/api/bot-link", { headers: second.ownerHeaders(side.url) })));
        assert.deepEqual(redact(ours), redact(theirs));
        assert.equal(theirs.body.on, true);
        const asked = await request(second.rust.url, "/api/bot-link/sync", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(paired[index].body.token) }, body: JSON.stringify({ ack: 0, frames: [], wait: 0 }) });
        assert.equal(asked.status, 200, "the sign-in still belongs to the link");
        const node = await request(second.node.url, "/api/bot-link/sync", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(paired[index].body.token) }, body: JSON.stringify({ ack: 0, frames: [], wait: 0 }) });
        assert.equal(node.status, 200, JSON.stringify(node));
      });
    }
  });
}

test("a restart keeps the link and its sign-in", { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
  const live = await twin(3);
  t.after(() => live.close());
  await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
  const phone = (await pairPhones([live.rust], live.owner, ["admin", "client"], "Admin phone"))[0];
  const paired = await request(live.rust.url, "/api/bot-link/pair", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(phone.token) }, body: JSON.stringify(pairBody(LAPTOP)) });
  assert.equal(paired.status, 200);
  await waitForExit(live.rust.child, { signal: "SIGTERM" });
  live.rust.lines.close();
  live.rust = await startRust(live.root, live.owner);
  live.sides[1] = live.rust;
  t.after(async () => { await waitForExit(live.rust.child, { signal: "SIGTERM" }); live.rust.lines.close(); });
  const asked = await request(live.rust.url, "/api/bot-link/sync", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(paired.body.token) }, body: JSON.stringify({ ack: 0, frames: [], wait: 0 }) });
  assert.equal(asked.status, 200);
  const on = await request(live.rust.url, "/api/bot-link", { headers: live.ownerHeaders(live.rust.url) });
  assert.equal(on.body.on, true);
});

test("a record Rust cannot read is never written over", { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
  for (const [label, content] of [["not JSON", "{"], ["another version", JSON.stringify({ v: 3, role: "acceptor" })]]) {
    await t.test(label, async (t) => {
      const live = await twin(3, { files: { "bot-link.json": content } });
      t.after(() => live.close());
      await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
      const phone = (await pairPhones([live.rust], live.owner, ["admin", "client"], "Admin phone"))[0];
      const answer = await request(live.rust.url, "/api/bot-link/pair", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(phone.token) }, body: JSON.stringify(pairBody(LAPTOP)) });
      assert.equal(answer.status, 501);
      assert.equal(await readFile(join(live.rust.dir, "bot-link.json"), "utf8"), content);
    });
  }
});

const sha = (text) => createHash("sha256").update(text).digest("hex");
const linkRecord = (environment, peers, work = {}) => ({ v: 2, role: "acceptor", self: { id: environment, name: "Desk" }, peers, threads: {}, work });
const peerOf = (place, sessionId) => ({ place, bots: [], sessionId, seenAt: Date.now() });
const keyOf = (id) => sha(id).slice(0, 8);
const refusedWork = (peer, extra = {}) => ({ peer, root: "link-x", from: "Far", at: Date.now(), ...extra });

for (const format of [2, 3]) {
  test(`unlinking a place whose work is kept or still running, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const a = { id: "computer-a", name: "A" }, b = { id: "computer-b", name: "B" };
    const done = { ok: false, outcome: "refused", text: "no" };
    for (const [label, work, ends] of [
      ["only results that are kept", (peer) => ({ w1: refusedWork(peer, { done }), w2: refusedWork(peer, { done, ackedAt: Date.now() }) }), true],
      ["work that has not ended", (peer) => ({ w1: refusedWork(peer, { done }), w2: refusedWork(peer) }), false],
    ]) {
      await t.test(label, async () => {
        const files = { "bot-link.json": (environment) => JSON.stringify(linkRecord(environment, { [keyOf(a.id)]: peerOf(a, "s-a"), [keyOf(b.id)]: peerOf(b, "s-b") }, work(keyOf(a.id)))) };
        const live = await twin(format, { files });
        try {
          await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
          const phones = await pairPhones(live.sides, live.owner, ["admin", "client"], "Admin phone");
          const before = await readFile(join(live.rust.dir, "bot-link.json"), "utf8");
          const [theirs, ours] = await Promise.all(live.sides.map((side, i) => request(side.url, `/api/bot-link/pair?computer=${a.id}`, { method: "DELETE", headers: phoneHeaders(phones[i].token) })));
          if (ends) {
            assert.deepEqual(redact(ours), redact(theirs));
            assert.deepEqual(redact(await stateOf(live.rust.dir)), redact(await stateOf(live.node.dir)), "the work rows are kept as Node keeps them");
            assert.deepEqual(Object.keys((await stateOf(live.rust.dir)).peers), [keyOf(b.id)]);
          } else {
            assert.equal(ours.status, 501, JSON.stringify(ours));
            assert.equal(await readFile(join(live.rust.dir, "bot-link.json"), "utf8"), before, "nothing was written");
          }
        } finally { await live.close(); }
      });
    }
  });
}

test("a link sign-in no record names reaches nothing, and a second admin ends the links at the next ask", { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
  const orphan = "omb_sess_orphan0000000000000000000000000000000000000";
  const sessions = () => JSON.stringify({ version: 1, sessions: [{ id: randomUUID(), label: "Bot link · Old", scopes: ["admin", "client"], tokenHash: sha(orphan), createdAt: Date.now(), lastSeenAt: Date.now(), expiresAt: Date.now() + 86_400_000, userId: "bot-link:computer-old" }], ended: [], removedInstallations: [] });
  const files = { "sessions.json": sessions, "bot-link.json": (environment) => JSON.stringify(linkRecord(environment, { [keyOf("computer-a")]: peerOf({ id: "computer-a", name: "A" }, "s-a") })) };
  const live = await twin(3, { files });
  t.after(() => live.close());
  await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
  const asked = await Promise.all(live.sides.map((side) => syncPlain(side.url, orphan)));
  assert.deepEqual(redact(asked[1]), redact(asked[0]));
  assert.equal(asked[1].status, 403);
  const elsewhere = await Promise.all(live.sides.map((side) => request(side.url, "/api/bots?messages=0", { headers: phoneHeaders(orphan) })));
  assert.deepEqual(elsewhere[1], elsewhere[0]);
  assert.equal(elsewhere[1].status, 403);

});

const SHARED = [
  ["two admins", { admins: ["a@example.test", "b@example.test"] }, {}],
  ["a member", { members: ["member@example.test"] }, {}],
  ["a guest", undefined, { guest: true }],
];
for (const [label, signIn, { guest }] of SHARED) {
  test(`a place that became shared ends every link at the next ask, like Node: ${label}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const token = "omb_sess_linked0000000000000000000000000000000000000";
    const now = Date.now();
    const link = { id: randomUUID(), label: "Bot link · A", scopes: ["admin", "client"], tokenHash: sha(token), createdAt: now, lastSeenAt: now, expiresAt: now + 86_400_000, userId: "bot-link:computer-a" };
    const people = guest ? [{ id: randomUUID(), label: "Guest", scopes: ["client"], tokenHash: sha("omb_sess_guest"), createdAt: now, lastSeenAt: now, expiresAt: now + 86_400_000, deviceKind: "laptop", audience: "guest" }] : [];
    const files = {
      "sessions.json": JSON.stringify({ version: 1, sessions: [link, ...people], ended: [], removedInstallations: [] }),
      "bot-link.json": (environment) => JSON.stringify(linkRecord(environment, { [keyOf("computer-a")]: peerOf({ id: "computer-a", name: "A" }, link.id) })),
    };
    const live = await twin(3, { files, config: { signIn } });
    t.after(() => live.close());
    await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
    const answers = await Promise.all(live.sides.map((side) => syncPlain(side.url, token)));
    assert.deepEqual(redact(answers[1]), redact(answers[0]));
    assert.equal(answers[1].status, 403, JSON.stringify(answers[1]));
    const left = await Promise.all(live.sides.map((side) => stateOf(side.dir).then(() => "kept", () => "gone")));
    assert.deepEqual(left, ["gone", "gone"]);
    const again = await Promise.all(live.sides.map((side) => syncPlain(side.url, token)));
    assert.deepEqual(redact(again[1]), redact(again[0]));
  });
}

const syncPlain = (url, token) => request(url, "/api/bot-link/sync", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(token) }, body: JSON.stringify({ ack: 0, frames: [], wait: 0 }) });
