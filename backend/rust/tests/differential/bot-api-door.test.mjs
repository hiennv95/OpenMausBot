// Gives pinned Node and the Rust server the same calls at the Bot API's public door (`/hooks/api/bots/<id>/messages` on
// the webhook receiver) and compares the answers, the rows each leaves in bot-api.json and what the app's view shows.
// A call that passes every check would start a bot's turn: Node does, Rust answers 501 and records nothing, which the
// "passing calls" test pins.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { DatabaseSync } from "node:sqlite";
import { copyFileSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, importUpstream, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const SEED = "backend/rust/tests/fixtures/bot-api-door-seed.mjs";
const SIDES = ["node", "rust"];

async function seeded(t) {
  const root = await mkdtemp(join(tmpdir(), "omb-bot-api-door-"));
  t.after(() => removeTempDir(root));
  copyFileSync(fileURLToPath(new URL("../fixtures/bot-api-door-seed.mjs", import.meta.url)), upstreamPath(SEED));
  const { stdout } = await run(process.execPath, [upstreamPath(SEED), root], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  return { root, threads: JSON.parse(stdout.trim().split("\n").at(-1)) };
}

async function servers(t, root, { frozen = false, files = {} } = {}) {
  const owner = randomBytes(32).toString("base64url");
  let nodeDir;
  if (frozen) writeFileSync(join(root, "moved.json"), JSON.stringify({ v: 1, at: 1, place: "Studio" }));
  for (const [name, text] of Object.entries(files)) writeFileSync(join(root, name), text, { mode: 0o600 });
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_WEBHOOK_PORT: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
      nodeDir = copy;
      copyVerificationWorkspace(root, copy);
      mkdirSync(join(copy, "attachments"), { recursive: true });
      copyFileSync(join(root, "attachments", "stored.txt"), join(copy, "attachments", "stored.txt"));
      const db = new DatabaseSync(join(copy, "messages.db"));
      db.prepare("UPDATE messages SET json = replace(json, ?, ?)").run(root, copy);
      db.close();
      if (frozen) copyFileSync(join(root, "moved.json"), join(copy, "moved.json"));
      for (const name of Object.keys(files)) copyFileSync(join(root, name), join(copy, name));
    });
  t.after(() => node.close());
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", OMB_WEBHOOK_PORT: "0" } });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  let line = "";
  while (!line.startsWith("openmausbot server on ")) [line] = await once(stdout, "line", { signal: AbortSignal.timeout(10_000) });
  const rust = { url: line.split(" ").at(-1), dir: root, child };
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const headers = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  await waitFor(async () => (await fetch(`${rust.url}/api/auth/session`, { headers: { ...headers, origin: rust.url } })).status === 200, 3_000);
  const both = { owner, node: { url: node.info.url, dir: nodeDir }, rust };
  for (const side of SIDES) both[side].hooks = JSON.parse((await ask(both[side], owner, "GET", "/api/webhooks")).text).ingress.baseUrl;
  return both;
}

async function ask(server, owner, method, path, body) {
  const headers = { "sec-fetch-site": "same-origin", origin: server.url, [ownerHeader]: owner };
  const init = { method, headers, signal: AbortSignal.timeout(10_000) };
  if (body !== undefined) {
    headers["content-type"] = "application/json";
    init.body = JSON.stringify(body);
  }
  const response = await fetch(server.url + path, init);
  return { status: response.status, text: await response.text() };
}

async function door(server, path, { method = "POST", headers = {}, body } = {}) {
  const init = { method, headers, signal: AbortSignal.timeout(20_000) };
  if (body !== undefined) init.body = body;
  const response = await fetch(server.hooks + path, init);
  return {
    status: response.status, text: await response.text(),
    type: response.headers.get("content-type"), cache: response.headers.get("cache-control"), sniff: response.headers.get("x-content-type-options"),
  };
}

function normalizer() {
  const names = new Map();
  const name = (kind) => (value) => {
    if (!names.has(value)) names.set(value, `<${kind}${names.size}>`);
    return names.get(value);
  };
  return (text) => text
    .replace(/bak_[A-Za-z0-9_-]{43}/g, "<key>")
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, name("id"))
    .replace(/127\.0\.0\.1:\d+/g, "127.0.0.1:<port>")
    .replace(/"(createdAt|receivedAt|keyCreatedAt|lastCalledAt)":\s*[\d.]+/g, "\"$1\":<now>");
}

