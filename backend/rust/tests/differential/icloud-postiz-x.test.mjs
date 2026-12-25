// Gives pinned Node and the Rust server the same iCloud Calendar, Postiz and X card requests on copies of one seeded
// workspace and compares every answer, the files each writes (the sealed sign-in, config.json's mcpServers) and what each
// asked the X relay stand-in. Signing in to iCloud and checking a key or sign-in with Postiz are not compared: the Rust
// server answers those 501 (no CalDAV or remote MCP client yet).
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createCipheriv, createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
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
import { assertNoSecrets, assertSameRequests, fakeService, fakeToken } from "./integrations-rig.mjs";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const ICLOUD_FILE = "icloud-calendar.json.enc";
const ICLOUD_KEY = "icloud-calendar-key";

async function seeded(t) {
  const root = await mkdtemp(join(tmpdir(), "omb-e7-"));
  t.after(() => removeTempDir(root));
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-search", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  return root;
}

/** server/browser-sites.ts encryptBrowserState under a fresh key, as ICloudCalendarStore.put writes it. */
function sealICloud(dir, account) {
  const key = randomBytes(32).toString("hex");
  const nonce = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", createHash("sha256").update(key).digest(), nonce);
  const body = Buffer.concat([cipher.update(JSON.stringify({ version: 1, account }), "utf8"), cipher.final()]);
  writeFileSync(join(dir, ICLOUD_KEY), `${key}\n`, { mode: 0o600 });
  writeFileSync(join(dir, ICLOUD_FILE), Buffer.concat([nonce, body, cipher.getAuthTag()]), { mode: 0o600 });
}

/** `env(side)` is each server's own; `config` edits pinned Node's fixture settings, which the Rust server then starts from. */
async function servers(t, root, { env = () => ({}), config = () => {}, seed = () => {} } = {}) {
  const owner = randomBytes(32).toString("base64url");
  seed(root);
  let nodeDir;
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", ...env("node") },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (fixtureConfig, copy) => {
      nodeDir = copy;
      config(fixtureConfig);
      copyVerificationWorkspace(root, copy);
      for (const name of [ICLOUD_FILE, ICLOUD_KEY]) if (existsSync(join(root, name))) copyFileSync(join(root, name), join(copy, name));
    });
  t.after(() => node.close());
  copyFileSync(join(nodeDir, "config.json"), join(root, "config.json"));
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", ...env("rust") } });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  const [line] = await once(stdout, "line", { signal: AbortSignal.timeout(10_000) });
  const rust = { url: line.split(" ").at(-1), dir: root };
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const headers = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  await waitFor(async () => (await fetch(`${rust.url}/api/auth/session`, { headers: { ...headers, origin: rust.url } })).status === 200, 3_000);
  return { owner, node: { url: node.info.url, dir: nodeDir }, rust };
}

async function ask(server, owner, method, path, { body, raw, type = "application/json" } = {}) {
  const headers = { "sec-fetch-site": "same-origin", origin: server.url, [ownerHeader]: owner };
  const init = { method, headers, signal: AbortSignal.timeout(20_000) };
  if (body !== undefined || raw !== undefined) {
    headers["content-type"] = type;
    init.body = raw ?? JSON.stringify(body);
  }
  const response = await fetch(server.url + path, init);
  return { status: response.status, text: await response.text() };
}

const mcpServers = (dir) => JSON.parse(readFileSync(join(dir, "config.json"), "utf8")).mcpServers ?? null;
const backups = (dir) => readdirSync(dir).filter((name) => name.startsWith("config.json.bak.")).length;
const sealed = (dir) => (existsSync(join(dir, ICLOUD_FILE)) ? readFileSync(join(dir, ICLOUD_FILE)).toString("base64") : null);

