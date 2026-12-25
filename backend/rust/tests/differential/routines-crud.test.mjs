// Gives pinned Node and the Rust server the same routine requests on copies of one seeded workspace and compares every
// answer and the files each writes: routines.json, the occurrence ledger and its mark, and the owner's routine records.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, existsSync, readFileSync } from "node:fs";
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

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const FILES = ["routines.json", "routines.ledger.jsonl", "routines.ledger.mark", "owner-routines.json"];
const TZ = "America/New_York";

async function seeded(t) {
  const root = await mkdtemp(join(tmpdir(), "omb-routines-"));
  t.after(() => removeTempDir(root));
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-search", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  return root;
}

async function servers(t, root) {
  const owner = randomBytes(32).toString("base64url");
  let nodeDir;
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", TZ },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
      nodeDir = copy;
      copyVerificationWorkspace(root, copy);
      for (const name of FILES) if (existsSync(join(root, name))) copyFileSync(join(root, name), join(copy, name));
    });
  t.after(() => node.close());
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", TZ } });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  const [line] = await once(stdout, "line", { signal: AbortSignal.timeout(10_000) });
  const rust = { url: line.split(" ").at(-1), dir: root, child };
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const headers = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  await waitFor(async () => (await fetch(`${rust.url}/api/auth/session`, { headers: { ...headers, origin: rust.url } })).status === 200, 3_000);
  return { owner, node: { url: node.info.url, dir: nodeDir }, rust };
}

async function ask(server, owner, method, path, body, raw) {
  const headers = { "sec-fetch-site": "same-origin", origin: server.url, [ownerHeader]: owner };
  const init = { method, headers, signal: AbortSignal.timeout(10_000) };
  if (body !== undefined || raw !== undefined) {
    headers["content-type"] = "application/json";
    init.body = raw ?? JSON.stringify(body);
  }
  const response = await fetch(server.url + path, init);
  return { status: response.status, text: await response.text() };
}

