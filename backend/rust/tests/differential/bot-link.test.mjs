import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync } from "node:fs";
import { copyFile, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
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

async function startRust(root, owner) {
  const child = spawn(binary, [], {
    stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" },
  });
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const lines = createInterface({ input: child.stdout });
  const [line] = await once(lines, "line", { signal: AbortSignal.timeout(15_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  return { child, lines, url: line.split(" ").at(-1), dir: root };
}

async function startNode(source, owner, seeded, signIn) {
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, copy) => {
      if (signIn) config.signIn = signIn;
      copyVerificationWorkspace(source, copy);
      copyFileSync(join(source, "environment-id"), join(copy, "environment-id"));
    }, { starter: seeded.starter, members: [seeded.starter, ...Object.values(seeded.bots)] });
  await copyFile(join(source, "bot-arrivals.json"), join(node.info.dataDir, "bot-arrivals.json")).catch((error) => {
    if (error.code !== "ENOENT") throw error;
  });
  return { node, url: node.info.url, dir: node.info.dataDir };
}

const phoneHeaders = (token) => ({ authorization: `Bearer ${token}` });

for (const format of [2, 3]) {
  test(`a paired phone holds, advances and releases a bot move like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 600_000,
  }, async (t) => {
    const root = await mkdtemp(join(tmpdir(), "omb-bot-link-phone-"));
    const owner = randomBytes(32).toString("base64url");
    const live = { node: null, rust: null };
    const nodes = [];
    t.after(async () => {
      if (live.rust) { await waitForExit(live.rust.child, { signal: "SIGTERM" }); live.rust.lines.close(); }
      for (const started of nodes) await started.node.close();
      await removeTempDir(root);
    });
    const seeded = await seedFixture(root, format);
    await writeFile(join(root, "environment-id"), randomUUID());
    const ids = seeded.bots;
    live.node = await startNode(root, owner, seeded);
    nodes.push(live.node);
    live.rust = await startRust(root, owner);
    const ownerHeaders = (origin) => ({ origin, [ownerHeader]: owner });
    await waitFor(async () => (await request(live.rust.url, `/api/bot-moves/${ids.walk}`, { headers: ownerHeaders(live.rust.url) })).status === 200, 10_000);

    const sides = () => [live.node, live.rust];
    const post = (side, path, body, headers) => request(side.url, path, {
      method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(body),
    });
    const pair = async (scopes, label) => {
      const phones = [];
      for (const side of sides()) {
        const invite = await post(side, "/api/auth/pairing", { scopes }, ownerHeaders(side.url));
        assert.equal(invite.status, 200, JSON.stringify(invite));
        const paired = await post(side, "/api/auth/pair", { code: invite.body.code, label, cookie: false, attemptId: randomUUID() });
        assert.equal(paired.status, 200, JSON.stringify(paired));
        phones.push({ token: paired.body.token, id: paired.body.session.id });
      }
      return phones;
    };
    const admin = await pair(["admin", "client"], "Admin phone");
    const client = await pair(["client"], "Chat phone");

    const as = (phones) => (url) => phoneHeaders(phones[url === live.node.url ? 0 : 1].token);
    const both = async (method, path, body, headers = as(admin)) => {
      const raw = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
      const [theirs, ours] = await Promise.all(sides().map((side) => request(side.url, path, {
        method, headers: raw === undefined ? headers(side.url) : { "content-type": "application/json", ...headers(side.url) }, body: raw,
      })));
      assert.deepEqual(timeless(ours), timeless(theirs), `${method} ${path} ${raw ?? ""}`);
      return { node: theirs, rust: ours };
    };
    const move = (bot, body, method = "POST", headers) => both(method, `/api/bot-moves/${ids[bot] ?? bot}`, body, headers);
    const records = async (dir) => {
      const bots = JSON.parse(await readFile(join(dir, "bots.json"), "utf8"));
      const rooms = JSON.parse(await readFile(join(dir, "groups.json"), "utf8"));
      let arrivals = null;
      try { arrivals = timeless(JSON.parse(await readFile(join(dir, "bot-arrivals.json"), "utf8"))); } catch (error) {
        if (error.code !== "ENOENT") throw error;
      }
      return {
        bots: Object.fromEntries(bots.map((bot) => [bot.id, timeless({ movedTo: bot.movedTo ?? null, hidden: bot.hidden ?? null })])),
        rooms: Object.fromEntries(rooms.map((room) => [room.id, room.memberIds])), arrivals,
      };
    };
    const agree = async (label) => {
      let ours;
      let theirs;
      try {
        await waitFor(async () => {
          [theirs, ours] = await Promise.all([live.node.dir, live.rust.dir].map(records));
          return JSON.stringify(theirs) === JSON.stringify(ours);
        }, 5_000);
      } catch {
        assert.deepEqual(ours, theirs, `persisted records after ${label}`);
      }
      return theirs;
    };

    await t.test("a phone that may not change settings is refused as Node refuses it, and nothing is written", async () => {
      const before = await agree("start");
      const path = `/api/bot-moves/${ids.walk}`;
      const bodies = [["POST", { v: 1, state: "moving", team: ACME }], ["POST", { v: 1, state: "place-moving", team: GARAGE }], ["DELETE"], ["GET"]];
      for (const [method, body] of bodies) {
        const answer = await both(method, path, body, as(client));
        assert.equal(answer.node.status, 403, JSON.stringify(answer.node));
      }
      await both("GET", `${path}/size`, undefined, as(client));
      assert.deepEqual(await agree("a chat phone"), before);
      const unknown = () => ({ authorization: `Bearer omb_sess_${"x".repeat(43)}` });
      for (const [method, body] of bodies) await both(method, path, body, unknown);
      await both("POST", path, { v: 1, state: "moving", team: ACME }, () => ({ authorization: "Bearer not-a-session" }));
      assert.deepEqual(await agree("unknown phones"), before);
    });

    await t.test("an admin phone reads, holds, moves and releases a bot", async () => {
      const first = await move("walk", { v: 1, state: "moving", team: ACME });
      assert.equal(first.node.status, 200, JSON.stringify(first.node));
      await move("walk", undefined, "GET");
      await agree("moving");
      await move("walk", { v: 1, state: "moving", team: BETA });
      await move("walk", { v: 1, state: "arrived", team: ACME, on: [] });
      await move("walk", { v: 1, state: "moved", team: ACME });
      await move("walk", undefined, "DELETE");
      await agree("moved");
      await move("walk", { v: 1, state: "back", team: ACME });
      await agree("back");
      await move("walk", undefined, "GET");
      await move("returning", { v: 1, state: "returning", team: CLOUD });
      await move("returning", { v: 1, state: "arrived", team: CLOUD, on: [] });
      await agree("arrived");
      await move("returning", undefined, "GET");
      await move("cloud", { v: 1, state: "moving", team: CLOUD });
      await move("cloud", undefined, "DELETE");
      await move("stay", { v: 1, state: "moving", team: ACME });
      await move("stay", undefined, "DELETE");
      await both("GET", `/api/bot-moves/${ids.walk}/size`);
      await both("GET", "/api/bot-moves/unknown-bot/size");
      await both("PUT", `/api/bot-moves/${ids.walk}`);
      await agree("released");
    });

    await t.test("an admin phone moves a bot between places of the person's own", async () => {
      const begin = await move("place", { v: 1, state: "place-moving", team: GARAGE });
      assert.equal(begin.node.status, 200, JSON.stringify(begin.node));
      await agree("place-moving");
      await move("place", { v: 1, state: "place-moved", team: SHED });
      await move("place", { v: 1, state: "place-moved", team: GARAGE });
      await move("place", { v: 1, state: "repoint", team: SHED, from: GARAGE.id });
      await move("place", { v: 1, state: "repoint", team: SHED, from: GARAGE.id });
      await agree("place-moved");
      await move("place", { v: 1, state: "place-returning", team: SHED });
      await move("place", { v: 1, state: "place-returning", team: GARAGE });
      await move("place", { v: 1, state: "place-arrived", team: GARAGE, on: [] });
      await agree("place-arrived");
      await move("place", { v: 1, state: "moving", team: GARAGE });
      await move("place", { v: 1, state: "place-moved", team: GARAGE });
      await move("place", undefined, "DELETE");
      await agree("place states");
    });

    await t.test("a revoked phone stops at once", async () => {
      const [theirs, ours] = await Promise.all(sides().map((side, i) => request(side.url, `/api/auth/sessions/${admin[i].id}`, { method: "DELETE", headers: ownerHeaders(side.url) })));
      assert.deepEqual(ours, theirs);
      assert.equal(theirs.status, 200, JSON.stringify(theirs));
      for (const [method, body] of [["GET"], ["POST", { v: 1, state: "moving", team: ACME }], ["DELETE"]]) {
        const answer = await both(method, `/api/bot-moves/${ids.live}`, body, as(admin));
        assert.equal(answer.node.status, 401, JSON.stringify(answer.node));
      }
      await agree("revoked");
    });

    await t.test("each opens the folder the other wrote after a phone moved a bot", async () => {
      await agree("before the restart");
      await waitForExit(live.rust.child, { signal: "SIGTERM" });
      live.rust.lines.close();
      await waitForExit(live.node.node.child, { signal: "SIGTERM" });
      const nodeOnRust = await startNode(root, owner, seeded);
      nodes.push(nodeOnRust);
      const rust = await startRust(live.node.dir, owner);
      live.rust = rust;
      for (const bot of ["walk", "place", "returning", "cloud"]) {
        const [a, b] = await Promise.all([nodeOnRust, rust].map((side) => request(side.url, `/api/bot-moves/${ids[bot]}`, { headers: ownerHeaders(side.url) })));
        assert.equal(a.status, 200, JSON.stringify(a));
        assert.deepEqual(timeless(b), timeless(a), `reopened ${bot}`);
      }
    });
  });
}

for (const [name, signIn] of [
  ["one admin is named", { admins: ["ada@example.test"] }],
  ["members sign in too", { members: ["bo@example.test"] }],
  ["two admins are named", { admins: ["ada@example.test", "bo@example.test"] }],
  ["a whole domain is admin", { admins: ["@example.test"] }],
]) {
  test(`an admin phone is the owner of the place only as pinned Node says when ${name}`, {
    skip: process.platform === "win32", timeout: 120_000,
  }, async (t) => {
    const root = await mkdtemp(join(tmpdir(), "omb-bot-link-owner-"));
    const owner = randomBytes(32).toString("base64url");
    let node;
    let rust;
    t.after(async () => {
      if (rust) { await waitForExit(rust.child, { signal: "SIGTERM" }); rust.lines.close(); }
      await node?.node.close();
      await removeTempDir(root);
    });
    const seeded = await seedFixture(root, 3);
    await writeFile(join(root, "environment-id"), randomUUID());
    node = await startNode(root, owner, seeded, signIn);
    const config = JSON.parse(await readFile(join(root, "config.json"), "utf8").catch(() => "{}"));
    await writeFile(join(root, "config.json"), JSON.stringify({ ...config, signIn }));
    rust = await startRust(root, owner);
    const desktop = (side) => ({ "content-type": "application/json", origin: side.url, [ownerHeader]: owner });
    await waitFor(async () => (await request(rust.url, `/api/bot-moves/${seeded.bots.walk}`, { headers: desktop(rust) })).status === 200, 10_000);
    const phones = await Promise.all([node, rust].map(async (side) => {
      const invite = await request(side.url, "/api/auth/pairing", { method: "POST", headers: desktop(side), body: JSON.stringify({ scopes: ["admin", "client"] }) });
      assert.equal(invite.status, 200, JSON.stringify(invite));
      const paired = await request(side.url, "/api/auth/pair", {
        method: "POST", headers: { "content-type": "application/json" },
        body: JSON.stringify({ code: invite.body.code, label: "Phone", cookie: false, attemptId: randomUUID() }),
      });
      assert.equal(paired.status, 200, JSON.stringify(paired));
      return paired.body.token;
    }));
    const statuses = [];
    for (const [method, path, body] of [
      ["GET", "place/size"], ["PUT", "place/size"], ["GET", "missing/size"], ["GET", "place"],
      ["POST", "place", { v: 1, state: "place-moved", team: GARAGE }],
      ["POST", "place", { v: 1, state: "place-arrived", team: GARAGE, on: [] }],
      ["POST", "place", { v: 1, state: "repoint", team: SHED, from: GARAGE.id }],
      ["POST", "place", { v: 1, state: "place-returning", team: GARAGE }],
      ["POST", "place", { v: 1, state: "place-moving", team: GARAGE }],
      ["POST", "place", { v: 1, state: "place-moved", team: GARAGE }],
      ["POST", "stay", { v: 1, state: "moving", team: ACME }],
      ["DELETE", "stay"],
    ]) {
      const [theirs, ours] = await Promise.all([node, rust].map((side, i) => request(side.url, `/api/bot-moves/${path.replace(/^(place|stay)/, (bot) => seeded.bots[bot])}`, {
        method, headers: { "content-type": "application/json", ...phoneHeaders(phones[i]) }, body: body && JSON.stringify(body),
      })));
      assert.deepEqual(timeless(ours), timeless(theirs), `${method} ${path} ${JSON.stringify(body)}`);
      statuses.push(theirs.status);
    }
    assert.equal(statuses.includes(403), name !== "one admin is named", JSON.stringify(statuses));
  });
}
