import assert from "node:assert/strict";
import { execFile, execFileSync, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync } from "node:fs";
import { createServer } from "node:http";
import { createServer as createSecureServer } from "node:https";
import { copyFile, mkdtemp, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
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

const tree = async (dir, rel = "") => {
  const out = [];
  for (const entry of await readdir(join(dir, rel), { withFileTypes: true }).catch(() => [])) {
    const path = join(rel, entry.name);
    if (entry.isDirectory()) out.push(...await tree(dir, path)); else out.push(path);
  }
  return out.sort();
};
const jsonHeaders = (extra = {}) => ({ "content-type": "application/json", ...extra });
const MASKED_KEYS = new Set(["at", "seenAt", "lapseAt", "hold"]);

/** A record or an answer with what differs by nature (times, ids, addresses, sign-ins) named alike. */
function scrub(value, pairs = []) {
  let text = JSON.stringify(value, (key, inner) => MASKED_KEYS.has(key) && typeof inner === "number" ? "<ms>" : key === "sessionId" ? "<session>" : inner);
  for (const [from, to] of pairs) if (from) text = text.split(from).join(to);
  return JSON.parse(text);
}

async function startPlace(kind, format, { files = {}, port } = {}) {
  const root = await mkdtemp(join(tmpdir(), "omb-bot-link-dial-"));
  const owner = randomBytes(32).toString("base64url");
  const seeded = await seedFixture(root, format);
  const environment = randomUUID();
  await writeFile(join(root, "environment-id"), environment);
  for (const [name, content] of Object.entries(files)) await writeFile(join(root, name), typeof content === "function" ? content(environment) : content);
  const place = { kind, root, owner, environment, format, seeded, files: Object.keys(files) };
  if (kind === "node") {
    const node = await startNode(root, owner, seeded, {}, undefined, place.files);
    Object.assign(place, { node, url: node.url, dir: node.dir });
  } else {
    const rust = await startRust(root, owner, port ? { OMB_PORT: String(port) } : {});
    Object.assign(place, { rust, url: rust.url, dir: root });
    await waitFor(async () => (await request(rust.url, "/api/bots?messages=0", { headers: { origin: rust.url, [ownerHeader]: owner } })).status === 200, 10_000);
  }
  place.desk = { origin: place.url, [ownerHeader]: owner };
  place.phone = (await pairPhones([place], owner, ["admin"], "Admin phone"))[0];
  place.close = async () => {
    if (place.kind === "node") await place.node.node.close();
    else if (place.rust.child.exitCode === null) { await waitForExit(place.rust.child, { signal: "SIGTERM" }); place.rust.lines.close(); }
    await removeTempDir(root);
  };
  place.stopRust = async () => { await waitForExit(place.rust.child, { signal: "SIGTERM" }); place.rust.lines.close(); };
  place.startRust = async (env = {}) => {
    place.rust = await startRust(root, owner, env);
    place.url = place.rust.url;
    place.desk = { origin: place.url, [ownerHeader]: owner };
    await waitFor(async () => (await request(place.url, "/api/bots?messages=0", { headers: place.desk })).status === 200, 10_000);
  };
  return place;
}

const put = (place, body) => request(place.url, "/api/bot-link", { method: "PUT", headers: jsonHeaders(place.desk), body: typeof body === "string" ? body : JSON.stringify(body) });
const state = (place, path = "/api/bot-link") => request(place.url, path, { headers: place.desk });
const recordOf = async (place) => JSON.parse(await readFile(join(place.dir, "bot-link.json"), "utf8"));
const recordText = (place) => readFile(join(place.dir, "bot-link.json"), "utf8").catch(() => null);
const endedOf = async (place) => JSON.parse(await readFile(join(place.dir, "bot-link-ended.json"), "utf8").catch(() => "null"));

async function pairAt(far, dialer, kind = "computer") {
  const answer = await request(far.url, "/api/bot-link/pair", { method: "POST", headers: jsonHeaders(phoneHeaders(far.phone.token)), body: JSON.stringify({ computer: { id: dialer.environment, name: "Dialer" }, name: "Far", kind }) });
  assert.equal(answer.status, 200, JSON.stringify(answer));
  return answer.body;
}
const turnOn = (dialer, far, paired, extra = {}) => put(dialer, { on: true, kind: "computer", origin: far.url, token: paired.token, name: "Desk", peer: { id: far.environment, name: paired.place.name }, environmentId: far.environment, ...extra });

const keyOf = (id) => createHash("sha256").update(id).digest("hex").slice(0, 8);

const linkOf = async (place, far) => (await state(place)).body.links?.find((one) => one.key === keyOf(far.environment));
const online = (place, far, wanted = true) => waitFor(async () => (await linkOf(place, far))?.online === wanted, 30_000);

for (const format of [2, 3]) {
  test(`PUT /api/bot-link turns a link to a server on and off like pinned Node on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const places = [await startPlace("node", format), await startPlace("rust", format)];
    t.after(() => Promise.all(places.map((place) => place.close())));
    const [node, rust] = places;
    const FAR = { id: "far-place-1", name: "Far" };
    const nowhere = "http://127.0.0.1:9";
    const body = (extra = {}) => ({ on: true, kind: "server", origin: nowhere, token: "t".repeat(24), name: "Desk", peer: FAR, environmentId: FAR.id, ...extra });
    const pairs = () => [[node.environment, "<self>"], [rust.environment, "<self>"], [keyOf(FAR.id), "<key>"]];
    const same = async (what, method, path, payload) => {
      const [theirs, ours] = await Promise.all(places.map((place) => request(place.url, path, { method, headers: payload === undefined ? place.desk : jsonHeaders(place.desk), body: payload === undefined ? undefined : typeof payload === "string" ? payload : JSON.stringify(payload) })));
      assert.deepEqual(scrub(ours, pairs()), scrub(theirs, pairs()), what);
      return ours;
    };
    const sameRecord = async (what) => assert.deepEqual(scrub(JSON.parse((await recordText(rust)) ?? "null"), pairs()), scrub(JSON.parse((await recordText(node)) ?? "null"), pairs()), what);

    await t.test("what is asked must be said, and where", async () => {
      for (const [what, payload] of [
        ["nothing", "{}"], ["not JSON", "{"], ["an extra key", body({ more: 1 })], ["a short token", body({ token: "short" })], ["no kind", { ...body(), kind: undefined }],
        ["a name that is empty", body({ name: " " })], ["another identity", body({ environmentId: "other" })], ["an address that is not https or ours", body({ origin: "http://example.com" })],
        ["an address with a path", body({ origin: "http://127.0.0.1:9/x" })], ["a tunnel that is not ours", body({ via: "tunnel", origin: "http://100.64.0.1:3000" })], ["a tunnel word that is not one", body({ via: "wire" })],
      ]) await same(what, "PUT", "/api/bot-link", payload);
      assert.equal(await recordText(node), null);
      assert.equal(await recordText(rust), null);
    });

    await t.test("a place that asks this one is not asked back, and one that is asked does not ask", async () => {
      const asking = (id) => Promise.all(places.map((place) => request(place.url, "/api/bot-link/pair", { method: "POST", headers: jsonHeaders(phoneHeaders(place.phone.token)), body: JSON.stringify({ computer: { id, name: "Other" }, name: "Desk", kind: "computer" }) })));
      const [a, b] = await asking("other-computer");
      assert.equal(a.status, 200);
      assert.equal(b.status, 200);
      await same("on for a place that asks", "PUT", "/api/bot-link", body({ peer: { id: "other-computer", name: "Other" }, environmentId: "other-computer" }));
      await same("on beside it", "PUT", "/api/bot-link", body());
      await sameRecord("a record of both sides");
      await same("status of both", "GET", "/api/bot-link");
      await same("bots of both", "GET", "/api/bot-link/bots");
      const [c, d] = await asking(FAR.id);
      assert.deepEqual(scrub(d, pairs()), scrub(c, pairs()));
      assert.equal(d.status, 409);
      await same("all asked off", "PUT", "/api/bot-link", { on: false });
      await sameRecord("what asks stays");
      await Promise.all(places.map((place) => request(place.url, "/api/bot-link/pair", { method: "DELETE", headers: phoneHeaders(place.phone.token) })));
      assert.equal(await recordText(node), null);
      assert.equal(await recordText(rust), null);
    });

    await t.test("turning a link on keeps one record, and again changes nothing", async () => {
      const on = await same("on", "PUT", "/api/bot-link", body());
      assert.equal(on.body.links[0].role, "dialer");
      assert.equal(on.body.links[0].online, false);
      await sameRecord("the record");
      await same("status", "GET", "/api/bot-link");
      await same("on again", "PUT", "/api/bot-link", body());
      await sameRecord("the record after");
      assert.equal(await endedOf(rust), null);
      assert.equal((await recordOf(rust)).links[keyOf(FAR.id)].token, "t".repeat(24));
      assert.equal(((await stat(join(rust.dir, "bot-link.json"))).mode & 0o777), 0o600, "private to its owner");
    });

    await t.test("a link to the same place at another address replaces it and remembers the old one", async () => {
      await same("replaced", "PUT", "/api/bot-link", body({ origin: "http://127.0.0.1:10", token: "u".repeat(24) }));
      await sameRecord("the record");
      const [theirs, ours] = [await endedOf(node), await endedOf(rust)];
      assert.deepEqual(scrub(ours, pairs()), scrub(theirs, pairs()));
      assert.equal(ours[0].origin, nowhere);
      await same("status", "GET", "/api/bot-link");
    });

    await t.test("ten places at most", async () => {
      for (let n = 0; n < 9; n += 1) await same(`place ${n}`, "PUT", "/api/bot-link", body({ peer: { id: `far-n-${n}`, name: `Far ${n}` }, environmentId: `far-n-${n}`, origin: `http://127.0.0.1:${20 + n}` }));
      await same("the eleventh", "PUT", "/api/bot-link", body({ peer: { id: "far-n-last", name: "Last" }, environmentId: "far-n-last" }));
      await sameRecord("the record");
    });

    await t.test("turning one place off keeps the others, and the last takes the record", async () => {
      await same("one off", "PUT", "/api/bot-link", { on: false, peer: `s${keyOf(FAR.id)}` });
      await same("a place that is not linked", "PUT", "/api/bot-link", { on: false, peer: "s12345678" });
      await same("the Cloud", "PUT", "/api/bot-link", { on: false, peer: "cloud" });
      await sameRecord("the record");
      await same("all off", "PUT", "/api/bot-link", { on: false });
      assert.equal(await recordText(node), null);
      assert.equal(await recordText(rust), null);
      await same("status", "GET", "/api/bot-link");
    });

    await t.test("a tunnel's link waits for the app to say it is up", async () => {
      const tunnel = { via: "tunnel", origin: "http://127.0.0.1:11" };
      await same("on", "PUT", "/api/bot-link", body(tunnel));
      await same("down", "PUT", "/api/bot-link", { tunnel: "down", peer: keyOf(FAR.id) });
      await same("up", "PUT", "/api/bot-link", { tunnel: "up", peer: `s${keyOf(FAR.id)}` });
      await same("for a place that has none", "PUT", "/api/bot-link", { tunnel: "up", peer: "12345678" });
      await sameRecord("the record");
      await same("off", "PUT", "/api/bot-link", { on: false });
    });

    await t.test("a link to an https address is kept as Node keeps it", async () => {
      const secure = body({ origin: "https://127.0.0.1:9", token: "s".repeat(24) });
      await same("on", "PUT", "/api/bot-link", secure);
      await sameRecord("the record");
      await same("status", "GET", "/api/bot-link");
      await same("off", "PUT", "/api/bot-link", { on: false });
    });

    await t.test("what Rust does not serve is refused in words and writes nothing", async () => {
      const endedBefore = await endedOf(rust);
      const cloud = { on: true, origin: "https://cloud.example.test", token: "c".repeat(24), name: "Desk", cloud: { id: "cloud-1", name: "My Cloud" } };
      const answer = await put(rust, cloud);
      assert.equal(answer.status, 501, JSON.stringify(answer));
      assert.match(answer.body.error, /Nothing was changed\./u);
      assert.equal(await recordText(rust), null);
      assert.deepEqual(await endedOf(rust), endedBefore);
    });
  });
}

