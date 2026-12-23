import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, mkdirSync, truncateSync, utimesSync, writeFileSync } from "node:fs";
import { copyFile, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import net from "node:net";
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

async function startNode(source, owner, seeded, env = {}, signIn, extra = [], prepare) {
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", ...env },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, copy) => {
      if (signIn) config.signIn = signIn;
      copyVerificationWorkspace(source, copy);
      copyFileSync(join(source, "environment-id"), join(copy, "environment-id"));
      for (const name of extra) copyFileSync(join(source, name), join(copy, name));
      prepare?.(copy);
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

async function twin(format, { files = {}, config = {}, prepare } = {}) {
  const root = await mkdtemp(join(tmpdir(), "omb-bot-link-local-"));
  const owner = randomBytes(32).toString("base64url");
  const seeded = await seedFixture(root, format);
  const environment = randomUUID();
  await writeFile(join(root, "environment-id"), environment);
  for (const [name, content] of Object.entries(files)) await writeFile(join(root, name), typeof content === "function" ? content(environment) : content);
  const node = await startNode(root, owner, seeded, {}, config.signIn, Object.keys(files), prepare);
  let rust;
  try {
    if (config.signIn) await writeFile(join(root, "config.json"), JSON.stringify({ signIn: config.signIn }));
    prepare?.(root);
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


const linkHeaders = (token, extra = {}) => ({ authorization: `Bearer ${token}`, "x-omb-bot-link": "3", ...extra });
const fileUrl = (base, { id = "h1", way = "sent", index = 0, name = "a.txt", ...more } = {}) => `${base}/api/bot-link/file?${new URLSearchParams({ id, way, index: String(index), name, ...more })}`;
const fileCall = async (base, token, options, query) => {
  const response = await fetch(fileUrl(base, query), { ...options, headers: { ...linkHeaders(token), ...options.headers }, signal: AbortSignal.timeout(60_000) });
  const text = await response.text();
  let body = text;
  try { body = JSON.parse(text); } catch { /* not JSON */ }
  return { status: response.status, body };
};
const syncOf = (url, token, body) => request(url, "/api/bot-link/sync", { method: "POST", headers: { "content-type": "application/json", ...linkHeaders(token) }, body: JSON.stringify(body) });
const HANDOFF = (id, extra = {}) => ({ t: "handoff", id, to: "nobody-here", from: { botId: "far-bot", name: "Far", threadId: "far-thread" }, thread: "t1", text: "do it", mode: "work", origin: { kind: "person" }, ...extra });
const spoolOf = async (dir) => (await tree(dir)).filter((path) => path.startsWith("bot-link-files"));

for (const format of [2, 3]) {
  test(`the file route keeps, probes, refuses and removes like pinned Node on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const live = await twin(format);
    t.after(() => live.close());
    await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
    const phones = await pairPhones(live.sides, live.owner, ["admin", "client"], "Admin phone");
    const tokens = [];
    for (const [i, side] of live.sides.entries()) {
      const answer = await request(side.url, "/api/bot-link/pair", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(phones[i].token) }, body: JSON.stringify({ computer: LAPTOP, name: "Desk", kind: "computer" }) });
      tokens.push(answer.body.token);
    }
    const both = (options, query) => Promise.all(live.sides.map((side, i) => fileCall(side.url, tokens[i], typeof options === "function" ? options() : options, query)));
    const same = async (what, options, query) => {
      const [theirs, ours] = await both(options, query);
      assert.deepEqual(ours, theirs, what);
      return ours;
    };
    const put = (bytes) => () => ({ method: "PUT", headers: { "content-type": "application/octet-stream" }, body: bytes });
    const probe = { method: "GET" };

    await t.test("what is asked must be said", async () => {
      for (const query of [{ id: "" }, { way: "other" }, { index: "1.5" }, { index: "abc" }, { name: "" }, { id: "x".repeat(201) }, { name: "n".repeat(256) }]) await same(JSON.stringify(query), probe, query);
      await same("a post", { method: "POST", body: "{}" }, {});
    });

    await t.test("bytes wait for a hand-off that has not come", async () => {
      assert.equal((await same("not yet held", probe, { probe: "1", bytes: "3" })).body.have, false);
      assert.equal((await same("put", put(Buffer.from("abc")), {})).body.ok, true);
      assert.equal((await same("held", probe, { probe: "1", bytes: "3" })).body.have, true);
      assert.equal((await same("another size", probe, { probe: "1", bytes: "4" })).body.have, false);
      assert.equal((await same("no size", probe, { probe: "1" })).body.have, false);
      await same("put again", put(Buffer.from("abcd")), {});
      await same("an odd name", put(Buffer.from("z")), { index: 1, name: "../../x y\\z.txt" });
      assert.deepEqual(await spoolOf(live.rust.dir), await spoolOf(live.node.dir), "the same folders and names");
      assert.ok((await spoolOf(live.rust.dir)).length >= 2);
    });

    await t.test("nothing is kept for another way, a bad index or nothing to give", async () => {
      await same("a result nobody waits for", put(Buffer.from("r")), { way: "returned" });
      await same("index 20", put(Buffer.from("r")), { index: 20 });
      await same("index -1", put(Buffer.from("r")), { index: -1 });
      await same("get", probe, {});
      await same("get returned", probe, { way: "returned" });
      assert.equal((await same("probe returned", probe, { way: "returned", probe: "1" })).body.have, true);
    });

    await t.test("a hand-off that comes is refused and its bytes go", async () => {
      await same("put before it", put(Buffer.from("before")), { id: "h2" });
      const frames = [HANDOFF("h2", { files: [{ name: "a.txt", mime: "text/plain", kind: "file", bytes: 6 }] })];
      const [theirs, ours] = await Promise.all(live.sides.map((side, i) => syncOf(side.url, tokens[i], { fresh: true, ack: 0, frames, wait: 0 })));
      assert.equal(ours.status, 200);
      const result = ours.body.frames.find((one) => one.frame.t === "result").frame;
      assert.deepEqual([result.ok, result.outcome], [false, "refused"]);
      let node = theirs;
      for (let tries = 0; tries < 60 && !node.body.frames.some((one) => one.frame.t === "result"); tries += 1) {
        node = await syncOf(live.node.url, tokens[0], { ack: 0, frames: [], wait: 500 });
      }
      assert.equal(node.body.frames.find((one) => one.frame.t === "result").frame.outcome, "refused");
      assert.equal((await same("probe after", probe, { id: "h2", probe: "1", bytes: "6" })).body.have, true);
      assert.deepEqual(await spoolOf(live.rust.dir), await spoolOf(live.node.dir));
      await same("put once it is known", put(Buffer.from("late")), { id: "h2" });
    });

    await t.test("an empty file is held for a probe that names no size", async () => {
      await same("put empty", put(Buffer.alloc(0)), { index: 3, name: "e.txt" });
      assert.equal((await same("no size", probe, { probe: "1", index: 3, name: "e.txt" })).body.have, true);
      assert.equal((await same("empty size", probe, { probe: "1", bytes: "", index: 3, name: "e.txt" })).body.have, true);
      assert.equal((await same("odd size", probe, { probe: "1", bytes: "x", index: 3, name: "e.txt" })).body.have, false);
      assert.deepEqual(await spoolOf(live.rust.dir), await spoolOf(live.node.dir));
    });

    await t.test("a client that hangs up halfway leaves no file", async () => {
      const query = new URLSearchParams({ id: "hang", way: "sent", index: "0", name: "h.bin" });
      const sockets = live.sides.map((side, i) => {
        const url = new URL(side.url);
        const socket = net.connect(Number(url.port), url.hostname);
        socket.on("error", () => {});
        socket.write(`PUT /api/bot-link/file?${query} HTTP/1.1\r\nHost: ${url.host}\r\nAuthorization: Bearer ${tokens[i]}\r\nx-omb-bot-link: 3\r\nContent-Type: application/octet-stream\r\nContent-Length: 1000\r\n\r\n0123456789`);
        return socket;
      });
      const held = (dir) => async () => (await spoolOf(dir)).some((path) => path.includes("h.bin"));
      await waitFor(async () => (await held(live.rust.dir)()) && (await held(live.node.dir)()), 10_000);
      for (const socket of sockets) socket.resetAndDestroy();
      await waitFor(async () => !(await held(live.rust.dir)()) && !(await held(live.node.dir)()), 10_000);
      assert.deepEqual(await spoolOf(live.rust.dir), await spoolOf(live.node.dir));
      assert.equal((await same("probe", probe, { id: "hang", probe: "1", bytes: "10", name: "h.bin" })).body.have, false);
    });

    await t.test("a file over 100 MB is refused and not kept", async () => {
      const big = Buffer.alloc(100 * 1024 * 1024 + 1, 1);
      await same("big", () => ({ method: "PUT", headers: { "content-type": "application/octet-stream" }, body: big }), { id: "big" });
      assert.deepEqual(await spoolOf(live.rust.dir), await spoolOf(live.node.dir));
    });

    await t.test("unlinking removes what waited", async () => {
      await Promise.all(live.sides.map((side, i) => request(side.url, "/api/bot-link/pair", { method: "DELETE", headers: phoneHeaders(phones[i].token) })));
      assert.deepEqual(await spoolOf(live.rust.dir), []);
      assert.deepEqual(await spoolOf(live.node.dir), []);
      await same("after", put(Buffer.from("x")), {});
    });
  });
}

for (const format of [2, 3]) {
  test(`a new session sweeps the spool like pinned Node on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const HOUR = 3_600_000, GIB = 1024 ** 3;
    const hex = (n) => String(n).repeat(32);
    const folders = [
      ["aaaaaaaa-" + hex(1), [["0-big", Math.round(1.2 * GIB)]], 2 * HOUR],
      ["aaaaaaaa-" + hex(2), [["0-big", Math.round(1.2 * GIB)]], HOUR],
      ["bbbbbbbb-" + hex(3), [["0-a", 5]], 72 * HOUR],
      ["bbbbbbbb-" + hex(4), [["0-a", 5]], 60_000],
      ["bbbbbbbb-" + hex(5), [], 60_000],
      ["bbbbbbbb-" + hex(6), [], 72 * HOUR],
    ];
    const prepare = (dir) => {
      const now = Date.now();
      for (const [name, files, age] of folders) {
        const way = join(dir, "bot-link-files", name, "sent");
        mkdirSync(way, { recursive: true });
        const at = new Date(now - age);
        for (const [file, size] of files) { writeFileSync(join(way, file), ""); truncateSync(join(way, file), size); utimesSync(join(way, file), at, at); }
        utimesSync(join(dir, "bot-link-files", name), at, at);
      }
    };
    const live = await twin(format, { prepare, files: { "bot-link.json": (environment) => JSON.stringify({ v: 2, role: "acceptor", self: { id: environment, name: "Desk" }, peers: { [PEER]: { place: { id: "computer-x", name: "Laptop" }, bots: [], seenAt: Date.now() } }, threads: {}, work: {} }) } });
    t.after(() => live.close());
    await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.rust.url) })).status === 200, 10_000);
    const phones = await pairPhones(live.sides, live.owner, ["admin"], "Admin phone");
    const tokens = [];
    for (const [i, side] of live.sides.entries()) {
      const answer = await request(side.url, "/api/bot-link/pair", { method: "POST", headers: { "content-type": "application/json", ...phoneHeaders(phones[i].token) }, body: JSON.stringify({ computer: LAPTOP, name: "Desk", kind: "computer" }) });
      tokens.push(answer.body.token);
    }
    const names = async (dir) => (await readdir(join(dir, "bot-link-files")).catch(() => [])).sort();
    assert.equal((await names(live.rust.dir)).length, 6, "the fixture is there");
    const answer = await syncOf(live.rust.url, tokens[1], { fresh: true, ack: 0, frames: [], wait: 0 });
    assert.equal(answer.status, 200);
    assert.deepEqual(await names(live.rust.dir), ["aaaaaaaa-" + hex(2), "bbbbbbbb-" + hex(4), "bbbbbbbb-" + hex(5)]);
    assert.deepEqual(await names(live.node.dir), await names(live.rust.dir), "pinned Node swept the same folders");
  });
}