const mismatches = [];
const steps_run = [];
const differences = [];

async function compare(both, label, steps) {
  both.named ??= { node: normalizer(), rust: normalizer() };
  for (const step of steps) {
    const answers = {};
    for (const side of SIDES) {
      const answer = await step(side, both[side]);
      answers[side] = { status: answer.status, text: both.named[side](answer.text), type: answer.type, cache: answer.cache, sniff: answer.sniff };
      both.last = { ...both.last, [side]: answer };
    }
    steps_run.push(`${label}: ${answers.node.status} ${answers.node.text.slice(0, 90)}`);
    try {
      assert.deepEqual(answers.rust, answers.node, `${label}: ${step.toString().slice(0, 200)}`);
    } catch {
      mismatches.push({ label, step: step.toString().slice(0, 300), node: answers.node, rust: answers.rust });
    }
  }
}

const keyOf = {};
const enable = async (both, bot, again = false) => {
  for (const side of SIDES) {
    const answer = await ask(both[side], both.owner, "POST", `/api/bots/${bot}/bot-api${again ? "/new-key" : ""}`, again ? undefined : { enabled: true });
    assert.equal(answer.status, 200, answer.text);
    keyOf[side] = JSON.parse(answer.text).key;
    assert.match(keyOf[side], /^bak_/);
  }
};
const apiFile = (server) => join(server.dir, "bot-api.json");
const readApi = (server) => JSON.parse(readFileSync(apiFile(server), "utf8"));
const mark = async (both, bot) => {
  const answer = await ask(both.node, both.owner, "POST", `/api/bots/${bot}/bot-api/acts-as-owner`, { enabled: true });
  assert.equal(answer.status, 200, answer.text);
  const file = readApi(both.rust);
  file.bots.find((row) => row.botId === bot).actsAsOwner = true;
  writeFileSync(apiFile(both.rust), JSON.stringify(file), { mode: 0o600 });
};
const both_owner = { value: "" };
const sorted = (value) => Array.isArray(value) ? value.map(sorted)
  : value && typeof value === "object" ? Object.fromEntries(Object.keys(value).sort().map((key) => [key, sorted(value[key])])) : value;
/** The app's view of a bot's API: what Node's differs in on purpose (this backend takes no calls, nor lets a key mark itself) is left out. */
const view = (bot) => async (_side, server) => {
  const answer = await ask(server, both_owner.value, "GET", `/api/bots/${bot}/bot-api`);
  const body = JSON.parse(answer.text);
  delete body.mayActAsOwner;
  return { status: answer.status, text: JSON.stringify(sorted(body)) };
};

const via = (path, options) => (side, server) => door(server, typeof path === "function" ? path(side) : path, typeof options === "function" ? options(side) : options);
const bearer = (side, more = {}) => ({ authorization: `Bearer ${keyOf[side]}`, ...more });
const post = (bot, body, headers = (side) => bearer(side, { "content-type": "application/json" })) =>
  via(`/hooks/api/bots/${bot}/messages`, (side) => ({ headers: typeof headers === "function" ? headers(side) : headers, body: typeof body === "string" ? body : JSON.stringify(body) }));
const get = (bot, query = "", headers = (side) => bearer(side)) =>
  via(`/hooks/api/bots/${bot}/messages${query}`, (side) => ({ method: "GET", headers: typeof headers === "function" ? headers(side) : headers }));
const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==";

const issues = [
  [{}], [{ message: 1 }], [{ message: "" }], [{ message: "x".repeat(20001) }], [{ message: "x".repeat(20000), thread: "nope" }],
  [{ message: "a", image: null }], [{ message: "a", image: [] }], [{ message: "a", image: {} }], [{ message: "a", image: { mime: "image/gif", base64: "AAAA" } }],
  [{ message: "a", image: { mime: "image/png" } }], [{ message: "a", image: { mime: "image/png", base64: "!!" } }], [{ message: "a", image: { mime: "image/png", base64: "" } }],
  [{ message: "a", image: { mime: "image/png", base64: "AAAA", extra: 1 } }], [{ message: "a", image: { mime: "image/png", base64: "AAAA", a: 1, b: 2 } }],
  [{ message: "a", image: { mime: "image/png", extra: 1 } }], [{ message: "a", image: { mime: "image/png", base64: "A".repeat(6990509) } }],
  [{ message: "a", image: { mime: "image/png", base64: "AA=A" } }], [{ message: "a", image: { mime: "image/png", base64: "AAA===" } }],
  [{ message: "a", thread: 5 }], [{ message: "a", thread: "a b" }], [{ message: "a", thread: "x".repeat(129) }], [{ message: "a", thread: "" }], [{ message: "a", thread: null }],
  [{ message: "a", wait: -1 }], [{ message: "a", wait: 301 }], [{ message: "a", wait: "1" }], [{ message: "a", wait: null }], [{ message: "a", wait: true }],
  [{ message: 5, thread: 5 }], [{ image: 5 }], [{ message: "a", image: { mime: 5, base64: 5 } }], [null], [[]], [3], [true], ["text"],
];