const seen = async (place) => (await state(place, "/api/bot-link/bots")).body.bots;
const peerRow = async (place, other) => (await state(place)).body.links?.find((one) => one.environmentId === other.environment);

for (const format of [2, 3]) {
  test(`a Rust place asks a real Node server as a Node place does, and again after a restart, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const far = await startPlace("node", format);
    const dialers = [await startPlace("node", format), await startPlace("rust", format)];
    t.after(() => Promise.all([far, ...dialers].map((place) => place.close())));
    const [asNode, asRust] = dialers;
    const paired = [await pairAt(far, asNode), await pairAt(far, asRust)];
    const pairs = () => [[asNode.environment, "<self>"], [asRust.environment, "<self>"], [far.environment, "<far>"], [far.url, "<origin>"], [paired[0].token, "<token>"], [paired[1].token, "<token>"]];
    const both = (act) => Promise.all(dialers.map((place, i) => act(place, i)));

    const on = await both((place, i) => turnOn(place, far, paired[i]));
    assert.deepEqual(on.map((one) => one.status), [200, 200]);
    assert.deepEqual(scrub(on[1], pairs()), scrub(on[0], pairs()), "the answer to turning on");
    await Promise.all(dialers.map((place) => online(place, far)));

    await t.test("both are online and read the same of the server", async () => {
      const [theirs, ours] = (await both((place) => state(place))).map((one) => scrub(one, pairs()));
      theirs.body.bots = ours.body.bots = 0;
      for (const one of [theirs, ours]) one.body.links.forEach((link) => { link.bots = 0; });
      assert.deepEqual(ours, theirs);
      const listed = await both((place) => seen(place));
      assert.ok(listed[1].length > 0);
      assert.deepEqual(scrub(listed[1], pairs()), scrub(listed[0], pairs()), "the bots it offered");
      const farView = (await state(far)).body;
      assert.equal(farView.peers.length, 2);
      assert.ok(farView.peers.every((peer) => peer.online === true));
      const rustPeer = farView.peers.find((peer) => peer.id === asRust.environment);
      assert.equal(rustPeer.bots, 0, "Rust offers none of its bots");
      assert.ok(farView.peers.find((peer) => peer.id === asNode.environment).bots > 0);
    });

    await t.test("what each keeps is the same", async () => {
      const [theirs, ours] = (await both((place) => recordOf(place))).map((one) => scrub(one, pairs()));
      const link = (one) => one.links[keyOf(far.environment)];
      assert.equal(link(ours).level, 3);
      assert.deepEqual({ ...link(ours), token: "<token>" }, { ...link(theirs), token: "<token>" });
      for (const place of dialers) assert.equal((await stat(join(place.dir, "bot-link.json"))).mode & 0o777, 0o600);
    });

    await t.test("the token is nowhere it should not be", async () => {
      const text = JSON.stringify([await state(asRust), await seen(asRust)]);
      assert.ok(!text.includes(paired[1].token));
      assert.ok(!Buffer.concat(asRust.rust.err).toString().includes(paired[1].token));
    });

    await t.test("the server unlinks it: the link needs pairing, and pairing again brings it back", async () => {
      await Promise.all(dialers.map((place) => request(far.url, `/api/bot-link/pair?computer=${place.environment}`, { method: "DELETE", headers: phoneHeaders(far.phone.token) })));
      await Promise.all(dialers.map((place) => waitFor(async () => (await peerRow(place, far))?.needsPairing === true, 30_000)));
      const [theirs, ours] = (await both((place) => state(place))).map((one) => scrub(one, pairs()));
      assert.deepEqual(ours, theirs);
      paired[0] = await pairAt(far, asNode);
      paired[1] = await pairAt(far, asRust);
      const again = await both((place, i) => turnOn(place, far, paired[i]));
      assert.deepEqual(again.map((one) => one.status), [200, 200]);
      assert.equal(again[1].body.links[0].needsPairing, false);
      await Promise.all(dialers.map((place) => online(place, far)));
    });

    await t.test("Rust restarts: the link is asked again, and Node reads what Rust kept", async () => {
      const before = await recordText(asRust);
      await asRust.stopRust();
      await asRust.startRust();
      assert.equal(await recordText(asRust), before, "a restart writes nothing");
      await online(asRust, far);
      const mine = (await state(asRust)).body;
      const node = await startPlace("node", format, { files: { "bot-link.json": (environment) => before.split(asRust.environment).join(environment) } });
      t.after(() => node.close());
      const theirs = (await state(node)).body;
      for (const one of [mine, theirs]) one.links.forEach((link) => { link.online = false; link.needsPairing = false; });
      assert.deepEqual(scrub(theirs, [[node.environment, "<self>"], [asRust.environment, "<self>"]]), scrub(mine, [[asRust.environment, "<self>"]]));
    });

    await t.test("Rust reads what Node kept, and asks with it", async () => {
      const kept = await recordText(asNode);
      const rust = await startPlace("rust", format, { files: { "bot-link.json": (environment) => kept.split(asNode.environment).join(environment) } });
      t.after(() => rust.close());
      await online(rust, far);
      const [theirs, ours] = [(await state(asNode)).body, (await state(rust)).body].map((one) => scrub(one, [[asNode.environment, "<self>"], [rust.environment, "<self>"]]));
      for (const one of [theirs, ours]) { one.bots = 0; one.links.forEach((link) => { link.bots = 0; }); }
      assert.deepEqual(ours, theirs);
    });

    await t.test("turning it off leaves the server as it was", async () => {
      const off = await both((place) => put(place, { on: false }));
      assert.deepEqual(scrub(off[1], pairs()), scrub(off[0], pairs()));
      for (const place of dialers) assert.equal(await recordText(place), null);
    });
  });
}

const reply = (res, status, body, headers = {}) => { res.writeHead(status, { "content-type": "application/json", ...headers }); res.end(typeof body === "string" ? body : JSON.stringify(body)); };

async function fake(identity, sync) {
  const calls = [];
  const sockets = new Set();
  const server = createServer(async (req, res) => {
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const text = Buffer.concat(chunks).toString();
    let body = null;
    try { body = text ? JSON.parse(text) : null; } catch { /* not JSON */ }
    const call = { method: req.method, path: req.url, headers: req.headers, body, text, closed: false };
    res.on("close", () => { call.closed = true; });
    calls.push(call);
    try {
      if (call.path.startsWith("/.well-known/openmausbot/environment")) await identity(call, res);
      else await sync(call, res);
    } catch { res.destroy(); }
  });
  server.on("connection", (socket) => { sockets.add(socket); socket.on("close", () => sockets.delete(socket)); });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const url = `http://127.0.0.1:${server.address().port}`;
  return { url, calls, syncs: () => calls.filter((call) => call.path === "/api/bot-link/sync"), close: async () => { for (const socket of sockets) socket.destroy(); await new Promise((resolve) => server.close(resolve)); } };
}

const FAKE = { id: "fake-far-place", name: "Fake" };
const helloOf = (bots = []) => ({ t: "hello", place: { id: FAKE.id, name: FAKE.name }, bots });
const after = (ms, act) => (...args) => new Promise((resolve) => setTimeout(resolve, ms)).then(() => act(...args));
const tokenOf = () => `fake-${randomBytes(16).toString("hex")}`;
const dialFake = (place, far, token, extra = {}) => put(place, { on: true, kind: "computer", origin: far.url, token, name: "Desk", peer: FAKE, environmentId: FAKE.id, ...extra });
const fakeOnline = (place, wanted = true) => waitFor(async () => (await state(place)).body.links?.[0]?.online === wanted, 30_000);

for (const format of [2, 3]) {
  test(`what Rust sends and does when the other place misbehaves, beside pinned Node, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const dialers = [await startPlace("node", format), await startPlace("rust", format)];
    t.after(() => Promise.all(dialers.map((place) => place.close())));
    const [asNode, asRust] = dialers;
    const secret = tokenOf();
    let mode = "good";
    let session = "s1";
    const modes = {
      good: (call, res) => after(call.body?.fresh ? 0 : 250, () => reply(res, 200, { session, frames: [{ seq: 1, frame: helloOf() }] }))(),
      text: (call, res) => reply(res, 200, "not json"),
      list: (call, res) => reply(res, 200, []),
      shape: (call, res) => reply(res, 200, { session: "s", frames: "x" }),
      error: (call, res) => reply(res, 500, { error: "no" }),
      redirect: (call, res) => { res.writeHead(302, { location: `${other.url}/api/bot-link/sync` }); res.end(); },
      large: (call, res) => reply(res, 200, JSON.stringify({ session: "s", frames: [], pad: "x".repeat(5 * 1024 * 1024) })),
      refused: (call, res) => reply(res, 401, { error: "no" }),
      silent: () => {},
    };
    const other = await fake(() => {}, () => {});
    const far = await fake((call, res) => reply(res, 200, { environmentId: FAKE.id }), (call, res) => modes[mode](call, res));
    t.after(() => Promise.all([far.close(), other.close()]));
    const pairs = () => [[asNode.environment, "<self>"], [asRust.environment, "<self>"], [far.url, "<origin>"], [secret, "<token>"]];

    await t.test("each asks as the other does", async () => {
      const own = new Map(dialers.map((place) => [place, tokenOf()]));
      const on = await Promise.all(dialers.map((place) => dialFake(place, far, own.get(place))));
      assert.deepEqual(on.map((one) => one.status), [200, 200]);
      await Promise.all(dialers.map((place) => fakeOnline(place)));
      await waitFor(async () => far.syncs().length >= 4, 30_000);
      const asked = (place) => far.syncs().filter((call) => call.headers.authorization === `Bearer ${own.get(place)}`);
      const pairs = () => [[asNode.environment, "<self>"], [asRust.environment, "<self>"], [far.url, "<origin>"], [own.get(asNode), "<token>"], [own.get(asRust), "<token>"]];
      const [theirs, ours] = dialers.map(asked);
      assert.ok(theirs.length > 1 && ours.length > 1);
      const shape = (call) => ({
        method: call.method, path: call.path,
        headers: Object.fromEntries(["content-type", "accept", "authorization", "origin", "x-omb-bot-link", "x-omb-background", "cache-control", "pragma"].map((name) => [name, name === "authorization" ? call.headers[name]?.replace(/fake-\w+/u, "<token>") : call.headers[name]])),
        body: scrub(call.body, pairs()),
      });
      const clean = (call) => { const one = shape(call); if (one.body.frames?.[0]?.bots) one.body.frames[0].bots = []; return one; };
      assert.deepEqual(clean(ours[0]), clean(theirs[0]), "the first request");
      assert.equal(ours[0].headers.authorization, `Bearer ${own.get(asRust)}`);
      assert.equal(ours[0].body.fresh, true);
      assert.deepEqual(Object.keys(ours[0].body), Object.keys(theirs[0].body));
      const quiet = (place) => asked(place).find((call) => call.body.fresh !== true);
      assert.ok(ours.length > 1 && theirs.length > 1);
      const later = (list) => list.find((call) => call.body.fresh === false);
      assert.equal(later(ours)?.body.ack, 1);
      assert.equal(later(ours)?.body.wait, later(theirs)?.body.wait, "it holds the request for as long");
      assert.ok(quiet(asRust));
      const firstIdentity = far.calls.find((call) => call.path.includes("environment"));
      assert.equal(firstIdentity.headers.authorization, undefined, "who answers is asked with no sign-in");
    });

    await t.test("an answer that is not one is a failure, retried slowly, never a link", async () => {
      await Promise.all(dialers.map((place) => put(place, { on: false })));
      for (const bad of ["text", "list", "shape", "error", "redirect", "large"]) {
        mode = bad;
        far.calls.length = 0; other.calls.length = 0;
        assert.equal((await dialFake(asRust, far, secret)).status, 200);
        await waitFor(async () => far.syncs().length >= 2, 30_000);
        const link = (await state(asRust)).body.links[0];
        assert.equal(link.online, false, bad);
        assert.equal(link.needsPairing, false, bad);
        assert.ok(far.syncs().length < 5, `${bad}: retried ${far.syncs().length} times, not hammered`);
        assert.equal(other.calls.length, 0, `${bad}: a redirect is not followed`);
        await put(asRust, { on: false });
      }
      mode = "good";
      assert.equal((await dialFake(asRust, far, secret)).status, 200);
      await fakeOnline(asRust);
      await put(asRust, { on: false });
    });

    await t.test("a refused sign-in needs pairing and is not asked again until turned on", async () => {
      mode = "refused";
      far.calls.length = 0;
      await Promise.all(dialers.map((place) => dialFake(place, far, secret)));
      await Promise.all(dialers.map((place) => waitFor(async () => (await state(place)).body.links?.[0]?.needsPairing === true, 30_000)));
      const [theirs, ours] = (await Promise.all(dialers.map((place) => state(place)))).map((one) => scrub(one, pairs()));
      assert.deepEqual(ours, theirs);
      const count = far.syncs().length;
      await new Promise((resolve) => setTimeout(resolve, 3_000));
      assert.equal(far.syncs().length, count, "nothing more is asked");
      mode = "good";
      await dialFake(asRust, far, secret);
      await fakeOnline(asRust);
      assert.equal((await state(asRust)).body.links[0].needsPairing, false);
      await Promise.all(dialers.map((place) => put(place, { on: false })));
    });

    await t.test("the other place's end of the link ends this one's", async () => {
      mode = "good";
      const saying = modes.good;
      modes.good = (call, res) => reply(res, 200, { session, frames: [{ seq: 1, frame: helloOf() }, { seq: 2, frame: { t: "bye" } }] });
      await Promise.all(dialers.map((place) => dialFake(place, far, secret)));
      await Promise.all(dialers.map((place) => waitFor(async () => (await recordText(place)) === null, 30_000)));
      const [theirs, ours] = (await Promise.all(dialers.map((place) => state(place)))).map((one) => scrub(one, pairs()));
      assert.deepEqual(ours, theirs);
      modes.good = saying;
    });

    await t.test("a hand-off that comes is refused with a kept result, and nothing is fetched", async () => {
      const handoff = { t: "handoff", id: "h-1", to: "some-bot", from: { botId: "far-bot", name: "Far Bot", threadId: "far-thread" }, thread: "t1", text: "do it", mode: "work", origin: { kind: "person" }, files: [{ name: "a.txt", mime: "text/plain", kind: "file", bytes: 3 }] };
      let step = 0;
      modes.good = (call, res) => {
        step += 1;
        const frames = step === 1 ? [{ seq: 1, frame: helloOf() }, { seq: 2, frame: handoff }, { seq: 3, frame: handoff }] : step === 3 ? [{ seq: 4, frame: { t: "done", id: "h-1" } }] : [];
        return after(step === 1 ? 0 : 250, () => reply(res, 200, { session, frames }))();
      };
      far.calls.length = 0;
      await dialFake(asRust, far, secret);
      await waitFor(async () => far.syncs().some((call) => call.body?.frames?.some((frame) => frame.t === "result")), 30_000);
      const results = far.syncs().flatMap((call) => call.body.frames).filter((frame) => frame.t === "result");
      assert.ok(results.every((frame) => frame.id === "h-1" && frame.ok === false && frame.outcome === "refused"));
      assert.equal(Object.keys((await recordOf(asRust)).work).length, 1, "one row, though it came twice");
      assert.deepEqual(far.calls.filter((call) => call.path.includes("/file")), []);
      await waitFor(async () => (await recordOf(asRust)).work?.["h-1"]?.ackedAt !== undefined, 30_000);
      const kept = (await recordOf(asRust)).work["h-1"];
      assert.equal(kept.peer, keyOf(FAKE.id));
      assert.equal(kept.done.outcome, "refused");
      assert.deepEqual(await spoolOf(asRust.dir), []);
      await put(asRust, { on: false });
    });

    await t.test("a new session of the other place starts a fresh one here", async () => {
      step: {
        far.calls.length = 0;
        modes.good = (call, res) => after(call.body?.fresh ? 0 : 250, () => reply(res, 200, { session, frames: [{ seq: 1, frame: helloOf() }] }))();
        await dialFake(asRust, far, secret);
        await fakeOnline(asRust);
        session = "s2";
        await waitFor(async () => far.syncs().filter((call) => call.body.fresh === true).length >= 2, 30_000);
        break step;
      }
      await put(asRust, { on: false });
    });

    await t.test("another place at the address gets nothing: no sign-in is sent and the link needs pairing", async () => {
      const liar = await fake((call, res) => reply(res, 200, { environmentId: "someone-else" }), (call, res) => reply(res, 200, { session: "x", frames: [] }));
      t.after(() => liar.close());
      await dialFake(asRust, liar, secret);
      await waitFor(async () => (await state(asRust)).body.links?.[0]?.changed === true, 30_000);
      const link = (await state(asRust)).body.links[0];
      assert.deepEqual([link.needsPairing, link.changed, link.online], [true, true, false]);
      assert.deepEqual(liar.calls.filter((call) => call.headers.authorization), [], "the token went nowhere");
      await new Promise((resolve) => setTimeout(resolve, 2_500));
      assert.equal(liar.calls.length, 1);
      await put(asRust, { on: false });
    });

    await t.test("a request held open ends when the link is turned off", async () => {
      mode = "silent";
      modes.silent = () => {};
      const held = await fake((call, res) => reply(res, 200, { environmentId: FAKE.id }), () => {});
      t.after(() => held.close());
      await dialFake(asRust, held, secret);
      await waitFor(async () => held.syncs().length === 1, 30_000);
      assert.equal(held.syncs()[0].closed, false);
      await put(asRust, { on: false });
      await waitFor(async () => held.syncs()[0].closed === true, 10_000);
      await new Promise((resolve) => setTimeout(resolve, 2_500));
      assert.equal(held.syncs().length, 1, "nothing asks again");
    });

    await t.test("the sign-in is in no log, answer or file but its own", async () => {
      const stderr = Buffer.concat(asRust.rust.err).toString();
      assert.ok(!stderr.includes(secret), "not in what Rust logged");
      assert.ok(stderr.includes("could not be reached") || stderr.includes("not the one"), "what it logged was words");
      for (const name of await readdir(asRust.dir)) if (name !== "bot-link.json" && !name.endsWith(".db") && !name.includes("wal")) {
        const text = await readFile(join(asRust.dir, name), "utf8").catch(() => "");
        if (text.includes(secret)) assert.equal(name, "bot-link-ended.json");
      }
    });
  });
}

const spoolOf = async (dir) => (await tree(dir)).filter((path) => path.startsWith("bot-link-files"));

const freePort = () => new Promise((resolve) => { const probe = createServer(); probe.listen(0, "127.0.0.1", () => { const { port } = probe.address(); probe.close(() => resolve(port)); }); });

for (const format of [2, 3]) {
  test(`a Rust place asks a Rust server, which restarts, answers as another place, and is asked again on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const port = await freePort();
    const far = await startPlace("rust", format, { port });
    const dialer = await startPlace("rust", format);
    t.after(() => Promise.all([far, dialer].map((place) => place.close())));
    const paired = await pairAt(far, dialer, "server");
    assert.equal((await turnOn(dialer, far, paired, { kind: "server" })).status, 200);
    await online(dialer, far);

    await t.test("both see the link, and the dialer's record is kept private", async () => {
      const row = (await state(far)).body.peers[0];
      assert.deepEqual([row.id, row.online], [dialer.environment, true]);
      const link = await linkOf(dialer, far);
      assert.deepEqual([link.role, link.kind, link.online, link.needsPairing], ["dialer", "server", true, false]);
      assert.ok(!JSON.stringify([await state(dialer), await state(far)]).includes(paired.token));
    });

    await t.test("the server restarts at its address: the same sign-in is asked again", async () => {
      await far.stopRust();
      await online(dialer, far, false);
      await far.startRust({ OMB_PORT: String(port) });
      await online(dialer, far);
      assert.equal((await linkOf(dialer, far)).needsPairing, false);
      assert.equal((await state(far)).body.peers[0].online, true);
    });

    await t.test("another place answers at the address: nothing is sent to it", async () => {
      await far.stopRust();
      await writeFile(join(far.root, "environment-id"), randomUUID());
      await far.startRust({ OMB_PORT: String(port) });
      await waitFor(async () => (await linkOf(dialer, far))?.changed === true, 40_000);
      const link = await linkOf(dialer, far);
      assert.deepEqual([link.needsPairing, link.changed, link.online], [true, true, false]);
      await new Promise((resolve) => setTimeout(resolve, 1_500));
      assert.equal((await state(far)).body.on, false, "its record of the link is not this place's");
      assert.ok(!Buffer.concat(dialer.rust.err).toString().includes(paired.token));
    });

    await t.test("the dialer restarts: it asks again once the link is turned on again", async () => {
      await dialer.stopRust();
      await dialer.startRust();
      await waitFor(async () => (await linkOf(dialer, far))?.changed === true, 40_000);
    });
  });
}