/** Ids and clock readings differ between two servers; each is named by the order it first appears. */
function normalizer() {
  const ids = new Map();
  return (text) => text
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, (id) => {
      if (!ids.has(id)) ids.set(id, `<id${ids.size}>`);
      return ids.get(id);
    })
    .replace(/"(createdAt|updatedAt|at)":\d+/g, "\"$1\":<now>")
    .replace(/"(routines)":\{("[^"]+":"[0-9a-f]{64}",?)*\}/g, (whole) => whole);
}

function files(dir) {
  return Object.fromEntries(FILES.map((name) => [name, existsSync(join(dir, name)) ? readFileSync(join(dir, name), "utf8") : null]));
}

async function compare(t, label, both, steps) {
  const named = { node: normalizer(), rust: normalizer() };
  for (const [method, path, body, raw] of steps) {
    const fill = (side, value) => (typeof value === "function" ? value(side) : value);
    const answers = {};
    for (const side of ["node", "rust"]) {
      const answer = await ask(both[side], both.owner, method, fill(side, path), fill(side, body), raw);
      answers[side] = { status: answer.status, text: named[side](answer.text), raw: answer.text };
    }
    const shown = ({ status, text }) => ({ status, text });
    assert.deepEqual(shown(answers.rust), shown(answers.node), `${label}: ${method} ${fill("node", path)} ${JSON.stringify(fill("node", body)) ?? raw ?? ""}`);
    both.last = answers;
    const disk = { node: files(both.node.dir), rust: files(both.rust.dir) };
    const normal = (side) => Object.fromEntries(Object.entries(disk[side]).map(([name, text]) => [name, text === null ? null : named[side](text)]));
    assert.deepEqual(normal("rust"), normal("node"), `${label}: files after ${method} ${fill("node", path)}`);
  }
}

const day = 86_400_000;

test("routine creation, edits, switching on and off, and deletion match pinned Node, in answers and on disk", { skip: process.platform === "win32", timeout: 240_000 }, async (t) => {
  const root = await seeded(t);
  const both = await servers(t, root);
  const bots = JSON.parse((await ask(both.node, both.owner, "GET", "/api/bots")).text);
  const botId = (bots.bots ?? bots)[0].id;
  const later = Date.now() + 3 * day;
  const created = {};
  const idOf = (name) => (side) => created[side]?.[name];
  const remember = (name) => {
    for (const side of ["node", "rust"]) {
      created[side] ??= {};
      created[side][name] = JSON.parse(both.last[side].raw).routine.id;
    }
  };
  await compare(t, "empty", both, [["GET", "/api/routines"], ["GET", "/api/routines?since=0&history=x"], ["GET", "/api/routines/wake"]]);
  await compare(t, "refusals", both, [
    ["POST", "/api/routines", { name: "", prompt: "x", botId }],
    ["POST", "/api/routines", { name: "a", prompt: " ", botId }],
    ["POST", "/api/routines", { name: "a", prompt: "x" }],
    ["POST", "/api/routines", { name: "a", prompt: "x", botId, target: "team" }],
    ["POST", "/api/routines", { name: "a", prompt: "x", botId, runOn: "moon" }],
    ["POST", "/api/routines", { name: "a", prompt: "x", botId, attachments: "no" }],
    ["POST", "/api/routines", { name: "a", prompt: "x", botId, timeoutMinutes: 4 }],
    ["POST", "/api/routines", { name: "a", prompt: "x", botId, overlap: null, schedule: { type: "daily", time: "09:00" } }],
    ["POST", "/api/routines", { name: "a", prompt: "x", botId, schedule: { type: "daily", time: "9:00" } }],
    ["POST", "/api/routines", { name: "a", prompt: "x", botId, schedule: { type: "event" } }],
    ["POST", "/api/routines", { name: "a", prompt: "x", botId, schedule: { type: "interval", everyMinutes: 30, anchorAt: 0, endsAt: 1 } }],
    ["POST", "/api/routines", { name: "a", prompt: "x", botId: "missing-bot", schedule: { type: "daily", time: "09:00" } }],
    ["POST", "/api/routines", { name: "a", prompt: "x", botId, schedule: { type: "daily", time: "09:00" }, accounts: { slack: "x" } }],
    ["POST", "/api/routines", undefined, "{not json"],
    ["PATCH", "/api/routines/nope", { name: "x" }],
    ["DELETE", "/api/routines/nope"],
    ["PATCH", "/api/routines/a.b", {}],
    ["PUT", "/api/routines", {}],
  ]);
  await compare(t, "create", both, [
    ["POST", "/api/routines", { name: " Morning note ", prompt: "Summarize /home/ann/notes and C:\\Users\\ann\\todo.txt", botId, schedule: { type: "daily", time: "09:30", weekdays: [1, 3, 5] }, pushLine: " Good\u0007 morning ", overlap: "queue", durationMinutes: "47.5", accounts: {} }],
  ]);
  remember("daily");
  await compare(t, "create more", both, [
    ["POST", "/api/routines", { name: "Once", prompt: "Remind me", botId, enabled: false, schedule: { type: "once", at: later }, timeoutMinutes: 90, continuity: true, runOnStartup: true }],
  ]);
  remember("once");
  await compare(t, "soon", both, [["POST", "/api/routines", { name: "Soon", prompt: "x", botId, schedule: { type: "once", at: Date.now() + 30 * 60_000 }, enabled: false }]]);
  remember("soon");
  await compare(t, "wake", both, [["GET", "/api/routines/wake"]]);
  await compare(t, "wake held", both, [["PATCH", (side) => `/api/routines/${idOf("soon")(side)}`, { enabled: true }], ["GET", "/api/routines/wake"]]);
  await compare(t, "create interval", both, [
    ["POST", "/api/routines", { name: "Every so often", prompt: "Check", botId, sameConversation: false, schedule: { type: "interval", everyMinutes: 45, anchorAt: later, window: { start: "09:00", end: "17:00" } } }],
  ]);
  remember("interval");
  await compare(t, "list", both, [["GET", "/api/routines"]]);
  await compare(t, "edits", both, [
    ["PATCH", (side) => `/api/routines/${idOf("once")(side)}`, { enabled: true }],
    ["PATCH", (side) => `/api/routines/${idOf("once")(side)}`, { enabled: false }],
    ["PATCH", (side) => `/api/routines/${idOf("daily")(side)}`, { name: "Renamed", pushLine: null, overlap: "skip", timeoutMinutes: null }],
    ["PATCH", (side) => `/api/routines/${idOf("daily")(side)}`, { prompt: "New words", continuity: true, sameConversation: true }],
    ["PATCH", (side) => `/api/routines/${idOf("interval")(side)}`, { schedule: { type: "interval", everyMinutes: 60, anchorAt: later + day } }],
    ["PATCH", (side) => `/api/routines/${idOf("interval")(side)}`, { schedule: { type: "daily", time: "07:15" }, durationMinutes: 500 }],
    ["PATCH", (side) => `/api/routines/${idOf("interval")(side)}`, { schedule: { type: "event" } }],
    ["PATCH", (side) => `/api/routines/${idOf("interval")(side)}`, { botId: "missing-bot" }],
    ["PATCH", (side) => `/api/routines/${idOf("daily")(side)}`, {}],
    ["GET", (side) => `/api/routines?history=${idOf("daily")(side)}`],
    ["DELETE", (side) => `/api/routines/${idOf("once")(side)}`],
    ["DELETE", (side) => `/api/routines/${idOf("once")(side)}`],
    ["POST", (side) => `/api/routines/${idOf("once")(side)}/run`],
    ["GET", "/api/routines"],
  ]);
  const saved = files(both.node.dir);
  await waitForExit(both.rust.child, { signal: "SIGTERM" });

  await t.test("both read the saved routines at start and keep editing them alike", async (t) => {
    const again = await mkdtemp(join(tmpdir(), "omb-routines-again-"));
    t.after(() => removeTempDir(again));
    copyVerificationWorkspace(both.node.dir, again);
    await writeFile(join(again, "environment-id"), randomUUID());
    for (const name of FILES) if (saved[name] !== null) copyFileSync(join(both.node.dir, name), join(again, name));
    const restarted = await servers(t, again);
    restarted.last = null;
    await compare(t, "restart", restarted, [
      ["GET", "/api/routines"],
      ["PATCH", (side) => `/api/routines/${idOf("daily")(side === "rust" ? "node" : side)}`, { enabled: false }],
      ["DELETE", (side) => `/api/routines/${idOf("interval")(side === "rust" ? "node" : side)}`],
      ["GET", "/api/routines"],
    ]);
  });
});

test("a routine this backend does not keep is refused with 501 and nothing is written", { skip: process.platform === "win32", timeout: 120_000 }, async (t) => {
  const root = await seeded(t);
  const both = await servers(t, root);
  const bots = JSON.parse((await ask(both.node, both.owner, "GET", "/api/bots")).text);
  const botId = (bots.bots ?? bots)[0].id;
  assert.equal((await ask(both.rust, both.owner, "GET", "/api/routines")).status, 200);
  const before = files(both.rust.dir);
  for (const body of [
    { target: "room-goal" }, { runOn: "cloud" }, { attachments: [{ id: "a", path: "/tmp/a", name: "a" }] }, { modelSelection: { instanceId: "x", model: "y" } },
    { schedule: { type: "cron", expression: "0 9 * * 1", timeZone: "UTC" } }, { schedule: { type: "limit_reset", engine: "claude" } }, { checks: ["mail"] },
    { script: { code: "1" } }, { access: "read-and-draft" }, { deliver: "brief" }, { computer: "cloud" }, { botIds: [botId, "other"] }, { useLentComputer: true },
  ]) {
    const answer = await ask(both.rust, both.owner, "POST", "/api/routines", { name: "a", prompt: "x", botId, schedule: { type: "daily", time: "09:00" }, ...body });
    assert.equal(answer.status, 501, JSON.stringify(body));
  }
  assert.deepEqual(files(both.rust.dir), before);
  assert.equal(before["routines.json"], null);
});