/** Each step: [method, path, options]; the stand-in origins differ by side and are named alike before comparing. */
async function compare(both, label, steps, origins = {}) {
  const named = (side, text) => Object.entries(origins).reduce((out, [name, urls]) => out.split(urls[side]).join(`<${name}>`).split(urls[side].replace("http://", "")).join(`<${name}-host>`), text);
  for (const [method, path, options] of steps) {
    const answers = {};
    for (const side of ["node", "rust"]) {
      const answer = await ask(both[side], both.owner, method, path, options);
      answers[side] = { status: answer.status, text: named(side, answer.text) };
    }
    assert.deepEqual(answers.rust, answers.node, `${label}: ${method} ${path} ${JSON.stringify(options?.body) ?? options?.raw ?? ""}`);
    const disk = (side) => ({ mcpServers: JSON.parse(named(side, JSON.stringify(mcpServers(both[side].dir)))), sealed: sealed(both[side].dir) === null });
    assert.deepEqual(disk("rust"), disk("node"), `${label}: files after ${method} ${path}`);
  }
}

test("iCloud Calendar, Postiz and the X card match pinned Node in answers, files and relay requests", { skip: process.platform === "win32", timeout: 300_000 }, async (t) => {
  const token = fakeToken("xrelay");
  const usage = { calls: 12, max: 10, resetsAt: "2027-01-01T00:00:00.000Z", extra: true };
  const relays = { node: await fakeService({ "GET /usage": { body: usage } }), rust: await fakeService({ "GET /usage": { body: usage } }) };
  const postizes = { node: await fakeService(), rust: await fakeService() };
  t.after(() => Promise.all([...Object.values(relays), ...Object.values(postizes)].map((service) => service.close())));
  const root = await seeded(t);
  const account = { appleId: "person@example.com", password: fakeToken("icloud"), connectedAt: 1766656800123 };
  // Each side has its own stand-ins, so each server's requests are counted apart.
  const env = (side) => ({ OMB_CLOUD_X_URL: relays[side].url, OMB_CLOUD_X_TOKEN: token, OMB_POSTIZ_CLOUD_URL: postizes[side].url });
  const both = await servers(t, root, { env, seed: (dir) => sealICloud(dir, account) });
  const origins = { postiz: { node: postizes.node.url, rust: postizes.rust.url } };

  await compare(both, "icloud reads", [["GET", "/api/icloud-calendar"]]);
  assertNoSecrets("icloud status", (await ask(both.rust, both.owner, "GET", "/api/icloud-calendar")).text, [account.password]);
  await compare(both, "icloud refusals", [
    ["POST", "/api/icloud-calendar", { raw: "{}", type: "text/plain" }],
    ["POST", "/api/icloud-calendar", { raw: "{not json" }],
    ["POST", "/api/icloud-calendar", { raw: JSON.stringify({ appleId: "a@b.co", password: "x".repeat(9_000) }) }],
    ["POST", "/api/icloud-calendar", { body: { appleId: "a@b.co", password: "x", extra: 1 } }],
    ["POST", "/api/icloud-calendar", { body: { appleId: " ab ", password: "x" } }],
    ["POST", "/api/icloud-calendar", { body: ["a@b.co", "x"] }],
    ["POST", "/api/icloud-calendar", { body: { appleId: "person", password: "x" } }],
    ["POST", "/api/icloud-calendar", { body: { appleId: "+1 (555) 010-0000", password: "   " } }],
    ["PUT", "/api/icloud-calendar", { body: {} }],
  ]);
  await compare(both, "icloud disconnect", [["DELETE", "/api/icloud-calendar"], ["GET", "/api/icloud-calendar"], ["DELETE", "/api/icloud-calendar"]]);

  await compare(both, "postiz reads and refusals", [
    ["GET", "/api/postiz"],
    ["PUT", "/api/postiz", { body: {} }],
    ["GET", "/api/postiz/sign-in"],
    ["POST", "/api/postiz/nope", { body: {} }],
    ["POST", "/api/postiz/check"],
    ["POST", "/api/postiz/key-check", { raw: "{}", type: "text/plain" }],
    ["POST", "/api/postiz/key-check", { raw: "{not json" }],
    ["POST", "/api/postiz/key-check", { raw: JSON.stringify({ key: "k".repeat(9_000) }) }],
    ["POST", "/api/postiz/key-check", { body: {} }],
    ["POST", "/api/postiz/key-check", { raw: "null" }],
    ["POST", "/api/postiz/key-check", { body: { key: "a b" } }],
    ["POST", "/api/postiz/key-check", { body: { key: "k".repeat(513) } }],
    ["POST", "/api/postiz/key-check", { body: { key: "k", address: 5 } }],
    ...["ftp://p.example.com", "p.example.com", "http://p.example.com", "https://u:p@p.example.com", "https://p.example.com/?a=1", "https://p.example.com/mcp/abc"]
      .map((address) => ["POST", "/api/postiz/key-check", { body: { key: "k", address } }]),
  ], origins);
  await compare(both, "postiz sign-in entry", [
    ["POST", "/api/postiz/sign-in"],
    ["POST", "/api/postiz/sign-in"],
    ["GET", "/api/postiz"],
    ["POST", "/api/postiz/check"],
    ["DELETE", "/api/postiz"],
    ["DELETE", "/api/postiz"],
    ["GET", "/api/postiz"],
  ], origins);
  assert.equal(backups(both.rust.dir), backups(both.node.dir), "a dated copy of config.json per save");

  await compare(both, "x status", [
    ["GET", "/api/x/status"],
    ["GET", "/api/x/status"],
    ["GET", "/api/x/status?refresh=1"],
    ["POST", "/api/x/status", { body: {} }],
  ]);
  for (const relay of Object.values(relays)) relay.mode("forbidden");
  await compare(both, "x status, relay refusing", [["GET", "/api/x/status?refresh=1"], ["GET", "/api/x/status"]]);
  const usageAsks = (side) => relays[side].requests.filter((request) => request.path === "/usage");
  assertSameRequests("x relay", usageAsks("node"), usageAsks("rust"), { secrets: [token], headers: ["authorization", "accept"], allX: false });

  // Gap: pinned Node signs in to iCloud here (refused at the fixture's loopback-only block); the Rust server answers 501.
  // Neither saves a sign-in.
  const connect = { body: { appleId: "person@example.com", password: fakeToken("icloud") } };
  const fromNode = await ask(both.node, both.owner, "POST", "/api/icloud-calendar", connect);
  const fromRust = await ask(both.rust, both.owner, "POST", "/api/icloud-calendar", connect);
  assert.equal(fromNode.status, 200);
  assert.equal(JSON.parse(fromNode.text).ok, false);
  assert.equal(fromRust.status, 501);
  assert.deepEqual([sealed(both.node.dir), sealed(both.rust.dir)], [null, null]);
});

test("an own treg key, a Postiz entry the card did not set up and an unreadable iCloud sign-in match pinned Node", { skip: process.platform === "win32", timeout: 240_000 }, async (t) => {
  const root = await seeded(t);
  const both = await servers(t, root, {
    config: (config) => {
      config.treg = { key: fakeToken("treg") };
      config.mcpServers = { ...config.mcpServers, postiz: { command: "postiz-mcp", args: [] } };
    },
    seed: (dir) => {
      writeFileSync(join(dir, ICLOUD_KEY), `${randomBytes(32).toString("hex")}\n`, { mode: 0o600 });
      writeFileSync(join(dir, ICLOUD_FILE), randomBytes(64), { mode: 0o600 });
    },
  });
  await compare(both, "own key", [["GET", "/api/x/status"]]);
  await compare(both, "taken", [["GET", "/api/postiz"], ["POST", "/api/postiz/sign-in"], ["DELETE", "/api/postiz"], ["POST", "/api/postiz/check"]]);
  await compare(both, "unreadable sign-in", [["GET", "/api/icloud-calendar"], ["DELETE", "/api/icloud-calendar"]]);
  assert.notEqual(sealed(both.rust.dir), null, "an unreadable sign-in is left in place");
});