for (const format of [2, 3]) {
  test(`several links at once, beside a place that asks, are kept apart like pinned Node's on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const fars = [await startPlace("node", format), await startPlace("node", format)];
    const dialers = [await startPlace("node", format), await startPlace("rust", format)];
    t.after(() => Promise.all([...fars, ...dialers].map((place) => place.close())));
    const pairs = () => [...dialers.map((place) => [place.environment, "<self>"]), ...fars.flatMap((far, i) => [[far.environment, `<far${i}>`], [far.url, `<origin${i}>`]])];
    const paired = [];
    for (const [i, place] of dialers.entries()) {
      paired.push([]);
      for (const far of fars) paired[i].push(await pairAt(far, place));
      const asking = await request(place.url, "/api/bot-link/pair", { method: "POST", headers: jsonHeaders(phoneHeaders(place.phone.token)), body: JSON.stringify({ computer: { id: "asker", name: "Asker" }, name: "Desk", kind: "computer" }) });
      assert.equal(asking.status, 200);
    }
    for (const [i, place] of dialers.entries()) for (const [j, far] of fars.entries()) assert.equal((await turnOn(place, far, paired[i][j])).status, 200);
    await Promise.all(dialers.flatMap((place) => fars.map((far) => online(place, far))));
    const alike = async (what) => {
      const [theirs, ours] = (await Promise.all(dialers.map((place) => state(place)))).map((one) => scrub(one, pairs()));
      for (const one of [theirs, ours]) { one.body.bots = 0; one.body.links.forEach((link) => { link.bots = 0; }); one.body.peers.forEach((peer) => { peer.bots = 0; }); }
      assert.deepEqual(ours, theirs, what);
    };
    await alike("both links and the asker");
    const [mine] = [dialers[1]];
    assert.equal((await state(mine)).body.links.length, 3);

    await t.test("one is turned off, and the other stays online", async () => {
      const off = await Promise.all(dialers.map((place) => put(place, { on: false, peer: `s${keyOf(fars[0].environment)}` })));
      assert.deepEqual(scrub(off[1], pairs()), scrub(off[0], pairs()));
      assert.equal((await linkOf(mine, fars[1])).online, true);
      assert.equal(await linkOf(mine, fars[0]), undefined);
      await alike("after");
    });

    await t.test("the other asks again after Rust restarts", async () => {
      await mine.stopRust();
      await mine.startRust();
      await online(mine, fars[1]);
      assert.equal((await state(mine)).body.links.length, 2);
    });

    await t.test("turning every link it asks off keeps what asks it", async () => {
      const off = await Promise.all(dialers.map((place) => put(place, { on: false })));
      assert.deepEqual(scrub(off[1], pairs()), scrub(off[0], pairs()));
      const record = await recordOf(mine);
      assert.equal(record.links, undefined);
      assert.equal(Object.keys(record.peers).length, 1);
    });
  });
}

test("a place with no link asks nothing, and a link that is a month old is still asked", { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
  const quiet = await startPlace("rust", 3);
  t.after(() => quiet.close());
  await new Promise((resolve) => setTimeout(resolve, 2_000));
  const pid = quiet.rust.child.pid;
  let held = "";
  try { held = execFileSync("lsof", ["-nP", "-a", "-p", String(pid), "-iTCP"], { encoding: "utf8" }); } catch (error) { held = String(error.stdout ?? ""); }
  const lines = held.split("\n").filter((line) => line.includes("TCP"));
  assert.ok(lines.length >= 1);
  assert.ok(lines.every((line) => line.includes("(LISTEN)") || line.includes("->127.0.0.1:") && line.includes("127.0.0.1:")), held);
  assert.ok(!lines.some((line) => line.includes("ESTABLISHED") && !line.includes("127.0.0.1")), "no connection leaves this machine");

  const old = (environment) => JSON.stringify({ v: 2, role: "dialer", self: { id: environment, name: "Desk" }, peers: {}, threads: {}, work: {}, links: { [keyOf("far-old")]: { place: { id: "far-old", name: "Old" }, bots: [], seenAt: Date.now() - 60 * 86_400_000, kind: "server", role: "dialer", origin: "http://127.0.0.1:9", token: "k".repeat(24), environmentId: "far-old" } } });
  const places = [await startPlace("node", 3, { files: { "bot-link.json": old } }), await startPlace("rust", 3, { files: { "bot-link.json": old } })];
  t.after(() => Promise.all(places.map((place) => place.close())));
  const [theirs, ours] = (await Promise.all(places.map((place) => state(place)))).map((one) => scrub(one, places.map((place) => [place.environment, "<self>"])));
  assert.deepEqual(ours, theirs);
  assert.equal(ours.body.links[0].name, "Old");
});

for (const format of [2, 3]) {
  test(`an old link that ended without a word is told once its place is linked again, like pinned Node, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const dialers = [await startPlace("node", format), await startPlace("rust", format)];
    t.after(() => Promise.all(dialers.map((place) => place.close())));
    const [asNode, asRust] = dialers;
    let byeStatus = 500;
    const welcome = (call, res) => reply(res, 200, call.body?.frames?.[0]?.t === "bye" ? {} : { session: "s1", frames: [{ seq: 1, frame: helloOf() }] });
    const ask = async (status) => { byeStatus = status; };
    const serve = (call, res) => call.body?.frames?.[0]?.t === "bye" ? reply(res, byeStatus, {}) : welcome(call, res);
    const a = await fake((call, res) => reply(res, 200, { environmentId: FAKE.id }), serve);
    const b = await fake((call, res) => reply(res, 200, { environmentId: FAKE.id }), serve);
    t.after(() => Promise.all([a.close(), b.close()]));
    const tokens = Object.fromEntries(["first", "second", "third"].map((name) => [name, tokenOf()]));
    const pairs = () => [[asNode.environment, "<self>"], [asRust.environment, "<self>"], [a.url, "<a>"], [b.url, "<b>"], ...Object.entries(tokens).map(([name, token]) => [token, `<${name}>`])];
    const byes = (place) => a.calls.filter((call) => call.body?.frames?.[0]?.t === "bye" && call.headers.authorization === `Bearer ${tokens.first}`);
    const endedNow = async () => (await Promise.all(dialers.map(async (place) => scrub(await endedOf(place), pairs()))));

    await ask(500);
    await Promise.all(dialers.map((place) => dialFake(place, a, tokens.first)));
    await Promise.all(dialers.map((place) => fakeOnline(place)));
    await Promise.all(dialers.map((place) => dialFake(place, b, tokens.second)));
    let [theirs, ours] = await endedNow();
    assert.deepEqual(ours, theirs, "the end is written down when the link moves");
    assert.equal(ours.length, 1);

    a.calls.length = 0;
    await Promise.all(dialers.map((place) => dialFake(place, a, tokens.third)));
    await waitFor(async () => byes().length >= 2, 30_000);
    const shape = (call) => ({ authorization: call.headers.authorization, origin: call.headers.origin, "content-type": call.headers["content-type"], background: call.headers["x-omb-background"], level: call.headers["x-omb-bot-link"], body: call.body });
    const [one, two] = byes();
    const [fromNode, fromRust] = [one, two].sort((x, y) => Number(x.headers["user-agent"] === undefined) - Number(y.headers["user-agent"] === undefined));
    assert.deepEqual(scrub(shape(fromRust), pairs()), scrub(shape(fromNode), pairs()), "the one request that says it is over");
    await new Promise((resolve) => setTimeout(resolve, 500));
    [theirs, ours] = await endedNow();
    assert.deepEqual(ours, theirs, "a place that cannot be told is told later");
    assert.deepEqual(ours.map((entry) => entry.origin), ["<a>", "<b>"], "the first at A stays, and the move away from B is written down too");

    await ask(200);
    const heard = (place) => put(place, { cloud: "awake", origin: a.url, heardAt: Date.now() });
    const answers = await Promise.all(dialers.map(heard));
    assert.deepEqual(scrub(answers[1], pairs()), scrub(answers[0], pairs()), "the word for an address");
    await waitFor(async () => (await endedNow()).every((one) => one?.length === 1), 30_000);
    [theirs, ours] = await endedNow();
    assert.deepEqual(ours, theirs, "what was told is forgotten, and only that");
    assert.equal(ours[0].origin, "<b>");
    assert.ok(byes().length >= 4);
  });

  test(`a repeated "up" for a link that needs pairing sends nothing, like pinned Node, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const dialers = [await startPlace("node", format), await startPlace("rust", format)];
    t.after(() => Promise.all(dialers.map((place) => place.close())));
    const far = await fake((call, res) => reply(res, 200, { environmentId: FAKE.id }), (call, res) => reply(res, 401, { error: "no" }));
    t.after(() => far.close());
    await Promise.all(dialers.map((place) => dialFake(place, far, tokenOf(), { via: "tunnel", origin: far.url })));
    await Promise.all(dialers.map((place) => waitFor(async () => (await state(place)).body.links?.[0]?.needsPairing === true, 30_000)));
    const counted = (place) => far.calls.filter((call) => call.headers.authorization !== undefined).length;
    const before = counted();
    assert.equal(before, 2);
    const key = keyOf(FAKE.id);
    for (let n = 0; n < 3; n += 1) {
      const answers = await Promise.all(dialers.map((place) => put(place, { tunnel: "up", peer: `s${key}` })));
      assert.deepEqual(scrub(answers[1], [[dialers[1].environment, "<self>"], [far.url, "<far>"]]), scrub(answers[0], [[dialers[0].environment, "<self>"], [far.url, "<far>"]]));
    }
    await new Promise((resolve) => setTimeout(resolve, 2_500));
    assert.equal(counted(), before, "nothing was sent again");
  });
}

for (const format of [2, 3]) {
  test(`a place that cannot prove who it is gets no sign-in over https, as with pinned Node, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const dir = await mkdtemp(join(tmpdir(), "omb-bot-link-tls-"));
    t.after(() => removeTempDir(dir));
    execFileSync("openssl", ["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-keyout", join(dir, "key.pem"), "-out", join(dir, "cert.pem"), "-subj", "/CN=self-made", "-days", "30", "-addext", "subjectAltName=IP:127.0.0.1"], { stdio: "ignore" });
    const requests = [];
    let refused = 0;
    const far = createSecureServer({ key: await readFile(join(dir, "key.pem")), cert: await readFile(join(dir, "cert.pem")) }, (req, res) => { requests.push(req.headers); res.end("{}"); });
    far.on("tlsClientError", () => { refused += 1; });
    await new Promise((resolve) => far.listen(0, "127.0.0.1", resolve));
    t.after(() => new Promise((resolve) => { far.close(resolve); far.closeAllConnections?.(); }));
    const dialers = [await startPlace("node", format), await startPlace("rust", format)];
    t.after(() => Promise.all(dialers.map((place) => place.close())));
    const origin = `https://127.0.0.1:${far.address().port}`;
    const on = await Promise.all(dialers.map((place) => put(place, { on: true, kind: "computer", origin, token: tokenOf(), name: "Desk", peer: FAKE, environmentId: FAKE.id })));
    assert.deepEqual(on.map((one) => one.status), [200, 200]);
    await waitFor(async () => refused >= 2, 30_000);
    const links = (await Promise.all(dialers.map((place) => state(place)))).map((one) => one.body.links[0]);
    assert.deepEqual(links.map((link) => link.online), [false, false]);
    assert.deepEqual(requests, [], "no request, with or without a sign-in, got through");
  });
}
