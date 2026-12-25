// Gives pinned Node and the Rust server the same webhook requests, on the app's port and on each one's loopback
// receiver, and compares the answers and webhooks.json. A delivery that would start a run is Node's alone: Rust answers
// it 501 and records nothing, which the last test pins.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHmac, randomBytes, randomUUID } from "node:crypto";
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
const FILES = ["webhooks.json", "webhook-key"];

async function seeded(t) {
  const root = await mkdtemp(join(tmpdir(), "omb-webhooks-"));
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
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_WEBHOOK_PORT: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
      nodeDir = copy;
      copyVerificationWorkspace(root, copy);
      for (const name of FILES) if (existsSync(join(root, name))) copyFileSync(join(root, name), join(copy, name));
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
  for (const side of ["node", "rust"]) both[side].hooks = JSON.parse((await ask(both[side], owner, "GET", "/api/webhooks")).text).ingress.baseUrl;
  return both;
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

async function deliver(server, path, { method = "POST", headers = {}, body } = {}) {
  const init = { method, headers, signal: AbortSignal.timeout(10_000) };
  if (body !== undefined) init.body = body;
  const response = await fetch(server.hooks + path, init);
  return { status: response.status, text: await response.text(), type: response.headers.get("content-type") };
}

/** Ids, secrets, seals, ports and clock readings differ between two servers; each is named by the order it first appears. */
function normalizer() {
  const names = new Map();
  const name = (kind) => (value) => {
    if (!names.has(value)) names.set(value, `<${kind}${names.size}>`);
    return names.get(value);
  };
  return (text) => text
    .replace(/"sealedSecret":\s*"[^"]+"/g, "\"sealedSecret\":<sealed>")
    .replace(/whsec_[A-Za-z0-9_-]{43}/g, name("secret"))
    .replace(/wh_[A-Za-z0-9_-]{16}/g, name("endpoint"))
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, name("id"))
    .replace(/\b[0-9a-f]{64}\b/g, name("hash"))
    .replace(/127\.0\.0\.1:\d+/g, "127.0.0.1:<port>")
    .replace(/"(createdAt|updatedAt|receivedAt|lastReceivedAt|verifiedAt|at)":\s*\d+/g, "\"$1\":<now>");
}

function webhookFile(dir) {
  return existsSync(join(dir, "webhooks.json")) ? readFileSync(join(dir, "webhooks.json"), "utf8") : null;
}

async function compare(both, label, steps) {
  both.named ??= { node: normalizer(), rust: normalizer() };
  for (const step of steps) {
    const answers = {};
    for (const side of ["node", "rust"]) {
      const answer = await step(side, both[side]);
      answers[side] = { status: answer.status, text: both.named[side](answer.text) };
      both.last = { ...both.last, [side]: answer };
    }
    assert.deepEqual(answers.rust, answers.node, `${label}: ${step.toString().slice(0, 160)}`);
    const files = Object.fromEntries(["node", "rust"].map((side) => [side, webhookFile(both[side].dir)]));
    assert.deepEqual(files.rust === null ? null : both.named.rust(files.rust), files.node === null ? null : both.named.node(files.node), `${label}: webhooks.json after ${step.toString().slice(0, 120)}`);
    for (const side of ["node", "rust"]) {
      if (existsSync(join(both[side].dir, "webhook-key"))) assert.match(readFileSync(join(both[side].dir, "webhook-key"), "utf8"), /^[0-9a-f]{64}\n$/);
    }
  }
}

const made = {};
const madeOf = (side, name) => made[side][name];
const keep = (both, name) => {
  for (const side of ["node", "rust"]) {
    made[side] ??= {};
    made[side][name] = JSON.parse(both.last[side].text);
  }
};

