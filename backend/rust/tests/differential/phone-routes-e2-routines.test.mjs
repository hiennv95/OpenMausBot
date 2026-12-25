// Routines, routine runs and notifications as a paired phone and signed-in sessions reach them: pinned Node and the Rust
// server get the same requests and are compared answer by answer and by the files each writes.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { http } from "../../../../companion/test/e2e/rig.ts";
import { call, JSON_HEADERS, rig, TOPOLOGIES } from "./companion-rig.mjs";

const skip = process.platform === "win32";
const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const FILES = ["routines.json", "routines.ledger.jsonl", "routines.ledger.mark", "owner-routines.json"];
const TZ = "UTC";

const files = (dir) => Object.fromEntries(FILES.map((name) => [name, existsSync(join(dir, name)) ? readFileSync(join(dir, name), "utf8") : null]));

/** Ids and clock readings differ between two servers; each is named by the order it first appears. */
function normalizer() {
  const ids = new Map();
  return (text) => text === null ? null : text
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, (id) => {
      if (!ids.has(id)) ids.set(id, `<id${ids.size}>`);
      return ids.get(id);
    })
    .replace(/"(createdAt|updatedAt|at|nextRunAt)":\d+(\.\d+)?/g, "\"$1\":<now>")
    .replace(/"[0-9a-f]{64}"/g, "\"<fingerprint>\"");
}

const routine = (botId, extra = {}) => ({ name: "Phone routine", prompt: "Say hi", botId, schedule: { type: "daily", time: "09:00" }, ...extra });

function notificationsRead(dir) {
  const db = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
  try {
    return db.prepare("SELECT id, read FROM notification_log ORDER BY id").all().map(({ id, read }) => `${id}:${read}`);
  } finally {
    db.close();
  }
}

// Each phone step is one request over the phone's own connection; `{id}` is the routine the step before created.
async function phoneSteps(r, token, botId) {
  const said = [];
  let made = null;
  const step = async (method, path, body) => {
    const session = await r.connect(token);
    try {
      const answer = await http(session, method, path.replace("{id}", made ?? "missing"), {
        token, ...(body === undefined ? {} : { headers: JSON_HEADERS, body: JSON.stringify(body) }),
      });
      const text = answer.body.toString();
      said.push({ method, path, status: answer.status, text });
      return text;
    } finally {
      session.shutdown();
    }
  };
  await step("GET", "/api/routines");
  await step("POST", "/api/routines", { name: "", prompt: "x", botId });
  made = JSON.parse(await step("POST", "/api/routines", routine(botId))).routine?.id ?? null;
  await step("PATCH", "/api/routines/{id}", { name: "Renamed on the phone" });
  await step("PATCH", "/api/routines/{id}", { prompt: "New words" });
  await step("PATCH", "/api/routines/missing", { name: "x" });
  await step("POST", "/api/routines/missing/run");
  await step("POST", "/api/routine-runs/missing/seen");
  await step("POST", "/api/routine-runs/missing/cancel");
  await step("GET", "/api/routines");
  await step("GET", "/api/notifications");
  await step("POST", "/api/notifications/read-all", {});
  await step("POST", "/api/notifications/missing/read", {});
  await step("POST", "/api/notifications/clear", {});
  await step("GET", "/api/routines/wake");
  await step("DELETE", "/api/routines/{id}");
  await step("DELETE", "/api/routines/{id}");
  return said;
}

test("a paired phone lists, makes, edits and deletes routines and reads notifications as pinned Node lets it", { skip, timeout: 300_000 }, async (t) => {
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply: "Unused reply.", cadence: "8:100" });
    const dir = join(r.companionDir, "..", "workspace");
    const named = normalizer();
    const said = await phoneSteps(r, r.devices[0].token, r.bot);
    results[topology] = {
      said: said.map(({ method, path, status, text }) => ({ method, path, status, text: named(text) })),
      files: Object.fromEntries(Object.entries(files(dir)).map(([name, text]) => [name, named(text)])),
    };
    t.diagnostic(JSON.stringify({ topology, statuses: said.map(({ status }) => status) }));
  }
  assert.deepEqual(results.T2, results.T1);
  assert.deepEqual(results.T3, results.T1);
});

async function seeded(t, restrict) {
  const root = await mkdtemp(join(tmpdir(), "omb-phone-routes-"));
  t.after(() => removeTempDir(root));
  const { stdout } = await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-conversation-writes", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  const seed = JSON.parse(stdout.trim().split("\n").at(-1));
  const db = new DatabaseSync(join(root, "messages.db"));
  try {
    const insert = db.prepare("INSERT INTO notification_log(id, at, kind, bot_id, bot_name, thread_id, title, body, read) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0)");
    insert.run("note-spend", 1_700_000_000_100, "spend", null, null, null, "Spend", "Over budget");
    insert.run("note-deleted", 1_700_000_000_101, "done", "gone", "Gone", "deleted-thread", "Gone", "From a deleted chat");
    db.exec("PRAGMA wal_checkpoint(TRUNCATE)");
  } finally {
    db.close();
  }
  if (restrict) {
    const path = join(root, "bots.json");
    const bots = JSON.parse(readFileSync(path, "utf8"));
    for (const bot of bots) if (bot.id === seed.bot) bot.visibility = "admins";
    writeFileSync(path, JSON.stringify(bots));
  }
  return { root, bot: seed.bot };
}

