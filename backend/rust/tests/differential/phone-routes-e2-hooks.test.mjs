// Webhooks, scheduled calls and app automations as a paired phone and signed-in sessions reach them: pinned Node and the
// Rust server get the same requests and are compared answer by answer and by the files each writes.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { existsSync, readFileSync } from "node:fs";
import { mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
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
const FILES = ["webhooks.json", "calendar-calls.json"];
const TZ = "UTC";

const files = (dir) => Object.fromEntries(FILES.map((name) => [name, existsSync(join(dir, name)) ? readFileSync(join(dir, name), "utf8") : null]));

/** Ids, secrets, addresses and clock readings differ between two servers; each id is named by the order it first appears. */
function normalizer() {
  const ids = new Map();
  return (text) => text === null ? null : text
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, (id) => {
      if (!ids.has(id)) ids.set(id, `<id${ids.size}>`);
      return ids.get(id);
    })
    .replace(/wh_[\w-]+/g, "<endpoint>")
    .replace(/"(credential|secretHash|sealedSecret|secret|url|baseUrl|header|value)":"[^"]*"/g, "\"$1\":<secret>")
    .replace(/"(createdAt|updatedAt|nextRunAt|rotatedAt|secretRotatedAt|receivedAt)":\d+(\.\d+)?/g, "\"$1\":<now>");
}

const hook = (botId, extra = {}) => ({ name: "Phone hook", prompt: "Read the event", botId, ...extra });
const soon = Date.UTC(2031, 0, 1, 9, 0);
const callOf = (botIds, extra = {}) => ({ name: "Standup", botIds, schedule: { type: "once", at: soon }, ...extra });
const attachment = { id: "a1", name: "notes.txt", path: "/tmp/notes.txt", size: 3, kind: "file" };

async function phoneSteps(r, token, botId) {
  const said = [];
  const made = {};
  const step = async (method, path, body, raw) => {
    const session = await r.connect(token);
    try {
      const answer = await http(session, method, path.replace(/\{(\w+)\}/g, (_, name) => made[name] ?? "missing"), {
        token, ...(body === undefined ? {} : { headers: JSON_HEADERS, body: raw ? body : JSON.stringify(body) }),
      });
      const text = answer.body.toString();
      said.push({ method, path, status: answer.status, text });
      return text;
    } finally {
      session.shutdown();
    }
  };
  await step("GET", "/api/webhooks");
  await step("POST", "/api/webhooks", hook(botId, { payloadFilter: { path: "a", equals: "b" } }));
  await step("POST", "/api/webhooks", hook(botId, { 3: 1, delivery: "post" }));
  await step("POST", "/api/webhooks", [], false);
  await step("POST", "/api/webhooks", "{", true);
  await step("POST", "/api/webhooks", hook(botId, { name: "" }));
  made.hook = JSON.parse(await step("POST", "/api/webhooks", hook(botId, { eventTypes: ["push"], verificationPending: true }))).webhook?.id;
  await step("PATCH", "/api/webhooks/{hook}", { groupId: "g" });
  await step("PATCH", "/api/webhooks/missing", { runOn: "box", extra: 1 });
  await step("PATCH", "/api/webhooks/{hook}", { name: "Renamed on the phone", enabled: false });
  await step("POST", "/api/webhooks/{hook}/rotate");
  await step("GET", "/api/webhooks/{hook}/address");
  await step("POST", "/api/webhooks/{hook}/test", {});
  await step("GET", "/api/webhooks");
  await step("DELETE", "/api/webhooks/{hook}");
  await step("DELETE", "/api/webhooks/{hook}");

  await step("GET", "/api/calendar-calls");
  await step("POST", "/api/calendar-calls", callOf([botId], { attachments: [attachment] }));
  await step("POST", "/api/calendar-calls", callOf([botId], { attachments: null }));
  await step("POST", "/api/calendar-calls", callOf(["gone"]));
  await step("POST", "/api/calendar-calls", "null", true);
  await step("POST", "/api/calendar-calls", "{", true);
  made.call = JSON.parse(await step("POST", "/api/calendar-calls", callOf([botId], { attachments: [], durationMinutes: 45 }))).call?.id;
  await step("PATCH", "/api/calendar-calls/{call}", { attachments: [attachment] });
  await step("PATCH", "/api/calendar-calls/{call}", { schedule: { type: "daily", time: "09:30", weekdays: [5, 1, 1] } });
  await step("PATCH", "/api/calendar-calls/{call}", "\"x\"", true);
  await step("PATCH", "/api/calendar-calls/missing", { name: "x" });
  await step("GET", "/api/calendar-calls");
  await step("DELETE", "/api/calendar-calls/{call}");
  await step("DELETE", "/api/calendar-calls/{call}");

  await step("GET", "/api/app-triggers");
  return said;
}

