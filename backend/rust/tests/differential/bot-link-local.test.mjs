import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync } from "node:fs";
import { mkdtemp, readFile, readdir, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);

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
    stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", ...env },
  });
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const lines = createInterface({ input: child.stdout });
  const [line] = await once(lines, "line", { signal: AbortSignal.timeout(15_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  return { child, lines, url: line.split(" ").at(-1), dir: root };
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

const REQUESTS = [
  ["GET", "/api/bot-link"],
  ["POST", "/api/bot-link", {}],
  ["DELETE", "/api/bot-link"],
  ["PUT", "/api/bot-link", "not json"],
  ["PUT", "/api/bot-link", ""],
  ["PUT", "/api/bot-link", []],
  ["PUT", "/api/bot-link", {}],
  ["PUT", "/api/bot-link", { on: false }],
  ["PUT", "/api/bot-link", { on: false, peer: "cloud" }],
  ["PUT", "/api/bot-link", { on: false, peer: PEER }],
  ["PUT", "/api/bot-link", { on: false, peer: `s${PEER}` }],
  ["PUT", "/api/bot-link", { on: false, peer: "nothex00" }],
  ["PUT", "/api/bot-link", { on: false, extra: 1 }],
  ["PUT", "/api/bot-link", { tunnel: "up", peer: PEER }],
  ["PUT", "/api/bot-link", { tunnel: "down", peer: `s${PEER}` }],
  ["PUT", "/api/bot-link", { tunnel: "sideways", peer: PEER }],
  ["PUT", "/api/bot-link", { cloud: "asleep", origin: CLOUD_URL }],
  ["PUT", "/api/bot-link", { cloud: "awake", origin: CLOUD_URL }],
  ["PUT", "/api/bot-link", { cloud: "awake", origin: "ftp://cloud.test" }],
  ["PUT", "/api/bot-link", { cloud: "asleep", origin: `${CLOUD_URL}/path` }],
  ["PUT", "/api/bot-link", { on: true, origin: "http://cloud.example.test", token: "t".repeat(20), name: "Desk", cloud: { id: "cloud-1", name: "Cloud" } }],
  ["PUT", "/api/bot-link", { on: true, origin: CLOUD_URL, token: "short", name: "Desk", cloud: { id: "cloud-1", name: "Cloud" } }],
  ["PUT", "/api/bot-link", { on: true, kind: "server", origin: "http://cloud.example.test", token: "t".repeat(20), name: "Desk", peer: { id: "server-1", name: "Garage" }, environmentId: "server-1" }],
  ["PUT", "/api/bot-link", { on: true, kind: "server", origin: "https://garage.example.test", token: "t".repeat(20), name: "Desk", peer: { id: "server-1", name: "Garage" }, environmentId: "server-2" }],
  ["PUT", "/api/bot-link", { on: true, kind: "server", origin: "https://garage.example.test", token: "t".repeat(20), name: "Desk", peer: { id: "server-1", name: "Garage" }, environmentId: "server-1", via: "tunnel" }],
  ["PUT", "/api/bot-link", { on: true, origin: "http://cloud.example.test", token: "t".repeat(20), name: "\u{1F600}".repeat(120), cloud: { id: "cloud-1", name: "Cloud" } }],
  ["PUT", "/api/bot-link", { on: true, origin: "http://cloud.example.test", token: "t".repeat(20), name: "\u{1F600}".repeat(121), cloud: { id: "cloud-1", name: "Cloud" } }],
  ["PUT", "/api/bot-link", { on: true, origin: "http://cloud.example.test", token: "t".repeat(20), name: "Desk", cloud: { id: "\u{1F600}".repeat(200), name: "Cloud" } }],
  ["PUT", "/api/bot-link", { on: true, origin: "http://cloud.example.test", token: "t".repeat(20), name: "Desk", cloud: { id: "\u{1F600}".repeat(201), name: "Cloud" } }],
  ["GET", "/api/bot-link/bots"],
  ["POST", "/api/bot-link/bots", {}],
  ["GET", "/api/bot-link/commands"],
  ["PUT", "/api/bot-link/commands", { peer: PEER, on: true }],
  ["POST", "/api/bot-link/commands", {}],
  ["GET", "/api/bot-link/dial"],
  ["PUT", "/api/bot-link/dial", { on: false }],
  ["POST", "/api/bot-link/dial", {}],
  ["GET", "/api/bot-link/pair"],
  ["PUT", "/api/bot-link/pair", {}],
  ["DELETE", "/api/bot-link/pair"],
  ["DELETE", `/api/bot-link/pair?computer=${PEER}`],
  ["POST", "/api/bot-link/pair", "not json"],
  ["POST", "/api/bot-link/pair", {}],
  ["POST", "/api/bot-link/pair", { computer: { id: "computer-x", name: "Laptop" }, name: "Desk" }],
  ["POST", "/api/bot-link/pair", { computer: { id: "computer-x", name: "Laptop" }, name: "Desk", kind: "laptop" }],
  ["POST", "/api/bot-link/pair", { computer: { id: "computer-x", name: "Laptop" }, name: "Desk", kind: "server", invite: true }],
  ["POST", "/api/bot-link/pair", { computer: { id: "computer-x", name: "Laptop" }, name: "Desk", kind: "computer", extra: 1 }],
  ["GET", "/api/bot-link/sync"],
  ["POST", "/api/bot-link/sync", { ack: 0, frames: [], wait: 0 }],
  ["POST", "/api/bot-link/sync", "not json"],
  ["GET", "/api/bot-link/file?id=a&way=sent&index=0&name=x"],
  ["PUT", "/api/bot-link/file?id=a&way=sent&index=0&name=x", "bytes"],
  ["GET", "/api/bot-link/file"],
  ["GET", "/api/bot-link/nope"],
  ["PUT", "/api/bot-link", "x".repeat(17 * 1024)],
  ["PUT", "/api/bot-link", " "],
  ["POST", "/api/bot-link/pair", "x".repeat(17 * 1024)],
];

const PAIR = ["POST", "/api/bot-link/pair", { computer: { id: "computer-x", name: "Laptop" }, name: "Desk", kind: "computer" }];
const WHO_ASKS = [
  ["GET", "/api/bot-link"],
  ["PUT", "/api/bot-link", { on: false }],
  ["DELETE", "/api/bot-link/pair"],
  ["POST", "/api/bot-link/pair", { computer: { id: "computer-x", name: "Laptop" }, name: "Desk" }],
  ["POST", "/api/bot-link/pair", { computer: { id: "computer-x", name: "Laptop" }, name: "Desk", kind: "server", invite: true }],
  ["GET", "/api/bot-link/bots"],
  ["POST", "/api/bot-link/sync", { ack: 0, frames: [], wait: 0 }],
  ["GET", "/api/bot-link/commands"],
  ["GET", "/api/bot-link/dial"],
];
const SIGN_INS = [
  ["nobody on the list", undefined, true],
  ["one admin named by address", { admins: ["owner@example.test"] }, true],
  ["a member", { members: ["member@example.test"] }, false],
  ["two admins", { admins: ["a@example.test", "b@example.test"] }, false],
  ["an @domain admin", { admins: ["@example.test"] }, false],
  ["one admin and a member", { admins: ["owner@example.test"], members: ["member@example.test"] }, false],
];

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

for (const format of [2, 3]) {
  test(`every bot-link route that needs no other place answers like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 900_000,
  }, async (t) => {
    const live = await twin(format);
    t.after(() => live.close());
    await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
    const phones = { admin: await pairPhones(live.sides, live.owner, ["admin", "client"], "Admin phone"), client: await pairPhones(live.sides, live.owner, ["client"], "Chat phone") };
    const who = callers(live, phones);
    for (const [name, headers] of Object.entries(who)) {
      await t.test(name, async () => {
        const { different } = await ask(live, REQUESTS, headers);
        assert.deepEqual(different, []);
      });
    }
    await t.test("a revoked phone", async () => {
      const [theirs, ours] = await Promise.all(live.sides.map((side, i) => request(side.url, `/api/auth/sessions/${phones.admin[i].id}`, { method: "DELETE", headers: live.ownerHeaders(side.url) })));
      assert.deepEqual(ours, theirs);
      const { different } = await ask(live, REQUESTS, who["an admin phone"]);
      assert.deepEqual(different, []);
    });
    await t.test("nothing was written by either", async () => {
      assert.deepEqual(await linkFiles(live.node.dir), []);
      assert.deepEqual(await linkFiles(live.rust.dir), []);
    });
  });
}

for (const format of [2, 3]) {
  test(`who may ask the link follows who signs in here, like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 900_000,
  }, async (t) => {
    for (const [label, signIn, one] of SIGN_INS) {
      await t.test(label, async () => {
        const live = await twin(format, { config: { signIn } });
        try {
          await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
          const phones = { admin: await pairPhones(live.sides, live.owner, ["admin", "client"], "Admin phone"), client: await pairPhones(live.sides, live.owner, ["client"], "Chat phone") };
          const who = callers(live, phones);
          for (const name of ["desktop owner", "an admin phone", "a chat-only phone"]) {
            const { different } = await ask(live, one ? WHO_ASKS : [...WHO_ASKS, PAIR], who[name]);
            assert.deepEqual(different, [], name);
          }
        } finally { await live.close(); }
      });
    }
    await t.test("a guest who may sign in", async () => {
      const now = Date.now();
      const guest = { id: randomUUID(), label: "Guest", scopes: ["client"], tokenHash: createHash("sha256").update("omb_sess_guest").digest("hex"), createdAt: now, lastSeenAt: now, expiresAt: now + 86_400_000, deviceKind: "laptop", audience: "guest" };
      const live = await twin(format, { files: { "sessions.json": JSON.stringify({ version: 1, sessions: [guest], ended: [], removedInstallations: [] }) } });
      try {
        await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
        const [theirs, ours] = await Promise.all(live.sides.map((side) => request(side.url, "/.well-known/openmausbot/environment", { headers: live.ownerHeaders(side.url) })));
        assert.equal(theirs.body.capabilities.botLink, undefined, JSON.stringify(theirs.body.capabilities));
        assert.equal(ours.body.capabilities.botLink, undefined);
        const phones = { admin: await pairPhones(live.sides, live.owner, ["admin", "client"], "Admin phone") };
        const who = callers(live, { admin: phones.admin, client: phones.admin });
        for (const name of ["desktop owner", "an admin phone"]) {
          const { different, answers } = await ask(live, [...WHO_ASKS, PAIR], who[name]);
          assert.deepEqual(different, [], name);
          if (name === "an admin phone") assert.equal(answers.find((one) => one.raw?.includes('"kind":"computer"')).theirs.status, 403);
        }
      } finally { await live.close(); }
    });
  });
}

const ended = (at, origin = CLOUD_URL) => ({ origin, token: "t".repeat(24), at });
const record = (environment, extra = {}) => ({ v: 2, role: "acceptor", self: { id: environment, name: "Desk" }, peers: { [PEER]: { place: { id: "computer-x", name: "Laptop" }, bots: [], seenAt: Date.now() } }, threads: {}, work: {}, ...extra });
const AWAKE = ["PUT", "/api/bot-link", { cloud: "awake", origin: CLOUD_URL, heardAt: 1 }];
const AWAKE_ELSEWHERE = ["PUT", "/api/bot-link", { cloud: "awake", origin: "http://127.0.0.1:10", heardAt: 1 }];

const RECORDS = [
  ["no record", {}, "off"],
  ["a record that is not JSON", { "bot-link.json": "{ not json" }, "off"],
  ["a record of another version", { "bot-link.json": JSON.stringify({ v: 1, role: "dialer" }) }, "off"],
  ["a record another place wrote", { "bot-link.json": (environment) => JSON.stringify(record(`${environment}-other`)) }, "off"],
  ["a record of this place's own link", { "bot-link.json": (environment) => JSON.stringify(record(environment)) }, "served"],
  ["a record of a link this place asks for", { "bot-link.json": (environment) => JSON.stringify(record(environment, { role: "dialer", origin: CLOUD_URL, token: "t".repeat(24) })) }, "linked"],
  ["an ended link not yet told", { "bot-link-ended.json": () => JSON.stringify([ended(Date.now()), ended(Date.now(), "https://other.example.test")]) }, "ended"],
  ["an ended link past the link's term", { "bot-link-ended.json": () => JSON.stringify([ended(Date.now() - 31 * 86_400_000)]) }, "ended"],
  ["more than ten ended links", { "bot-link-ended.json": () => JSON.stringify(Array.from({ length: 11 }, () => ended(Date.now()))) }, "ended"],
  ["an ended list that is not one", { "bot-link-ended.json": () => JSON.stringify([ended(Date.now()), { origin: 1 }]) }, "ended"],
  ["an ended file that is not JSON", { "bot-link-ended.json": "[" }, "ended"],
];

for (const format of [2, 3]) {
  test(`what the link keeps on disk is read like pinned Node and never rewritten, format ${format}`, {
    skip: process.platform === "win32", timeout: 900_000,
  }, async (t) => {
    for (const [label, files, kind] of RECORDS) {
      await t.test(label, async () => {
        const live = await twin(format, { files });
        try {
          await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
          const written = Object.fromEntries(await Promise.all(Object.keys(files).map(async (name) => [name, await readFile(join(live.root, name), "utf8")])));
          const asked = (requests) => ask(live, requests, (url) => live.ownerHeaders(url));
          if (kind === "served") {
            const [theirs, ours] = await Promise.all(live.sides.map((side) => request(side.url, "/api/bot-link", { headers: live.ownerHeaders(side.url) })));
            assert.equal(theirs.body.on, true, JSON.stringify(theirs));
            assert.deepEqual(ours, theirs);
          } else if (kind === "linked") {
            const [theirs, ours] = await Promise.all(live.sides.map((side) => request(side.url, "/api/bot-link", { headers: live.ownerHeaders(side.url) })));
            assert.equal(theirs.body.on, true, JSON.stringify(theirs));
            assert.equal(ours.status, 501, JSON.stringify(ours));
            for (const [method, path, body] of REQUESTS.filter(([, path]) => !/dial|commands|nope|pair|sync|file/.test(path))) {
              const raw = encode(body);
              const answer = await request(live.rust.url, path, { method, headers: { "content-type": "application/json", ...live.ownerHeaders(live.rust.url) }, body: raw });
              assert.equal(answer.status, 501, `${method} ${path} ${JSON.stringify(answer)}`);
            }
          } else {
            const { different } = await asked(kind === "ended" ? [...REQUESTS, AWAKE_ELSEWHERE] : REQUESTS);
            assert.deepEqual(different, []);
          }
          if (kind === "ended" && label === "an ended link not yet told") {
            const [theirs, ours] = await Promise.all(live.sides.map((side) => request(side.url, "/api/bot-link", { headers: live.ownerHeaders(side.url) })));
            assert.deepEqual(theirs.body, { on: false, ended: [CLOUD_URL, "https://other.example.test"] });
            assert.deepEqual(ours, theirs);
            const word = (side, body) => request(side.url, AWAKE[1], { method: "PUT", headers: { "content-type": "application/json", ...live.ownerHeaders(side.url) }, body: JSON.stringify(body) });
            const [heardTheirs, heardOurs] = await Promise.all(live.sides.map((side) => word(side, AWAKE[2])));
            assert.deepEqual(heardOurs, heardTheirs, "an address that cannot be reached keeps what it was told");
          }
          for (const [name, content] of Object.entries(written)) assert.equal(await readFile(join(live.rust.dir, name), "utf8"), content, name);
          assert.deepEqual((await linkFiles(live.rust.dir)).sort(), Object.keys(files).sort());
        } finally { await live.close(); }
      });
    }
  });
}