test("the Bot API door answers, limits and records as pinned Node does", { skip: process.platform === "win32", timeout: 600_000 }, async (t) => {
  const { root, threads } = await seeded(t);
  const both = await servers(t, root);
  both_owner.value = both.owner;
  const bot = threads.bot;

  await compare(both, "off", [
    post(bot, { message: "hi" }, { "content-type": "application/json", authorization: "Bearer bak_nothing" }),
    post("no-such-bot", { message: "hi" }),
    via(`/hooks/api/bots/${bot}/messages`, { method: "PUT" }), via(`/hooks/api/bots/${bot}/messages`, { method: "DELETE" }),
    via(`/hooks/api/bots/${bot}/messages`, { method: "PATCH" }), via(`/hooks/api/bots/${bot}/messages`, { method: "HEAD" }),
    via(`/hooks/api/bots/${bot}/messages`, { method: "OPTIONS" }), via("/hooks/api/bots/no-such-bot/messages", { method: "PUT" }),
    via(`/hooks/api/bots/${bot}/messages/`), via(`/hooks/api/bots/${bot}`), via(`/hooks/api/bots/${"a".repeat(129)}/messages`),
    via(`/hooks/api/bots/${bot}%20x/messages`), via("/hooks/api/bots//messages"), via(`/hooks/api/bots/${bot}/messages?thread=x`, { method: "GET" }),
    get(bot, `?thread=${threads.replies}`, {}),
    via("/hooks/platform/v1/" + bot), via(`/hooks/platform/v1/${bot}/runs`), via(`/hooks/platform/v1/${bot}/runs`, { method: "GET", headers: { authorization: "Bearer omp_x" } }),
    via(`/hooks/platform/v1/${"a".repeat(129)}/runs`), via("/hooks/api"),
    view(bot),
  ]);

  await enable(both, bot);
  await compare(both, "key", [
    view(bot),
    post(bot, { message: "hi" }, { "content-type": "application/json" }),
    post(bot, { message: "hi" }, { "content-type": "application/json", authorization: "Bearer " }),
    post(bot, { message: "hi" }, { "content-type": "application/json", authorization: "Basic abc" }),
    post(bot, { message: "hi" }, (side) => ({ "content-type": "application/json", authorization: `Bearer ${keyOf[side].slice(0, -1)}A` })),
    post(bot, { message: "hi" }, (side) => ({ "content-type": "application/json", authorization: `Bearer ${keyOf[side].toUpperCase()}` })),
    post(bot, { message: "hi" }, () => ({ "content-type": "application/json", "x-openmaus-secret": "bak_wrong" })),
    post(bot, { message: "hi" }, (side) => ({ "content-type": "application/json", authorization: "Bearer bak_wrong", "x-openmaus-secret": keyOf[side] })),
    get(bot, `?thread=${threads.replies}`, { authorization: "Bearer bak_wrong" }),
    via(`/hooks/platform/v1/${bot}/runs`, { method: "GET", headers: { authorization: "Bearer omp_x" } }),
    view(bot),
  ]);

  await enable(both, bot, true);
  await compare(both, "rotation takes effect at once", [
    (side, server) => door(server, `/hooks/api/bots/${bot}/messages`, { headers: { "content-type": "application/json", authorization: `Bearer ${keyOf[side]}` }, body: "{}" }),
    view(bot),
  ]);
  const oldKeys = { ...keyOf };
  await enable(both, bot, true);
  await compare(both, "the key before the last", [
    (side, server) => door(server, `/hooks/api/bots/${bot}/messages`, { headers: { "content-type": "application/json", authorization: `Bearer ${oldKeys[side]}` }, body: "{}" }),
    (side, server) => door(server, `/hooks/api/bots/${bot}/messages?thread=${threads.replies}`, { method: "GET", headers: { authorization: `Bearer ${oldKeys[side]}` } }),
  ]);

  const json = { "content-type": "application/json" };
  await compare(both, "bodies", [
    post(bot, { message: "hi" }, (side) => bearer(side)), post(bot, { message: "hi" }, (side) => bearer(side, { "content-type": "text/plain" })),
    post(bot, "{", (side) => bearer(side, json)), post(bot, "", (side) => bearer(side, json)), post(bot, "null", (side) => bearer(side, json)),
    post(bot, "\ufeff{", (side) => bearer(side, json)), post(bot, "{\"message\":\"a\",\"message\":\"\"}", (side) => bearer(side, json)),
    ...issues.map(([body]) => post(bot, body === undefined ? "" : JSON.stringify(body), (side) => bearer(side, json))),
    post(bot, "x".repeat(7_121_581), (side) => bearer(side, json)),
    post(bot, JSON.stringify({ message: "a", thread: "nope", pad: "x".repeat(7_121_580 - 40) }), (side) => bearer(side, json)),
    post(bot, { message: "a", image: { mime: "image/png", base64: "AAAA" } }, (side) => bearer(side, json)),
    post(bot, { message: "a", image: { mime: "image/jpeg", base64: png } }, (side) => bearer(side, json)),
    post(bot, { message: "a\n  secret bak_abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG  \t b", thread: "nope" }, (side) => bearer(side, json)),
    post(bot, { message: "😀".repeat(100) + "x".repeat(10), thread: "nope" }, (side) => bearer(side, json)),
    view(bot),
  ]);
  await enable(both, bot, true);
  const first = await get(bot, `?thread=${threads.replies}`)("node", both.node);
  const message = JSON.parse(first.text).attachments[0].message;
  const owner = `?thread=${threads.owner}`;
  await compare(both, "reads", [
    get(bot), get(bot, "?thread="), get(bot, "?thread=a%20b"), get(bot, `?thread=${"x".repeat(129)}`), get(bot, "?thread=nope"),
    get(bot, `?thread=${threads.plain}`), get(bot, `?thread=${threads.main}`), get(bot, `?thread=${threads.platform}`),
    get(bot, `?thread=${threads.replies}`), get(bot, `?thread=${threads.asked}`), get(bot, `?thread=${threads.answered}`), get(bot, `?thread=${threads.empty}`),
    get(bot, owner), get(bot, `?thread=${threads.replies}&thread=x`), get(bot, `?thread=x&thread=${threads.replies}`),
    get(bot, `?thread=${threads.replies}&message_id=nope&attachment_index=0`), get(bot, `?thread=${threads.replies}&message_id=${message}`),
    get(bot, `?thread=${threads.replies}&attachment_index=0`), get(bot, `?thread=${threads.replies}&message_id=${message}&attachment_index=0`),
    get(bot, `?thread=${threads.replies}&message_id=${message}&attachment_index=1`), get(bot, `?thread=${threads.replies}&message_id=${message}&attachment_index=3`), get(bot, `?thread=${threads.replies}&message_id=${message}&attachment_index=2`),
    get(bot, `?thread=${threads.replies}&message_id=${message}&attachment_index=002`), get(bot, `?thread=${threads.replies}&message_id=${message}&attachment_index=-1`),
    get(bot, `?thread=${threads.replies}&message_id=${message}&attachment_index=9999`), get(bot, `?thread=${threads.asked}&message_id=${message}&attachment_index=0`),
    via(`/hooks/api/bots/${bot}/messages?thread=${threads.replies}`, { method: "GET", headers: { "x-openmaus-secret": "x" } }),
  ]);
  const stored = await get(bot, `?thread=${threads.replies}&message_id=${message}&attachment_index=3`)("rust", both.rust);
  assert.equal(stored.status, 200, stored.text);

  await enable(both, bot, true);
  await compare(both, "threads and the rate limit", [
    post(bot, { message: "a", thread: "nope" }, (side) => bearer(side, json)), post(bot, { message: "a", thread: threads.plain }, (side) => bearer(side, json)),
    post(bot, { message: "a", thread: threads.main }, (side) => bearer(side, json)), post(bot, { message: "a", thread: threads.platform }, (side) => bearer(side, json)),
    post(bot, { message: "a", thread: threads.owner }, (side) => bearer(side, json)),
    ...Array.from({ length: 5 }, () => post(bot, { message: "a", thread: "nope" }, (side) => bearer(side, json))),
    post(bot, { message: "again", thread: "nope" }, (side) => bearer(side, json)),
    post(bot, "{", (side) => bearer(side, json)), get(bot, `?thread=${threads.replies}`),
    view(bot),
  ]);
  await enable(both, bot, true);
  await compare(both, "a new key starts the minute again", [
    post(bot, { message: "fresh", thread: "nope" }, (side) => bearer(side, json)),
    ...Array.from({ length: 9 }, () => post(bot, { message: "a", thread: "nope" }, (side) => bearer(side, json))),
    post(bot, { message: "a", thread: "nope" }, (side) => bearer(side, json)),
  ]);
  await enable(both, bot, true);
  await mark(both, bot);
  await compare(both, "a key that acts as the owner", [
    get(bot, owner), get(bot, `?thread=${threads.replies}`), view(bot),
    post(bot, { message: "a", thread: "nope" }, (side) => bearer(side, json)),
  ]);
  await ask(both.node, both.owner, "POST", `/api/bots/${bot}/bot-api/acts-as-owner`, { enabled: false });
  await ask(both.rust, both.owner, "POST", `/api/bots/${bot}/bot-api/acts-as-owner`, { enabled: false });
  await compare(both, "the mark withdrawn", [get(bot, owner), view(bot)]);

  if (process.env.OMB_DOOR_TRACE) console.log(steps_run.join("\n"), "\n", differences.join("\n"));
  assert.deepEqual(mismatches, []);
  await enable(both, bot, true);
  const attempts = (side) => readApi(both[side]).attempts.map((row) => ({
    outcome: row.outcome, statusCode: row.statusCode, reason: row.reason, preview: row.preview, repeats: row.repeats, asOwner: row.asOwner, threadId: row.threadId,
  }));
  assert.deepEqual(attempts("rust"), attempts("node"));
  assert.ok(attempts("rust").length > 20);
  const { BotApiManager } = await importUpstream("server/bot-api.ts");
  const reread = new BotApiManager({ file: apiFile(both.rust) });
  assert.equal(reread.authorize(bot, keyOf.rust), true);
  assert.equal(reread.authorize(bot, keyOf.node), false);
  assert.equal(reread.listAttempts(bot).length, attempts("rust").length);
  const refusedJson = ['{"message":1e999}', '{"wait":1e999,"message":"a"}', '{"message":"\\ud800","thread":"nope"}'];
  for (const raw of refusedJson) {
    const answer = await post(bot, raw, (side) => bearer(side, json))("rust", both.rust);
    assert.deepEqual([answer.status, JSON.parse(answer.text).error], [400, "The body isn't valid JSON"]);
    differences.push(`rust refuses ${raw}: Node ${(await post(bot, raw, (side) => bearer(side, json))("node", both.node)).status}`);
  }

  if (process.env.OMB_DOOR_TRACE) console.log(differences.join("\n"));
});