async function servers(t, root) {
  const owner = randomBytes(32).toString("base64url");
  let nodeDir;
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", TZ },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
      nodeDir = copy;
      copyVerificationWorkspace(root, copy);
    });
  t.after(() => node.close());
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", TZ } });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  const [line] = await once(stdout, "line", { signal: AbortSignal.timeout(10_000) });
  const rust = { url: line.split(" ").at(-1), dir: root, owner };
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  await waitFor(async () => (await call(rust, "GET", "/api/auth/session")).status === 200, 3_000);
  return { node: { url: node.info.url, dir: nodeDir, owner }, rust };
}

async function ask(server, method, path, headers, body) {
  const response = await fetch(server.url + path, {
    method, signal: AbortSignal.timeout(10_000),
    headers: { ...headers, ...(body === undefined ? {} : JSON_HEADERS) },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  return { status: response.status, text: await response.text() };
}

async function pair(server, scopes) {
  const owner = { origin: server.url, [ownerHeader]: server.owner };
  const invitation = await ask(server, "POST", "/api/auth/pairing", owner, { scopes });
  assert.equal(invitation.status, 200, invitation.text);
  const paired = await ask(server, "POST", "/api/auth/pair", { origin: server.url }, {
    code: JSON.parse(invitation.text).code, cookie: false, label: "Session fixture", attemptId: randomUUID(),
  });
  assert.equal(paired.status, 200, paired.text);
  return { authorization: `Bearer ${JSON.parse(paired.text).token}` };
}

async function sessionSteps(server, bot) {
  const owner = { origin: server.url, [ownerHeader]: server.owner, "sec-fetch-site": "same-origin" };
  const admin = await pair(server, ["admin", "client"]);
  const client = await pair(server, ["client"]);
  const named = normalizer();
  const said = [];
  const made = {};
  const step = async (who, headers, method, path, body) => {
    const answer = await ask(server, method, path.replace(/\{(\w+)\}/g, (_, name) => made[name] ?? "missing"), headers, body);
    said.push({ who, method, path, status: answer.status, text: named(answer.text), files: Object.fromEntries(Object.entries(files(server.dir)).map(([name, text]) => [name, named(text)])) });
    return answer.text;
  };
  made.owners = JSON.parse(await step("owner", owner, "POST", "/api/routines", routine(bot))).routine?.id;
  made.admins = JSON.parse(await step("admin", admin, "POST", "/api/routines", routine(bot, { name: "Admin's" }))).routine?.id;
  made.clients = JSON.parse(await step("client", client, "POST", "/api/routines", routine(bot, { name: "Client's" }))).routine?.id;
  await step("client", client, "POST", "/api/routines", routine(bot, { botIds: [` ${bot} `] }));
  await step("client", client, "GET", "/api/routines");
  await step("client", client, "GET", "/api/routines?history={owners}");
  await step("client", client, "GET", "/api/routines/wake");
  await step("client", client, "PATCH", "/api/routines/{owners}", { name: "Client renamed it" });
  await step("admin", admin, "PATCH", "/api/routines/{admins}", { prompt: "Admin's new words" });
  await step("admin", admin, "PATCH", "/api/routines/{owners}", { name: "Admin renamed it" });
  await step("client", client, "POST", "/api/routines/{owners}/run");
  await step("client", client, "POST", "/api/routines/{owners}/events", {});
  await step("client", client, "POST", "/api/routine-runs/missing/seen");
  await step("client", client, "GET", "/api/routine-runs/missing/seen");
  await step("admin", admin, "POST", "/api/routine-runs/missing/cancel");
  await step("client", client, "GET", "/api/notifications");
  await step("client", client, "POST", "/api/notifications/note-spend/read", {});
  await step("client", client, "POST", "/api/notifications/note-held/read", {});
  await step("client", client, "POST", "/api/notifications/note-deleted/read", {});
  await step("client", client, "POST", "/api/notifications/read-all", {});
  said.push({ who: "client", read: notificationsRead(server.dir) });
  await step("admin", admin, "GET", "/api/notifications");
  await step("admin", admin, "POST", "/api/notifications/read-all", {});
  said.push({ who: "admin", read: notificationsRead(server.dir) });
  await step("client", client, "DELETE", "/api/routines/{owners}");
  await step("admin", admin, "DELETE", "/api/routines/{admins}");
  await step("client", client, "GET", "/api/routines");
  return said;
}

for (const restrict of [false, true]) {
  test(`signed-in sessions reach routines and notifications as pinned Node lets them${restrict ? ", with the bot kept to admins" : ""}`, { skip, timeout: 240_000 }, async (t) => {
    const { root, bot } = await seeded(t, restrict);
    const both = await servers(t, root);
    const node = await sessionSteps(both.node, bot);
    const rust = await sessionSteps(both.rust, bot);
    for (let index = 0; index < node.length; index += 1) {
      assert.deepEqual(rust[index], node[index], `step ${index}: ${node[index].who} ${node[index].method ?? "read marks"} ${node[index].path ?? ""}`);
    }
    assert.equal(rust.length, node.length);
  });
}