test("webhook management and the receiver's checks match pinned Node, in answers and in webhooks.json", { skip: process.platform === "win32", timeout: 240_000 }, async (t) => {
  const root = await seeded(t);
  const both = await servers(t, root);
  const bots = JSON.parse((await ask(both.node, both.owner, "GET", "/api/bots")).text);
  const botId = (bots.bots ?? bots)[0].id;
  const api = (method, path, body, raw) => (side, server) => ask(server, both.owner, method, typeof path === "function" ? path(side) : path, body, raw);
  await compare(both, "empty", [api("GET", "/api/webhooks")]);
  await compare(both, "refusals", [
    api("POST", "/api/webhooks", null), api("POST", "/api/webhooks", []), api("POST", "/api/webhooks", {}),
    api("POST", "/api/webhooks", { name: "a", prompt: 1, botId }), api("POST", "/api/webhooks", { name: "a", prompt: "", botId, runOn: "moon" }),
    api("POST", "/api/webhooks", { name: "a", prompt: "", botId, automationId: "nope" }), api("POST", "/api/webhooks", { name: "a", prompt: "", botId, groupId: "" }),
    api("POST", "/api/webhooks", { name: "a", prompt: "", botId, eventTypes: [1] }), api("POST", "/api/webhooks", { name: "a", prompt: "", botId, maxPendingRuns: 0 }),
    api("POST", "/api/webhooks", { name: "a", prompt: "", botId, payloadFilter: { k: 5 } }), api("POST", "/api/webhooks", { name: "a", prompt: "", botId, payloadFilter: Object.fromEntries(Array.from({ length: 11 }, (_, i) => [`k${i}`, "v"])) }),
    api("POST", "/api/webhooks", { name: "  ", prompt: "", botId }), api("POST", "/api/webhooks", { name: "a", prompt: "", botId: " " }),
    api("POST", "/api/webhooks", { name: "a", prompt: "", botId: "missing-bot" }), api("POST", "/api/webhooks", { name: "a", prompt: "", botId, groupId: "room" }),
    api("POST", "/api/webhooks", { name: "a", prompt: "", botId, automationId: randomUUID(), delivery: "post" }),
    api("POST", "/api/webhooks", undefined, "{nope"), api("PATCH", "/api/webhooks/nope", { name: "x" }), api("DELETE", "/api/webhooks/nope"),
    api("POST", "/api/webhooks/nope/rotate"), api("GET", "/api/webhooks/nope/address"), api("POST", "/api/webhooks/nope/test"), api("PUT", "/api/webhooks", {}),
  ]);
  await compare(both, "create", [api("POST", "/api/webhooks", { name: " Deploys ", prompt: " Summarize the deploy ", botId, eventTypes: [" push ", "push", "release", ""], maxPendingRuns: 5, sameConversation: true, extra: 1 })]);
  keep(both, "deploys");
  await compare(both, "create pending", [api("POST", "/api/webhooks", { name: "Pending", prompt: "", botId, enabled: false, verificationPending: true, payloadFilter: { " action ": " opened ", empty: " " } })]);
  keep(both, "pending");
  await compare(both, "create post", [api("POST", "/api/webhooks", { name: "Notes", prompt: "", botId, delivery: "post", runOn: "maus" })]);
  keep(both, "post");
  const id = (name) => (side) => madeOf(side, name).webhook.id;
  const secretOf = (side, name) => made[side][name].credential.secret;
  await compare(both, "edits", [
    api("GET", (side) => `/api/webhooks/${id("deploys")(side)}/address`),
    api("PATCH", (side) => `/api/webhooks/${id("deploys")(side)}`, { name: "Deploys 2", eventTypes: [], maxPendingRuns: null, sameConversation: false }),
    api("PATCH", (side) => `/api/webhooks/${id("deploys")(side)}`, { payloadFilter: { ref: "refs/heads/main" }, preferredThreadId: null }),
    api("PATCH", (side) => `/api/webhooks/${id("deploys")(side)}`, { botId: "missing-bot" }),
    api("PATCH", (side) => `/api/webhooks/${id("deploys")(side)}`, { enabled: "no" }),
    api("PATCH", (side) => `/api/webhooks/${id("deploys")(side)}`, { groupId: "room" }),
    api("PATCH", (side) => `/api/webhooks/${id("deploys")(side)}`, { automationId: randomUUID() }),
    api("PATCH", (side) => `/api/webhooks/${id("post")(side)}`, { enabled: false }),
    api("GET", "/api/webhooks"),
  ]);
  await compare(both, "rotate", [api("POST", (side) => `/api/webhooks/${id("deploys")(side)}/rotate`)]);
  keep(both, "rotated");
  await compare(both, "address after rotate", [api("GET", (side) => `/api/webhooks/${id("deploys")(side)}/address`)]);
  const endpoint = (name) => (side) => madeOf(side, name).webhook.endpointId;
  const hook = (name, more = "") => (side) => `/hooks/${endpoint(name)(side)}${more}`;
  const via = (path, options) => (side, server) => deliver(server, typeof path === "function" ? path(side) : path, typeof options === "function" ? options(side) : options);
  const json = (value, extra = {}) => ({ headers: { "content-type": "application/json", ...extra }, body: JSON.stringify(value) });
  await compare(both, "receiver", [
    via("/health", { method: "GET" }), via("/elsewhere"), via("/hooks/wh_unknown1234567890"), via(hook("pending"), { method: "GET" }),
    via(hook("pending", "/wrong-secret"), json({ a: 1 })), via(hook("pending", "/wrong-secret"), json({ a: 2 })),
    via(hook("pending"), (side) => json({ action: "opened", n: 1.0 }, { authorization: `Bearer ${secretOf(side, "pending")}`, "x-webhook-event": " push ", "idempotency-key": "first" })),
    via(hook("post"), (side) => json({ text: "hi" }, { "x-openmaus-secret": secretOf(side, "post") })),
    via(hook("deploys"), (side) => json({ ref: "refs/heads/dev" }, { "x-github-event": "push", "x-webhook-id": "d1", authorization: `bearer ${madeOf(side, "rotated").credential.secret}` })),
    via(hook("deploys"), (side) => ({ headers: { "content-type": "application/json", authorization: `Bearer ${madeOf(side, "rotated").credential.secret}` }, body: "{broken" })),
    via(hook("deploys"), (side) => ({ headers: { "content-type": "text/plain", authorization: `Bearer ${madeOf(side, "rotated").credential.secret}` }, body: "x".repeat(256 * 1024 + 1) })),
    via(hook("deploys"), (side) => ({ headers: { "content-type": "application/x-www-form-urlencoded", authorization: `Bearer ${madeOf(side, "rotated").credential.secret}` }, body: "ref=refs%2Fheads%2Fdev&ref=x" })),
    via(hook("deploys", "/github"), (side) => ({ headers: { "content-type": "application/json", "x-github-event": "push", "x-github-delivery": "g1", "x-hub-signature-256": `sha256=${"0".repeat(64)}` }, body: "{}" })),
    api("GET", "/api/webhooks"),
  ]);
  await compare(both, "github signature on a pending webhook", [
    api("PATCH", (side) => `/api/webhooks/${id("pending")(side)}`, { verificationPending: true, enabled: false }),
    via(hook("pending", "/github"), (side) => {
      const body = JSON.stringify({ action: "opened" });
      const signature = createHmac("sha256", secretOf(side, "pending")).update(body).digest("hex");
      return { headers: { "content-type": "application/json", "x-github-event": "issues", "x-github-delivery": "g2", "x-hub-signature-256": `sha256=${signature}` }, body };
    }),
    api("DELETE", (side) => `/api/webhooks/${id("post")(side)}`),
    api("DELETE", (side) => `/api/webhooks/${id("post")(side)}`),
    api("GET", "/api/webhooks"),
  ]);
  await compare(both, "filter off", [api("PATCH", (side) => `/api/webhooks/${id("deploys")(side)}`, { payloadFilter: null })]);
  const accepted = await deliver(both.node, hook("deploys")("node"), json({ ref: "main" }, { "x-webhook-id": "dup-1", authorization: `Bearer ${madeOf("node", "rotated").credential.secret}` }));
  assert.equal(accepted.status, 202, accepted.text);
  const saved = { file: readFileSync(join(both.node.dir, "webhooks.json")), key: readFileSync(join(both.node.dir, "webhook-key")) };
  await waitForExit(both.rust.child, { signal: "SIGTERM" });

  await t.test("both read the saved webhooks at start, give the same address back, and keep editing alike", async (t) => {
    const again = await mkdtemp(join(tmpdir(), "omb-webhooks-again-"));
    t.after(() => removeTempDir(again));
    copyVerificationWorkspace(both.node.dir, again);
    await writeFile(join(again, "environment-id"), randomUUID());
    await writeFile(join(again, "webhooks.json"), saved.file);
    await writeFile(join(again, "webhook-key"), saved.key, { mode: 0o600 });
    const restarted = await servers(t, again);
    for (const side of ["node", "rust"]) made[side] = made.node;
    await compare(restarted, "restart", [
      api("GET", "/api/webhooks"),
      (side, server) => ask(server, restarted.owner, "GET", `/api/webhooks/${made.node.deploys.webhook.id}/address`),
      (side, server) => ask(server, restarted.owner, "PATCH", `/api/webhooks/${made.node.pending.webhook.id}`, { name: "Renamed" }),
      (side, server) => deliver(server, `/hooks/${made.node.deploys.webhook.endpointId}/x`, json({})),
      (side, server) => deliver(server, `/hooks/${made.node.deploys.webhook.endpointId}`, json({ again: true }, { "x-webhook-id": " dup-1 ", authorization: `Bearer ${made.node.rotated.credential.secret}` })),
      api("GET", "/api/webhooks"),
    ]);
  });
});

test("a delivery that would start a run is refused with 501 by Rust and recorded nowhere", { skip: process.platform === "win32", timeout: 120_000 }, async (t) => {
  const root = await seeded(t);
  const both = await servers(t, root);
  const bots = JSON.parse((await ask(both.rust, both.owner, "GET", "/api/bots")).text);
  const botId = (bots.bots ?? bots)[0].id;
  const created = JSON.parse((await ask(both.rust, both.owner, "POST", "/api/webhooks", { name: "Run", prompt: "", botId })).text);
  const before = readFileSync(join(root, "webhooks.json"), "utf8");
  const sent = await deliver(both.rust, `/hooks/${created.webhook.endpointId}/${encodeURIComponent(created.credential.secret)}`, { headers: { "content-type": "application/json" }, body: "{}" });
  assert.equal(sent.status, 501);
  assert.equal((await ask(both.rust, both.owner, "POST", `/api/webhooks/${created.webhook.id}/test`, {})).status, 501);
  assert.equal(readFileSync(join(root, "webhooks.json"), "utf8"), before);
});