const seededApi = async (bot, key, extra = {}) => {
  const { hashBotApiKey } = await importUpstream("server/bot-api.ts");
  return JSON.stringify({ version: 1, bots: [{ botId: bot, keyHash: hashBotApiKey(key), createdAt: 1, keyCreatedAt: 1, callCount: 0, ...extra }] });
};

test("a call that passes every check is 501 in Rust, counts toward the minute and leaves no row", { skip: process.platform === "win32", timeout: 300_000 }, async (t) => {
  const { root, threads } = await seeded(t);
  const both = await servers(t, root);
  both_owner.value = both.owner;
  const bot = threads.bot;
  await enable(both, bot);
  const json = { "content-type": "application/json" };
  const before = readFileSync(apiFile(both.rust), "utf8");
  const calls = [
    { message: "hi" }, { message: "hi", wait: 0 }, { message: "again", thread: threads.replies }, { message: "😀".repeat(10001) },
    { message: "with a picture", image: { mime: "image/png", base64: png } },
  ];
  const seen = [];
  for (const body of calls) {
    const node = await post(bot, body, (side) => bearer(side, json))("node", both.node);
    const rust = await post(bot, body, (side) => bearer(side, json))("rust", both.rust);
    assert.ok([200, 202, 502].includes(node.status), `Node ${node.status} ${node.text}`);
    assert.equal(rust.status, 501, rust.text);
    assert.match(JSON.parse(rust.text).error, /does not start a bot's turn/);
    seen.push(`${JSON.stringify(body).slice(0, 40)}: Node ${node.status}, Rust ${rust.status}`);
  }
  assert.equal(readFileSync(apiFile(both.rust), "utf8"), before, "Rust wrote nothing for a call it cannot start");
  const state = JSON.parse((await ask(both.rust, both.owner, "GET", `/api/bots/${bot}/bot-api`)).text);
  assert.deepEqual([state.callCount, state.calls], [0, []]);
  for (let i = calls.length; i < 10; i++) assert.equal((await post(bot, calls[0], (side) => bearer(side, json))("rust", both.rust)).status, 501);
  const limited = await post(bot, calls[0], (side) => bearer(side, json))("rust", both.rust);
  assert.deepEqual([limited.status, JSON.parse(limited.text).error], [429, "Too many calls: this key takes 10 a minute"]);
  assert.equal(readApi(both.rust).attempts.at(-1).statusCode, 429);
  if (process.env.OMB_DOOR_TRACE) console.log(seen.join("\n"));
});

test("a frozen server, an unreadable bot-api.json and a tenant's bot answer as pinned Node does", { skip: process.platform === "win32", timeout: 300_000 }, async (t) => {
  const key = `bak_${randomBytes(32).toString("base64url")}`;
  await t.test("frozen", async (t) => {
    const { root, threads } = await seeded(t);
    const bot = threads.bot;
    const both = await servers(t, root, { files: { "bot-api.json": await seededApi(bot, key) } });
    keyOf.node = keyOf.rust = key;
    for (const side of SIDES) assert.equal((await ask(both[side], both.owner, "POST", "/api/move/freeze", { cloud: "https://cloud.example", place: "Desk" })).status, 200);
    await compare(both, "frozen", [
      post(bot, { message: "hi" }), post(bot, { message: "hi" }, { "content-type": "application/json", authorization: "Bearer bak_wrong" }),
      get(bot, `?thread=${threads.replies}`), get(bot, `?thread=${threads.replies}`, {}), via(`/hooks/api/bots/${bot}/messages`, { method: "PUT" }),
      via("/health", { method: "GET" }),
    ]);
    assert.deepEqual(mismatches.splice(0), []);
    assert.equal(readApi(both.rust).attempts, undefined);
  });
  await t.test("unreadable", async (t) => {
    const { root, threads } = await seeded(t);
    const bot = threads.bot;
    const text = "{not json";
    const both = await servers(t, root, { files: { "bot-api.json": text } });
    keyOf.node = keyOf.rust = key;
    await compare(both, "unreadable", [post(bot, { message: "hi" }), get(bot, `?thread=${threads.replies}`), post(bot, { message: "hi" }, { "content-type": "application/json", authorization: "Bearer bak_wrong" })]);
    assert.deepEqual(mismatches.splice(0), []);
    assert.equal(readFileSync(apiFile(both.rust), "utf8"), text);
    assert.equal(readFileSync(apiFile(both.node), "utf8"), text);
  });
  await t.test("a tenant's bot", async (t) => {
    const { root, threads } = await seeded(t);
    const bot = threads.bot;
    const { hashBotApiKey } = await importUpstream("server/bot-api.ts");
    const platform = { id: randomUUID(), tenant: "tenant-1", keyHash: hashBotApiKey("omp_x") };
    const both = await servers(t, root, { files: { "bot-api.json": await seededApi(bot, key, { platform }) } });
    keyOf.node = keyOf.rust = key;
    await compare(both, "tenant", [
      post(bot, { message: "hi" }), get(bot, `?thread=${threads.replies}`), post(bot, { message: "hi" }, { "content-type": "application/json", authorization: "Bearer bak_wrong" }),
      via(`/hooks/platform/v1/${bot}/runs`, { method: "GET" }),
    ]);
    assert.deepEqual(mismatches.splice(0), []);
    const withToken = await via(`/hooks/platform/v1/${bot}/runs`, { method: "GET", headers: { authorization: "Bearer omp_x" } })("rust", both.rust);
    assert.equal(withToken.status, 501, withToken.text);
  });
});
