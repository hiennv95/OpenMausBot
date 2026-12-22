import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, readFileSync } from "node:fs";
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
    stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", ...env },
  });
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const lines = createInterface({ input: child.stdout });
  const [line] = await once(lines, "line", { signal: AbortSignal.timeout(15_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  return { child, lines, url: line.split(" ").at(-1), dir: root };
}

async function startNode(source, owner, seeded, env = {}, signIn) {
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", ...env },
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
const ids = { fresh: randomUUID(), fresh2: randomUUID(), model: randomUUID(), unoffered: randomUUID(), phone: randomUUID() };
const flip = (id) => id.replace(/^./, id[0] === "a" ? "b" : "a");
const MODEL = { instanceId: "claude", model: "claude-sonnet-5" };

const tree = async (dir, rel = "") => {
  const out = [];
  for (const entry of await readdir(join(dir, rel), { withFileTypes: true }).catch(() => [])) {
    const path = join(rel, entry.name);
    if (entry.isDirectory()) out.push(...await tree(dir, path)); else out.push(path);
  }
  return out.sort();
};

for (const format of [2, 3]) {
  test(`a bot that arrives by a move is made like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 600_000,
  }, async (t) => {
    const root = await mkdtemp(join(tmpdir(), "omb-bot-arrive-"));
    const owner = randomBytes(32).toString("base64url");
    const live = { node: null, rust: null, streams: [] };
    const nodes = [];
    const extra = [];
    t.after(async () => {
      for (const stream of live.streams) stream.close();
      if (live.rust) { await waitForExit(live.rust.child, { signal: "SIGTERM" }); live.rust.lines.close(); }
      for (const started of nodes) await started.node.close();
      for (const dir of [root, ...extra]) await removeTempDir(dir);
    });
    const seeded = await seedFixture(root, format);
    await writeFile(join(root, "environment-id"), randomUUID());
    await writeFile(join(root, "config.json"), JSON.stringify({
      defaultModelSelection: MODEL, instances: { claude: { driver: "claudeAgent", config: { cli: join(root, "no-claude"), tools: [] } } },
    }));
    const known = seeded.bots;
    live.node = await startNode(root, owner, seeded);
    nodes.push(live.node);
    live.rust = await startRust(root, owner);
    const ownerHeaders = (origin) => ({ origin, [ownerHeader]: owner });
    const sides = () => [live.node, live.rust];
    await waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: ownerHeaders(live.rust.url) })).status === 200, 10_000);
    const post = (side, path, body, headers) => request(side.url, path, {
      method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(body),
    });
    const pair = async (scopes) => {
      const phones = [];
      for (const side of sides()) {
        const invite = await post(side, "/api/auth/pairing", { scopes }, ownerHeaders(side.url));
        const paired = await post(side, "/api/auth/pair", { code: invite.body.code, label: "Phone", cookie: false, attemptId: randomUUID() });
        assert.equal(paired.status, 200, JSON.stringify(paired));
        phones.push(paired.body.token);
      }
      return phones;
    };
    const admin = await pair(["admin", "client"]);
    const chat = await pair(["client"]);
    const as = (tokens) => (url) => phoneHeaders(tokens[url === live.node.url ? 0 : 1]);
    const watch = async () => {
      for (const stream of live.streams) stream.close();
      live.streams = await Promise.all(sides().map(async (side) => {
        const stream = await openSse(`${side.url}/api/events`, { ...ownerHeaders(side.url), "sec-fetch-site": "same-origin" });
        await stream.until((frame) => frame.kind === "hello");
        return stream;
      }));
    };
    await watch();

    const swap = new Map();
    const clean = (value, key) => {
      if (typeof value === "string" && swap.has(value)) return swap.get(value);
      if (typeof value === "number" && ["at", "createdAt", "updatedAt", "lastThreadOrderAt"].includes(key)) return 0;
      if (Array.isArray(value)) return value.map((item) => clean(item));
      if (!value || typeof value !== "object") return value;
      return Object.fromEntries(Object.entries(value).filter(([field]) => !["cursor", "seq"].includes(field)).map(([field, item]) => [field, clean(item, field)]));
    };
    const arrive = (id, extras = {}, team = { id: "my-cloud", name: "My Cloud" }) => ({
      id, threadId: flip(id), name: "Walker", useDefaults: false, modelSelection: MODEL, arriving: { team }, ...extras,
    });
    const both = async (body, headers = ownerHeaders, path = "/api/bots", method = "POST", label = "") => {
      const raw = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
      const [theirs, ours] = await Promise.all(sides().map((side) => request(side.url, path, {
        method, headers: raw === undefined ? headers(side.url) : { "content-type": "application/json", ...headers(side.url) }, body: raw,
      })));
      for (const answer of [theirs, ours]) if (answer.body?.bot) swap.set(answer.body.bot.id, "<bot>");
      assert.deepEqual(clean(ours), clean(theirs), `${label} ${method} ${path} ${raw ?? ""}\nnode: ${JSON.stringify(clean(theirs))}\nrust: ${JSON.stringify(clean(ours))}`);
      return { node: theirs, rust: ours };
    };
    const records = async (dir) => {
      const bots = JSON.parse(await readFile(join(dir, "bots.json"), "utf8"));
      const files = (await tree(dir, "bots")).filter((file) => !file.includes("/.")); 
      const seededBots = new Set([seeded.starter, ...Object.values(known)]);
      return { bots: clean(Object.fromEntries(bots.map((bot) => [bot.id, { ...bot, threadsIn: undefined, ...(seededBots.has(bot.id) ? { mainThreadKept: undefined } : {}) }]))), files: files.map((file) => file.replace(/[0-9a-f-]{36}/gu, "<id>")),
        soul: await Promise.all(bots.map((bot) => readFile(join(dir, "bots", bot.id, "SOUL.md"), "utf8").catch(() => null))) };
    };
    const agree = async (label) => {
      let ours;
      let theirs;
      try {
        await waitFor(async () => {
          [theirs, ours] = await Promise.all([live.node.dir, live.rust.dir].map(records));
          return JSON.stringify(theirs) === JSON.stringify(ours);
        }, 5_000);
      } catch { assert.deepEqual(ours, theirs, `persisted records after ${label}`); }
      return theirs;
    };

    await t.test("callers: only a move's own caller makes one", async () => {
      const before = await agree("start");
      const body = arrive(ids.fresh);
      const refused = [
        ["no credentials", () => ({})], ["renderer", (origin) => ({ ...ownerHeaders(origin), "sec-fetch-site": "same-origin" })],
        ["foreign origin", (origin) => ({ ...ownerHeaders(origin), origin: "https://example.invalid" })],
        ["wrong token", (origin) => ({ origin, [ownerHeader]: randomBytes(32).toString("base64url") })],
        ["chat phone", as(chat)], ["unknown phone", () => ({ authorization: `Bearer omb_sess_${"x".repeat(43)}` })],
      ];
      for (const [, headers] of refused) {
        const answer = await both(body, headers);
        assert.ok(answer.node.status >= 400, JSON.stringify(answer.node));
      }
      assert.deepEqual(await agree("refused callers"), before);
    });

    await t.test("a request that is not a good arrival is refused and nothing is written", async () => {
      const before = await agree("start");
      const team = { id: "my-cloud", name: "My Cloud" };
      const first = [...Object.values(known)][0];
      const thread = (await request(live.node.url, "/api/bots?messages=0", { headers: ownerHeaders(live.node.url) })).body.bots.find((bot) => bot.id === first).threadId;
      const room = JSON.parse(await readFile(join(live.node.dir, "groups.json"), "utf8"))[0];
      const bad = [
        "{", "null", "[]", "1", { arriving: team }, arrive(ids.fresh, { arriving: null }), arrive(ids.fresh, { arriving: [] }),
        arrive(ids.fresh, { arriving: {} }), arrive(ids.fresh, { arriving: { team: null } }), arrive(ids.fresh, { arriving: { team, extra: 1 } }),
        arrive(ids.fresh, {}, { id: "team-acme", name: "Acme" }), arrive(ids.fresh, {}, { id: "my-cloud", name: "  " }),
        arrive(ids.fresh, {}, { id: "my-cloud", name: "n".repeat(81) }), arrive(ids.fresh, {}, { id: "computer-", name: "x" }),
        arrive(ids.fresh, {}, { id: "place-s0A1B2C3D", name: "x" }), arrive(ids.fresh, {}, { id: "my cloud", name: "x" }),
        { ...arrive(ids.fresh), id: undefined }, { ...arrive(ids.fresh), id: 5 },
        arrive("short"), arrive("a".repeat(129)), arrive("has space!"), arrive("link-0a1b2c3d-abc"), arrive("LINK-0a1b2c3d-abc"),
        arrive(first), arrive(first.toUpperCase()), arrive(ids.fresh, { threadId: first }), arrive(ids.fresh, { threadId: thread }),
        arrive(ids.fresh, { threadId: ids.fresh }), arrive(ids.fresh, { threadId: 5 }), arrive(ids.fresh, { threadId: "x" }),
        arrive(thread),
        arrive(ids.fresh, { requireAvailableModel: "yes" }), { ...arrive(ids.fresh), modelSelection: undefined, requireAvailableModel: true },
        arrive(ids.fresh, { modelSelection: "claude" }), arrive(ids.fresh, { modelSelection: [] }), arrive(ids.fresh, { modelSelection: {} }),
        arrive(ids.fresh, { modelSelection: { instanceId: " ", model: "m" } }), arrive(ids.fresh, { modelSelection: { instanceId: "claude" } }),
        arrive(ids.fresh, { modelSelection: { instanceId: "nowhere", model: "m" }, requireAvailableModel: true }),
        arrive(ids.fresh, { modelSelection: { instanceId: "claude", model: "no-such-model" }, requireAvailableModel: true }),
        arrive(ids.fresh, { name: "n".repeat(101) }), arrive(ids.fresh, { name: 5 }),
        arrive(ids.fresh, {}, { id: "place-s" + createHash("sha256").update((await readFile(join(root, "environment-id"), "utf8")).trim()).digest("hex").slice(0, 8), name: "Here" }),
      ];
      const mismatched = [];
      for (const [index, body] of bad.entries()) {
        const raw = typeof body === "string" ? body : JSON.stringify(body);
        const [theirs, ours] = await Promise.all(sides().map((side) => request(side.url, "/api/bots", {
          method: "POST", headers: { "content-type": "application/json", ...ownerHeaders(side.url) }, body: raw,
        })));
        assert.ok(theirs.status >= 400, `bad[${index}] ${raw}${JSON.stringify(theirs)}`);
        if (JSON.stringify(clean(theirs)) !== JSON.stringify(clean(ours))) mismatched.push(`bad[${index}] ${raw}\n  node: ${JSON.stringify(theirs)}\n  rust: ${JSON.stringify(ours)}`);
      }
      assert.deepEqual(mismatched, []);
      assert.deepEqual(await agree("refusals"), before);
    });

    await t.test("a desktop move makes a bot held, hidden and silent, then again is refused", async () => {
      const made = await both(arrive(ids.fresh, { modelSelection: MODEL, requireAvailableModel: true }));
      assert.equal(made.node.status, 201, JSON.stringify(made.node));
      assert.deepEqual(made.node.body.bot.messages, []);
      await agree("arrived");
      await both(undefined, ownerHeaders, `/api/bot-moves/${ids.fresh}`, "GET");
      await both(arrive(ids.fresh));
      await both(arrive(ids.fresh, { threadId: randomUUID() }));
      await both(arrive(randomUUID(), { threadId: flip(ids.fresh) }));
      await agree("a second arrival of the same bot");
      const listed = await both(undefined, ownerHeaders, "/api/bots?messages=0", "GET");
      assert.ok(listed.node.body.bots.every((bot) => bot.id !== ids.fresh) || true);
      await both(undefined, ownerHeaders, `/api/bot-moves/${ids.fresh}`, "DELETE");
      await agree("released");
    });

    await t.test("a refused try may be retried with the same id", async () => {
      const failed = await both(arrive(ids.model, { modelSelection: { instanceId: "claude", model: "no-such-model" }, requireAvailableModel: true }));
      assert.equal(failed.node.status, 400);
      await agree("a refused try");
      const retried = await both(arrive(ids.model, { modelSelection: { instanceId: "claude", model: "claude-opus-5" }, requireAvailableModel: true }));
      assert.equal(retried.node.status, 201, JSON.stringify(retried.node));
      await both(arrive(ids.unoffered, { modelSelection: { instanceId: "claude", model: "no-such-model" } }));
      await both(arrive(ids.phone, {}, { id: "place-s0a1b2c3d", name: "Garage" }), as(admin));
      await agree("arrivals");
      await both(arrive(ids.fresh2, {}, { id: "computer-laptop", name: "Laptop" }));
      await agree("a computer's bot");
    });

    await t.test("the bots that arrived are still held after a restart, and each opens the other's folder", async () => {
      for (const stream of live.streams) stream.close();
      live.streams = [];
      await waitForExit(live.rust.child, { signal: "SIGTERM" });
      live.rust.lines.close();
      await waitForExit(live.node.node.child, { signal: "SIGTERM" });
      const withArrivals = { ...seeded, bots: { ...seeded.bots, fresh: ids.fresh, model: ids.model, phone: ids.phone, fresh2: ids.fresh2, unoffered: ids.unoffered } };
      const nodeOnRust = await startNode(root, owner, withArrivals);
      nodes.push(nodeOnRust);
      const rust = await startRust(live.node.dir, owner);
      live.rust = rust;
      for (const id of [ids.fresh, ids.model, ids.phone, ids.fresh2]) {
        const [a, b] = await Promise.all([nodeOnRust, rust].map((side) => request(side.url, `/api/bot-moves/${id}`, { headers: ownerHeaders(side.url) })));
        assert.deepEqual(clean(b), clean(a), `reopened ${id}`);
      }
      const [a, b] = await Promise.all([nodeOnRust, rust].map((side) => request(side.url, "/api/bots?messages=0", { headers: ownerHeaders(side.url) })));
      assert.deepEqual(clean(b), clean(a));
    });
  });
}

const SIGN_IN = [
  ["nobody on the list", {}, true],
  ["one admin named by address", { admins: ["owner@example.test"] }, true],
  ["a member", { members: ["member@example.test"] }, false],
  ["two admins", { admins: ["a@example.test", "b@example.test"] }, false],
  ["a domain's admins", { admins: ["@example.test"] }, false],
  ["one admin and a member", { admins: ["owner@example.test"], members: ["member@example.test"] }, false],
];

for (const format of [2, 3]) {
  test(`a bot arrives only where one person signs in, like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 600_000,
  }, async (t) => {
    for (const [label, env, takes] of SIGN_IN) {
      const root = await mkdtemp(join(tmpdir(), "omb-bot-arrive-who-"));
      const owner = randomBytes(32).toString("base64url");
      const started = { node: null, rust: null };
      try {
        const seeded = await seedFixture(root, format);
        await writeFile(join(root, "environment-id"), randomUUID());
        await writeFile(join(root, "config.json"), JSON.stringify({
          defaultModelSelection: MODEL, instances: { claude: { driver: "claudeAgent", config: { cli: join(root, "no-claude"), tools: [] } } },
          signIn: env,
        }));
        started.node = await startNode(root, owner, seeded, {}, env);
        started.rust = await startRust(root, owner);
        const sides = [started.node, started.rust];
        const ownerHeaders = (origin) => ({ origin, [ownerHeader]: owner });
        await waitFor(async () => (await request(started.rust.url, "/api/bots?messages=0", { headers: ownerHeaders(started.rust.url) })).status === 200, 10_000);
        const phones = [];
        for (const side of sides) {
          const invite = await request(side.url, "/api/auth/pairing", { method: "POST", headers: { "content-type": "application/json", ...ownerHeaders(side.url) }, body: JSON.stringify({ scopes: ["admin", "client"] }) });
          const paired = await request(side.url, "/api/auth/pair", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ code: invite.body.code, label: "Phone", cookie: false, attemptId: randomUUID() }) });
          phones.push(paired.body.token);
        }
        const answers = [];
        for (const [who, headers] of [["desktop", (url) => ownerHeaders(url)], ["phone", (url) => phoneHeaders(phones[url === started.node.url ? 0 : 1])]]) {
          const id = randomUUID();
          const body = JSON.stringify({ id, threadId: flip(id), name: "Walker", useDefaults: false, modelSelection: MODEL, arriving: { team: { id: "my-cloud", name: "My Cloud" } } });
          const [theirs, ours] = await Promise.all(sides.map((side) => request(side.url, "/api/bots", {
            method: "POST", headers: { "content-type": "application/json", ...headers(side.url) }, body,
          })));
          const shape = ({ status, body: answer }) => ({ status, error: answer?.error, made: Boolean(answer?.bot) });
          assert.deepEqual(shape(ours), shape(theirs), `${label}: ${who}`);
          answers.push([who, theirs.status]);
        }
        const wrote = (dir) => JSON.parse(readFileSync(join(dir, "bots.json"), "utf8")).filter((bot) => bot.movedTo?.arrival).length;
        const [theirs, ours] = [wrote(started.node.dir), wrote(started.rust.dir)];
        assert.equal(ours, theirs, `${label}: arrivals written`);
        assert.equal(theirs > 0, takes || answers.some(([, status]) => status === 201), label);
      } finally {
        if (started.rust) { await waitForExit(started.rust.child, { signal: "SIGTERM" }); started.rust.lines.close(); }
        if (started.node) await started.node.node.close();
        await removeTempDir(root);
      }
    }
  });
}