test("a paired phone makes, edits and deletes webhooks and scheduled calls as pinned Node lets it", { skip, timeout: 300_000 }, async (t) => {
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

async function seeded(t) {
  const root = await mkdtemp(join(tmpdir(), "omb-phone-hooks-"));
  t.after(() => removeTempDir(root));
  const { stdout } = await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-conversation-writes", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  return { root, bot: JSON.parse(stdout.trim().split("\n").at(-1)).bot };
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
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", OMB_WEBHOOK_PORT: "0", TZ } });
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
  made.owners = JSON.parse(await step("owner", owner, "POST", "/api/webhooks", hook(bot))).webhook?.id;
  made.admins = JSON.parse(await step("admin", admin, "POST", "/api/webhooks", hook(bot, { name: "Admin's", payloadFilter: { path: "a", equals: "b" } }))).webhook?.id;
  await step("client", client, "POST", "/api/webhooks", hook(bot, { name: "Client's" }));
  await step("client", client, "GET", "/api/webhooks");
  await step("admin", admin, "GET", "/api/webhooks");
  await step("client", client, "PATCH", "/api/webhooks/{owners}", { name: "Client renamed it" });
  await step("admin", admin, "PATCH", "/api/webhooks/{owners}", { name: "Admin renamed it", groupId: "" });
  await step("client", client, "POST", "/api/webhooks/{owners}/rotate");
  await step("admin", admin, "POST", "/api/webhooks/{admins}/rotate");
  await step("client", client, "GET", "/api/webhooks/{admins}/address");
  await step("admin", admin, "GET", "/api/webhooks/{admins}/address");
  await step("client", client, "POST", "/api/webhooks/{owners}/test", {});
  await step("client", client, "DELETE", "/api/webhooks/{owners}");
  await step("admin", admin, "DELETE", "/api/webhooks/{admins}");

  made.ownCall = JSON.parse(await step("owner", owner, "POST", "/api/calendar-calls", callOf([bot], { attachments: [attachment] }))).call?.id;
  made.adminCall = JSON.parse(await step("admin", admin, "POST", "/api/calendar-calls", callOf([bot], { name: "Admin's", attachments: [attachment] }))).call?.id;
  await step("client", client, "GET", "/api/calendar-calls");
  await step("client", client, "POST", "/api/calendar-calls", callOf([bot]));
  await step("admin", admin, "GET", "/api/calendar-calls");
  await step("admin", admin, "POST", "/api/calendar-calls", callOf([bot], { durationMinutes: 4 }));
  await step("admin", admin, "POST", "/api/calendar-calls", { name: "x", botIds: [bot], schedule: { type: "daily", time: "24:00", weekdays: [1] } });
  await step("client", client, "PATCH", "/api/calendar-calls/{ownCall}", { name: "Client's" });
  await step("admin", admin, "PATCH", "/api/calendar-calls/{ownCall}", { name: "  Admin's  ", description: " Words ", attachments: null });
  await step("admin", admin, "POST", "/api/calendar-calls/{ownCall}/room");
  await step("admin", admin, "GET", "/api/calendar-calls/{ownCall}");
  await step("client", client, "DELETE", "/api/calendar-calls/{ownCall}");
  await step("admin", admin, "DELETE", "/api/calendar-calls/{adminCall}");
  await step("owner", owner, "DELETE", "/api/calendar-calls/{ownCall}");

  await step("client", client, "GET", "/api/app-triggers");
  await step("admin", admin, "GET", "/api/app-triggers");
  await step("owner", owner, "GET", "/api/app-triggers");
  return said;
}

test("signed-in sessions reach webhooks, scheduled calls and app automations as pinned Node lets them", { skip, timeout: 240_000 }, async (t) => {
  const { root, bot } = await seeded(t);
  const both = await servers(t, root);
  const node = await sessionSteps(both.node, bot);
  const rust = await sessionSteps(both.rust, bot);
  for (let index = 0; index < node.length; index += 1) {
    assert.deepEqual(rust[index], node[index], `step ${index}: ${node[index].who} ${node[index].method} ${node[index].path}`);
  }
  assert.equal(rust.length, node.length);
});

test("each backend reads the scheduled calls the other wrote", { skip, timeout: 120_000 }, async (t) => {
  const { root, bot } = await seeded(t);
  const stored = { version: 1, calls: [
    { id: "c-kept", name: "Kept", description: "", botIds: [bot], schedule: { type: "daily", time: "08:00", weekdays: [1, 3] }, durationMinutes: 30,
      attachments: [{ kind: "image", id: " a ", name: "n", path: "/p", size: 1 }], roomId: "r1", nextRunAt: null, createdAt: 1, updatedAt: 2, junk: true },
    { id: "c-old", name: "Old", description: "", botIds: [bot], schedule: { type: "once", at: 5 }, durationMinutes: 30, attachments: [], createdAt: 1, updatedAt: 1 },
    { id: "c-bad", roomId: null },
  ] };
  await writeFile(join(root, "calendar-calls.json"), JSON.stringify(stored));
  const both = await servers(t, root);
  const named = normalizer();
  const seen = {};
  for (const [side, server] of Object.entries(both)) {
    const owner = { origin: server.url, [ownerHeader]: server.owner, "sec-fetch-site": "same-origin" };
    const listed = await ask(server, "GET", "/api/calendar-calls", owner);
    const changed = await ask(server, "PATCH", "/api/calendar-calls/c-kept", owner, { botIds: [bot] });
    seen[side] = { listed: named(listed.text), changed: named(changed.text), file: named(files(server.dir)["calendar-calls.json"]) };
  }
  assert.deepEqual(seen.rust, seen.node);
});
