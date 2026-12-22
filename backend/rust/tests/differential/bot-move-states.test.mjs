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
const HOLD_LAPSE_MS = 30 * 60_000;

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

async function startNode(source, owner, seeded) {
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
      copyVerificationWorkspace(source, copy);
      copyFileSync(join(source, "environment-id"), join(copy, "environment-id"));
    }, { starter: seeded.starter, members: [seeded.starter, ...Object.values(seeded.bots)] });
  await copyFile(join(source, "bot-arrivals.json"), join(node.info.dataDir, "bot-arrivals.json")).catch((error) => {
    if (error.code !== "ENOENT") throw error;
  });
  return { node, url: node.info.url, dir: node.info.dataDir };
}

for (const format of [2, 3]) {
  test(`bot move states match pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 600_000,
  }, async (t) => {
    const root = await mkdtemp(join(tmpdir(), "omb-bot-move-states-"));
    const owner = randomBytes(32).toString("base64url");
    const live = { node: null, rust: null, streams: [] };
    const nodes = [];
    const extraDirs = [];
    t.after(async () => {
      for (const stream of live.streams) stream.close();
      if (live.rust) { await waitForExit(live.rust.child, { signal: "SIGTERM" }); live.rust.lines.close(); }
      for (const started of nodes) await started.node.close();
      for (const dir of [root, ...extraDirs]) await removeTempDir(dir);
    });
    const seeded = await seedFixture(root, format);
    await writeFile(join(root, "environment-id"), randomUUID());
    const ids = seeded.bots;

    const ownerHeaders = (origin) => ({ origin, [ownerHeader]: owner });
    const server = (which) => live[which];
    const ready = () => waitFor(async () => (await request(live.rust.url, `/api/bot-moves/${ids.walk}`, { headers: ownerHeaders(live.rust.url) })).status === 200, 10_000);
    const boot = async (nodeSource, rustDir) => {
      live.node = await startNode(nodeSource, owner, seeded);
      nodes.push(live.node);
      live.rust = await startRust(rustDir, owner);
      await ready();
    };
    const stopRust = async () => {
      await waitForExit(live.rust.child, { signal: "SIGTERM" });
      live.rust.lines.close();
    };
    const stopNode = () => waitForExit(live.node.node.child, { signal: "SIGTERM" });
    const watch = async () => {
      for (const stream of live.streams) stream.close();
      live.streams = await Promise.all([live.node, live.rust].map(async (side) => {
        const stream = await openSse(`${side.url}/api/events`, { ...ownerHeaders(side.url), "sec-fetch-site": "same-origin" });
        await stream.until((frame) => frame.kind === "hello");
        return stream;
      }));
    };
    await boot(root, root);
    await watch();

    const say = [];
    const both = async (method, path, body, options = {}) => {
      const raw = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
      const [theirs, ours] = await Promise.all([live.node, live.rust].map((side) => {
        const headers = options.headers === undefined ? ownerHeaders(side.url) : options.headers(side.url);
        return request(side.url, path, {
          method, headers: raw === undefined ? headers : { "content-type": "application/json", ...headers }, body: raw,
        });
      }));
      assert.deepEqual(timeless(ours), timeless(theirs), `${method} ${path} ${raw ?? ""}`);
      say.push({ method, path, theirs, ours });
      return { node: theirs, rust: ours };
    };
    const move = (bot, body, method = "POST") => both(method, `/api/bot-moves/${ids[bot] ?? bot}`, body);
    const state = (bot) => both("GET", `/api/bot-moves/${ids[bot] ?? bot}`);

    const kept = async (dir) => {
      const bots = JSON.parse(await readFile(join(dir, "bots.json"), "utf8"));
      const rooms = JSON.parse(await readFile(join(dir, "groups.json"), "utf8"));
      return {
        bots: Object.fromEntries(bots.map((bot) => [bot.id, timeless({ movedTo: bot.movedTo ?? null, hidden: bot.hidden ?? null, mcpServers: bot.mcpServers ?? null })])),
        rooms: Object.fromEntries(rooms.map((room) => [room.id, { memberIds: room.memberIds, defaultResponder: room.defaultResponder }])),
      };
    };
    const arrivals = async (dir) => {
      try { return timeless(JSON.parse(await readFile(join(dir, "bot-arrivals.json"), "utf8"))); } catch (error) {
        if (error.code === "ENOENT") return null;
        throw error;
      }
    };
    const agree = async (label) => {
      let ours;
      let theirs;
      try {
        await waitFor(async () => {
          [theirs, ours] = await Promise.all([live.node.dir, live.rust.dir].map(async (dir) => ({ kept: await kept(dir), arrivals: await arrivals(dir) })));
          return JSON.stringify(theirs) === JSON.stringify(ours);
        }, 5_000);
      } catch {
        assert.deepEqual(ours, theirs, `persisted records after ${label}`);
      }
      return theirs;
    };
    const lapseHold = (dir, id, at) => run(process.execPath, ["--input-type=module", "--eval", `
      import { acquireDataDirLease } from ${JSON.stringify(upstreamPath("server/data-dir-lease.ts"))};
      import { Store } from ${JSON.stringify(upstreamPath("server/store.ts"))};
      import { closeThreadRows } from ${JSON.stringify(upstreamPath("server/registry-dual.ts"))};
      import { closeMessageDb } from ${JSON.stringify(upstreamPath("server/message-db.ts"))};
      import { flushLaterSaves } from ${JSON.stringify(upstreamPath("server/save-batch.ts"))};
      const lease = acquireDataDirLease(process.env.OMB_DATA_DIR);
      try {
        const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
        store.patchBot(${JSON.stringify(id)}, { movedTo: { ...store.bot(${JSON.stringify(id)}).movedTo, lapseAt: ${at} } });
      } finally { flushLaterSaves(); closeThreadRows(); closeMessageDb(); lease.release(); }
    `], { env: { HOME: dir, OMB_DATA_DIR: dir, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000 });
    const stored = async (bot, dir = live.rust.dir) => JSON.parse(await readFile(join(dir, "bots.json"), "utf8")).find((entry) => entry.id === ids[bot]);

    await t.test("the route needs the desktop owner and a known method", async () => {
      const path = `/api/bot-moves/${ids.walk}`;
      for (const method of ["PUT", "PATCH", "HEAD", "OPTIONS"]) await both(method, path);
      const refused = [
        ["no credentials", () => ({})],
        ["same-origin renderer", (origin) => ({ ...ownerHeaders(origin), "sec-fetch-site": "same-origin" })],
        ["foreign origin", (origin) => ({ ...ownerHeaders(origin), origin: "https://example.invalid" })],
        ["wrong token", (origin) => ({ origin, [ownerHeader]: randomBytes(32).toString("base64url") })],
        ["empty token", (origin) => ({ origin, [ownerHeader]: "" })],
      ];
      for (const [name, headers] of refused) {
        for (const [method, body] of [["GET"], ["POST", { v: 1, state: "moving", team: ACME }], ["DELETE"]]) {
          await both(method, path, body, { headers, label: name });
          await both(method, "/api/bot-moves/unknown-bot", body, { headers, label: name });
        }
      }
      assert.equal((await both("GET", path, undefined, { headers: () => ({ [ownerHeader]: owner }) })).node.status, 200, "the owner token without an origin");
      for (const [method, body] of [["POST", { v: 1, state: "moving", team: ACME }], ["DELETE"]]) {
        await both(method, path, body, { headers: () => ({ [ownerHeader]: owner }) });
        await both("DELETE", path);
      }
      await agree("callers");
      assert.equal((await state("walk")).node.body.movedTo, null);
    });

    await t.test("ids that are not a bot", async () => {
      const body = { v: 1, state: "moving", team: ACME };
      for (const id of ["unknown-bot", "a".repeat(128), "a".repeat(129), "a.b", "a%20b", "a%2Fb"]) {
        for (const method of ["GET", "POST", "DELETE"]) await both(method, `/api/bot-moves/${id}`, method === "POST" ? body : undefined);
      }
      await both("POST", `/api/bot-moves/${seeded.starter}`, body);
      await both("POST", `/api/bot-moves/${seeded.starter}`, { v: 1, state: "returning", team: ACME });
      await both("DELETE", `/api/bot-moves/${seeded.starter}`);
      await agree("ids");
    });

    await t.test("a body that is not one of the ten states is refused before anything changes", async () => {
      const bad = [
        "", "{", "null", "[]", "1", '"moving"', "{}", { v: 1 }, { state: "moving", team: ACME },
        { v: 2, state: "moving", team: ACME }, { v: "1", state: "moving", team: ACME }, { v: 1, state: "paused", team: ACME },
        { v: 1, state: "moving" }, { v: 1, state: "moving", team: null }, { v: 1, state: "moving", team: "acme" },
        { v: 1, state: "moving", team: { id: ACME.id } }, { v: 1, state: "moving", team: { name: "Acme" } },
        { v: 1, state: "moving", team: { id: "", name: "Acme" } }, { v: 1, state: "moving", team: { id: "has space", name: "Acme" } },
        { v: 1, state: "moving", team: { id: "a".repeat(129), name: "Acme" } },
        { v: 1, state: "moving", team: { id: ACME.id, name: "" } }, { v: 1, state: "moving", team: { id: ACME.id, name: "   " } },
        { v: 1, state: "moving", team: { id: ACME.id, name: "n".repeat(81) } }, { v: 1, state: "moving", team: { id: ACME.id, name: 5 } },
        { v: 1, state: "moving", team: { id: 5, name: "Acme" } },
        { v: 1, state: "moving", team: GARAGE }, { v: 1, state: "returning", team: GARAGE }, { v: 1, state: "moved", team: GARAGE },
        { v: 1, state: "arrived", team: GARAGE, on: [] },
        { v: 1, state: "moving", team: ACME, lapse: "yes" }, { v: 1, state: "place-moving", team: GARAGE, lapse: 1 },
        { v: 1, state: "arrived", team: ACME }, { v: 1, state: "arrived", team: ACME, on: "routine:a" },
        { v: 1, state: "arrived", team: ACME, on: ["routine"] }, { v: 1, state: "arrived", team: ACME, on: ["job:a"] },
        { v: 1, state: "arrived", team: ACME, on: ["routine:"] }, { v: 1, state: "arrived", team: ACME, on: ["routine:a b"] },
        { v: 1, state: "arrived", team: ACME, on: [`routine:${"a".repeat(129)}`] }, { v: 1, state: "arrived", team: ACME, on: [1] },
        { v: 1, state: "arrived", team: ACME, on: Array.from({ length: 2_001 }, (_, i) => `routine:r${i}`) },
        { v: 1, state: "place-moving", team: ACME }, { v: 1, state: "place-moved", team: ACME }, { v: 1, state: "place-returning", team: BETA },
        { v: 1, state: "place-arrived", team: LAPTOP.id, on: [] }, { v: 1, state: "place-moving", team: { id: "computer-", name: "x" } },
        { v: 1, state: "place-moving", team: { id: "place-s0A1B2C3D", name: "x" } }, { v: 1, state: "place-moving", team: { id: "place-s0a1b2c3", name: "x" } },
        { v: 1, state: "repoint", team: GARAGE }, { v: 1, state: "repoint", team: GARAGE, from: ACME.id },
        { v: 1, state: "repoint", team: ACME, from: CLOUD.id }, { v: 1, state: "repoint", team: GARAGE, from: 5 },
        { v: 1, state: "back" }, { v: 1, state: "back", team: { id: "x" } },
        `{"v":1,"state":"moving","team":${JSON.stringify(ACME)},"state":"moved"}`,
        "\ufeff" + JSON.stringify({ v: 1, state: "moving", team: ACME }),
        " " + JSON.stringify({ v: 1, state: "moving", team: ACME }) + " \n",
        JSON.stringify({ v: 1, state: "moving", team: ACME }) + "x",
        { v: 1, state: "moving", team: ACME, state2: 1 }, { v: 1.0, state: "moving", team: ACME }, { v: 1.5, state: "moving", team: ACME },
        '{"v":1e0,"state":"moving","team":{"id":"team-acme","name":"Acme"}}',
      ];
      for (const body of bad) {
        const answer = await both("POST", `/api/bot-moves/${ids.shape}`, body);
        if (answer.node.status === 200) await both("DELETE", `/api/bot-moves/${ids.shape}`);
      }
      const huge = JSON.stringify({ v: 1, state: "moving", team: ACME, pad: "x".repeat(512 * 1024) });
      await both("POST", `/api/bot-moves/${ids.shape}`, huge);
      await both("DELETE", `/api/bot-moves/${ids.shape}`);
      await agree("bodies");
      assert.equal((await state("shape")).node.body.movedTo, null);
    });

    await t.test("the team's name is trimmed and unknown fields are dropped", async () => {
      const answer = await move("shape", { v: 1, state: "moving", team: { id: ACME.id, name: "  Acme  ", extra: 1 }, held: ["routine:x"], lapseAt: 5, back: true, extra: 1 });
      assert.equal(answer.node.status, 200);
      assert.equal(answer.node.body.movedTo.team.name, "Acme");
      assert.deepEqual(answer.node.body.movedTo.held, []);
      await agree("trimmed");
      await move("shape", undefined, "DELETE");
      await agree("trimmed and released");
    });

    await t.test("a bot moves to a team: hold, hold again, move, move again", async () => {
      const first = await move("walk", { v: 1, state: "moving", team: ACME });
      assert.equal(first.node.status, 200, JSON.stringify(first));
      assert.equal(first.node.body.movedTo.state, "moving");
      await agree("moving");
      const at = (await stored("walk")).movedTo.at;
      await move("walk", { v: 1, state: "moving", team: ACME });
      assert.equal((await stored("walk")).movedTo.at, at, "holding again keeps the first hold's time");
      await move("walk", { v: 1, state: "moving", team: ACME, lapse: true });
      assert.equal((await stored("walk")).movedTo.lapseAt, undefined, "a computer's hold never lapses");
      await move("walk", { v: 1, state: "moving", team: BETA });
      await move("walk", { v: 1, state: "returning", team: ACME });
      await move("walk", { v: 1, state: "moved", team: BETA });
      await move("walk", { v: 1, state: "arrived", team: ACME, on: [] });
      await move("walk", { v: 1, state: "back", team: ACME });
      await agree("refusals leave the hold alone");
      assert.equal((await stored("walk")).movedTo.state, "moving");
      await state("walk");
      await move("walk", { v: 1, state: "moved", team: ACME });
      await agree("moved");
      assert.equal((await stored("walk")).hidden, true);
      await state("walk");
      await move("walk", { v: 1, state: "moved", team: ACME });
      await move("walk", { v: 1, state: "moving", team: ACME });
      await move("walk", { v: 1, state: "moving", team: BETA });
      await move("walk", { v: 1, state: "returning", team: BETA });
      await move("walk", { v: 1, state: "moved", team: BETA });
      await move("walk", { v: 1, state: "back", team: ACME });
      await move("walk", { v: 1, state: "back", team: BETA });
      await move("walk", { v: 1, state: "arrived", team: ACME, on: [] });
      await move("walk", undefined, "DELETE");
      await agree("a bot that moved cannot be let go");
      assert.equal((await stored("walk")).movedTo.state, "moved");
    });

    await t.test("a bot that moved to a place of the person's own leaves its rooms and comes back when that place ends", async () => {
      assert.equal((await move("cloud", { v: 1, state: "moving", team: CLOUD })).node.status, 200);
      await move("cloud", { v: 1, state: "moved", team: LAPTOP });
      await agree("moving to the cloud");
      await move("cloud", { v: 1, state: "moved", team: CLOUD });
      const afterMove = await agree("moved to the cloud");
      assert.ok(!afterMove.kept.rooms[seeded.rooms.shared].memberIds.includes(ids.cloud), "the room that goes on without it");
      assert.ok(afterMove.kept.rooms[seeded.rooms.gone].memberIds.includes(ids.cloud), "the room all of whose bots left is kept as it was");
      assert.ok(afterMove.kept.rooms[seeded.rooms.direct].memberIds.includes(ids.cloud), "a direct chat is kept");
      await move("cloud", { v: 1, state: "back", team: ACME });
      await move("cloud", { v: 1, state: "back", team: LAPTOP });
      await agree("a line that names another place");
      await move("cloud", { v: 1, state: "back", team: CLOUD });
      await agree("back");
      assert.equal((await stored("cloud")).hidden, false);
      await move("cloud", { v: 1, state: "back", team: CLOUD });
      await state("cloud");
      await move("cloud", undefined, "DELETE");
    });

    await t.test("a bot that stays here is never held", async () => {
      await move("stay", { v: 1, state: "moving", team: ACME });
      await move("stay", { v: 1, state: "moved", team: ACME });
      await move("stay", undefined, "DELETE");
      await agree("stay");
    });

    await t.test("a bot coming back is held, arrives once and answers the same again", async () => {
      await move("returning", { v: 1, state: "returning", team: CLOUD });
      await move("returning", { v: 1, state: "arrived", team: CLOUD, on: [] });
      await agree("a live bot is not taken over");
      await move("returning", { v: 1, state: "moving", team: CLOUD });
      await move("returning", { v: 1, state: "moved", team: CLOUD });
      await move("returning", { v: 1, state: "moved", team: CLOUD });
      await move("returning", { v: 1, state: "returning", team: LAPTOP });
      await move("returning", { v: 1, state: "returning", team: CLOUD });
      await agree("returning");
      assert.equal((await stored("returning")).movedTo.back, true);
      assert.equal((await stored("returning")).hidden, true);
      assert.deepEqual((await stored("returning")).movedTo.had, { mcp: ["alpha", "beta"] });
      await state("returning");
      const hold = (await stored("returning")).movedTo;
      await move("returning", { v: 1, state: "returning", team: CLOUD });
      assert.equal((await stored("returning")).movedTo.at, hold.at);
      await move("returning", { v: 1, state: "returning", team: ACME });
      await move("returning", { v: 1, state: "moving", team: CLOUD });
      await move("returning", { v: 1, state: "moved", team: CLOUD });
      await move("returning", { v: 1, state: "arrived", team: ACME, on: [] });
      await move("returning", { v: 1, state: "arrived", team: CLOUD, on: [] });
      await agree("arrived");
      const facts = (await arrivals(live.rust.dir))[ids.returning];
      assert.equal(facts.place, "computer");
      assert.deepEqual(facts.from, CLOUD);
      assert.equal((await stored("returning")).movedTo, undefined);
      assert.equal((await stored("returning")).hidden, false);
      await state("returning");
      await move("returning", { v: 1, state: "arrived", team: CLOUD, on: ["routine:one", "webhook:two"] });
      await move("returning", { v: 1, state: "arrived", team: ACME, on: [] });
      await move("returning", { v: 1, state: "moving", team: CLOUD });
      await move("returning", { v: 1, state: "moved", team: CLOUD });
      await move("returning", { v: 1, state: "returning", team: CLOUD });
      await move("returning", undefined, "DELETE");
      await agree("a stopped return is the line it was");
      assert.equal((await stored("returning")).movedTo.state, "moved");
      assert.equal((await stored("returning")).movedTo.back, undefined);
      assert.equal((await stored("returning")).hidden, true);
      await move("returning", { v: 1, state: "returning", team: CLOUD });
      await move("returning", { v: 1, state: "arrived", team: CLOUD, on: [] });
      await agree("arrived a second time is a new arrival");
    });

    await t.test("a bot that is live here is not coming from anywhere", async () => {
      await move("live", { v: 1, state: "returning", team: CLOUD });
      await move("live", { v: 1, state: "arrived", team: CLOUD, on: [] });
      await move("live", { v: 1, state: "moved", team: CLOUD });
      await move("live", { v: 1, state: "back", team: CLOUD });
      await move("live", undefined, "DELETE");
      await move("live", { v: 1, state: "repoint", team: CLOUD, from: LAPTOP.id });
      await state("live");
      await agree("live");
      assert.equal((await stored("live")).movedTo, undefined);
    });

    await t.test("places of the person's own use states of their own", async () => {
      const begin = await move("place", { v: 1, state: "place-moving", team: GARAGE });
      await agree("place-moving");
      if (begin.node.status === 200) {
        await move("place", { v: 1, state: "place-moving", team: GARAGE });
        await move("place", { v: 1, state: "place-moving", team: SHED });
        await move("place", { v: 1, state: "repoint", team: SHED, from: GARAGE.id });
        await move("place", { v: 1, state: "place-moved", team: SHED });
        await move("place", { v: 1, state: "place-moved", team: GARAGE });
        await agree("place-moved");
        await move("place", { v: 1, state: "repoint", team: SHED, from: GARAGE.id });
        await move("place", { v: 1, state: "repoint", team: SHED, from: SHED.id });
        await move("place", { v: 1, state: "repoint", team: GARAGE, from: LAPTOP.id });
        await move("place", { v: 1, state: "repoint", team: SHED, from: GARAGE.id });
        await move("place", { v: 1, state: "repoint", team: GARAGE, from: SHED.id });
        await move("place", { v: 1, state: "repoint", team: ACME.id, from: SHED.id });
        await move("place", { v: 1, state: "place-returning", team: GARAGE });
        await move("place", { v: 1, state: "place-returning", team: SHED });
        await move("place", { v: 1, state: "place-arrived", team: SHED, on: [] });
        await move("place", { v: 1, state: "place-arrived", team: GARAGE, on: [] });
        await agree("place-arrived");
        await move("place", { v: 1, state: "back", team: GARAGE });
        await move("place", { v: 1, state: "place-moving", team: CLOUD });
        await move("place", { v: 1, state: "place-moved", team: CLOUD });
        await move("place", { v: 1, state: "back", team: CLOUD });
      }
      await move("place", { v: 1, state: "place-moved", team: GARAGE });
      await move("place", { v: 1, state: "place-arrived", team: GARAGE, on: [] });
      await move("place", { v: 1, state: "moving", team: GARAGE });
      await agree("place");
    });

    await t.test("a bot does not move to the place it is in", async () => {
      const here = `place-s${createHash("sha256").update((await readFile(join(live.rust.dir, "environment-id"), "utf8")).trim()).digest("hex").slice(0, 8)}`;
      const answer = await move("place", { v: 1, state: "place-moving", team: { id: here, name: "Here" } });
      assert.equal(answer.node.status, 409);
      await agree("not to itself");
    });

    await t.test("a hold changes the bot for phones and the app with one frame", async () => {
      for (const stream of live.streams) stream.frames.length = 0;
      await move("frame", { v: 1, state: "moving", team: CLOUD });
      await move("frame", { v: 1, state: "moved", team: CLOUD });
      await move("frame", undefined, "DELETE");
      await move("frame", { v: 1, state: "back", team: CLOUD });
      const marker = ids.frame;
      const shape = (frame) => timeless({ kind: frame.kind, id: frame.bot?.id ?? frame.groupId ?? frame.group?.id ?? frame.botId, movedTo: frame.bot?.movedTo, hidden: frame.bot?.hidden });
      const settled = (stream) => stream.until((frame) => frame.kind === "bot" && frame.bot.id === marker && frame.bot.movedTo === undefined && frame.bot.hidden === false, 10_000);
      await Promise.all(live.streams.map(settled));
      const frames = live.streams.map((stream) => stream.frames.filter((frame) => !["hello", "ping"].includes(frame.kind)).map(shape));
      assert.deepEqual(frames[1], frames[0], "the frames a person sees");
      assert.ok(frames[0].filter((frame) => frame.kind === "bot").length >= 3);
      await agree("frames");
    });

    // Format 2 has no message route in Rust at all, so a send cannot be compared there.
    if (format === 3) await t.test("a send to a bot that is moving is refused and nothing is written", async () => {
      await move("release", { v: 1, state: "moving", team: ACME });
      const send = await both("POST", `/api/bots/${ids.release}/messages`, { text: "hello", sendId: randomUUID() });
      assert.equal(send.node.status, 409, JSON.stringify(send.node));
      assert.match(send.node.body.error, /is moving to Acme/);
      await move("release", undefined, "DELETE");
      await agree("send refused");
    });

    await t.test("a hold that lapsed lets the bot go on, and a restart in the middle keeps every hold", async () => {
      await move("lapse", { v: 1, state: "moving", team: ACME });
      await move("lapse2", { v: 1, state: "moving", team: ACME });
      await move("lapse2", { v: 1, state: "moved", team: ACME });
      await move("cross", { v: 1, state: "moving", team: CLOUD });
      await move("cross", { v: 1, state: "moved", team: CLOUD });
      await move("cross", { v: 1, state: "returning", team: CLOUD });
      await agree("before the restart");
      await Promise.all(live.streams.map((stream) => stream.close()));
      live.streams = [];
      await stopRust();
      const nodeDir = live.node.dir;
      await stopNode();
      const past = Date.now() - 60_000;
      for (const dir of [nodeDir, root]) await lapseHold(dir, ids.lapse, past);
      await boot(nodeDir, root);
      await watch();
      await both("GET", `/api/bot-moves/${ids.lapse}`);
      await state("lapse2");
      await state("cross");
      const answers = [];
      answers.push(await move("lapse", { v: 1, state: "moved", team: ACME }));
      answers.push(await move("lapse", { v: 1, state: "arrived", team: ACME, on: [] }));
      assert.equal(answers[0].node.status, 409);
      assert.equal(answers[0].node.body.held, false);
      await agree("a lapsed hold is not a hold");
      await waitFor(async () => (await stored("lapse", live.node.dir)).movedTo === undefined && (await stored("lapse")).movedTo === undefined, 40_000);
      await agree("the sweep");
      await move("lapse", { v: 1, state: "moving", team: BETA });
      await agree("held again");
      await move("lapse", undefined, "DELETE");
      await state("lapse2");
      await state("cross");
    });

    await t.test("each opens the folder the other wrote, and the move goes on there", async () => {
      await Promise.all(live.streams.map((stream) => stream.close()));
      live.streams = [];
      await stopRust();
      const nodeDir = live.node.dir;
      await stopNode();
      const answers = [];
      const crossRoot = await mkdtemp(join(tmpdir(), "omb-bot-move-cross-"));
      extraDirs.push(crossRoot);
      for (const name of ["bots.json", "groups.json", "registry.db", "data-format.json", "messages.db", "registry.generation", "registry.db-wal", "messages.db-wal", "bot-arrivals.json", "environment-id"]) {
        await copyFile(join(nodeDir, name), join(crossRoot, name)).catch((error) => { if (error.code !== "ENOENT") throw error; });
      }
      await copyFile(join(root, "environment-id"), join(crossRoot, "environment-id"));
      live.node = await startNode(root, owner, seeded);
      nodes.push(live.node);
      live.rust = await startRust(crossRoot, owner);
      await ready();
      await watch();
      for (const name of BOT_NAMES) answers.push(await state(name));
      await move("cross", { v: 1, state: "arrived", team: CLOUD, on: [] });
      await move("cross", { v: 1, state: "moving", team: ACME });
      await move("walk", { v: 1, state: "back", team: ACME });
      await move("lapse2", { v: 1, state: "moved", team: ACME });
      await move("lapse2", { v: 1, state: "returning", team: ACME });
      await move("lapse2", undefined, "DELETE");
      await agree("after the swap");
      assert.ok(answers.length === BOT_NAMES.length);
      for (const name of BOT_NAMES) await state(name);
    });
  });
}
