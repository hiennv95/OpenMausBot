// Gives pinned Node and the Rust server the same connected-app reads and MCP sign-in requests on copies of one seeded
// workspace, and compares the answers, mcp-oauth.json and the revocations each sent to one stand-in sign-in server.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { existsSync, readFileSync, statSync, writeFileSync } from "node:fs";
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
const FLOW = "0f8fad5b-d9cb-469f-a165-70867728950e";

async function seeded(t, mcpServers, signIns) {
  const root = await mkdtemp(join(tmpdir(), "omb-mcp-sign-in-"));
  t.after(() => removeTempDir(root));
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-search", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  await writeFile(join(root, "mcp-oauth.json"), JSON.stringify(signIns, null, 2), { mode: 0o600 });
  const config = JSON.parse(existsSync(join(root, "config.json")) ? readFileSync(join(root, "config.json"), "utf8") : "{}");
  await writeFile(join(root, "config.json"), JSON.stringify({ ...config, mcpServers }, null, 2));
  return root;
}

async function servers(t, root, mcpServers) {
  const owner = randomBytes(32).toString("base64url");
  let nodeDir;
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, copy) => {
      nodeDir = copy;
      config.mcpServers = mcpServers;
      copyVerificationWorkspace(root, copy);
      writeFileSync(join(copy, "mcp-oauth.json"), readFileSync(join(root, "mcp-oauth.json"), "utf8"), { mode: 0o600 });
    });
  t.after(() => node.close());
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" } });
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

async function ask(server, owner, method, path, body, raw, type = "application/json") {
  const headers = { "sec-fetch-site": "same-origin", origin: server.url, [ownerHeader]: owner };
  const init = { method, headers, signal: AbortSignal.timeout(15_000) };
  if (body !== undefined || raw !== undefined) {
    headers["content-type"] = type;
    init.body = raw ?? JSON.stringify(body);
  }
  const response = await fetch(server.url + path, init);
  return { status: response.status, cache: response.headers.get("cache-control"), text: await response.text() };
}

/** A sign-out answers with the MCP server list; only what a sign-in decides in it is compared here. */
function shown(answer) {
  if (answer.status !== 200) return answer;
  try {
    const body = JSON.parse(answer.text);
    if (!Array.isArray(body.servers)) return answer;
    return { ...answer, text: JSON.stringify({ servers: body.servers.map((s) => [s.name, s.auth ?? null]), signInsLocked: body.signInsLocked ?? null }) };
  } catch {
    return answer;
  }
}

function store(dir) {
  const path = join(dir, "mcp-oauth.json");
  if (!existsSync(path)) return null;
  return { mode: statSync(path).mode & 0o777, text: readFileSync(path, "utf8") };
}

test("connected-app reads and MCP sign-out match pinned Node, in answers, mcp-oauth.json and revocations", { skip: process.platform === "win32", timeout: 240_000 }, async (t) => {
  const auth = await fakeService({
    "POST /revoke": { status: 200, body: {} },
    "POST /revoke-gone": { status: 400, body: { error: "invalid_token" } },
  });
  t.after(() => auth.close());
  const tokens = { access: fakeToken("access"), refresh: fakeToken("refresh"), secret: fakeToken("secret"), second: fakeToken("access") };
  const mcp = "http://127.0.0.1:9/mcp";
  const mcpServers = {
    signed: { url: `${mcp}/signed` },
    public: { url: `${mcp}/public` },
    moved: { url: `${mcp}/moved-now` },
    waiting: { url: `${mcp}/waiting` },
    lent: { url: `${mcp}/lent`, runsOn: { environmentId: "env-1", label: "Ann's Mac" } },
    local: { command: "node" },
  };
  const signIns = {
    servers: {
      signed: { url: `${mcp}/signed`, state: "signed-in", issuer: auth.url, clientId: "app", clientSecret: tokens.secret, tokenAuth: "client_secret_basic",
        tokenEndpoint: `${auth.url}/token`, revocationEndpoint: `${auth.url}/revoke`, tokens: { access: tokens.access, refresh: tokens.refresh, expiresAt: 4102444800000 } },
      public: { url: `${mcp}/public`, state: "signed-in", clientId: "public-app", revocationEndpoint: `${auth.url}/revoke-gone`, tokens: { access: tokens.second } },
      moved: { url: `${mcp}/moved-before`, state: "signed-in", revocationEndpoint: `${auth.url}/revoke`, tokens: { access: fakeToken("access") } },
      waiting: { url: `${mcp}/waiting`, state: "needs-sign-in" },
    },
    spentRefresh: { signed: fakeToken("refresh") },
    spentAt: { signed: 1 },
  };
  const secrets = [...Object.values(tokens), signIns.spentRefresh.signed, signIns.servers.moved.tokens.access];
  const root = await seeded(t, mcpServers, signIns);
  const both = await servers(t, root, mcpServers);

  const steps = [
    ["GET", "/api/connectors/catalog"],
    ["GET", "/api/connectors/connected"],
    ["GET", "/api/connectors"],
    ["GET", "/api/connectors?services=gmail,slack"],
    ["GET", "/api/connectors/tools"],
    ["POST", "/api/mcp/servers/nope/sign-out"],
    ["POST", "/api/mcp/servers/local/sign-out"],
    ["POST", "/api/mcp/servers/lent/sign-out"],
    ["POST", "/api/mcp/servers/email/sign-out"],
    ["GET", "/api/mcp/servers/signed/sign-out"],
    ["POST", `/api/mcp/servers/signed/sign-out/${FLOW}`],
    ["GET", "/api/mcp/servers/signed/sign-in"],
    ["DELETE", "/api/mcp/servers/signed/sign-in"],
    ["GET", `/api/mcp/servers/signed/sign-in/${FLOW}`],
    ["DELETE", `/api/mcp/servers/signed/sign-in/${FLOW}`],
    ["POST", `/api/mcp/servers/signed/sign-in/${FLOW}`, undefined, "callbackUrl=x", "text/plain"],
    ["POST", `/api/mcp/servers/signed/sign-in/${FLOW}`, undefined, "{not json"],
    ["POST", `/api/mcp/servers/signed/sign-in/${FLOW}`, { callbackUrl: 7 }],
    ["POST", `/api/mcp/servers/signed/sign-in/${FLOW}`, { callbackUrl: "http://127.0.0.1:1/mcp-oauth/callback?code=c&state=s" }],
    ["POST", `/api/mcp/servers/signed/sign-in/${FLOW}`, undefined, JSON.stringify({ callbackUrl: "x".repeat(21_000) })],
  ];
  for (const [method, path, body, raw, type] of steps) {
    const label = `${method} ${path}`;
    const answers = {};
    const sent = {};
    for (const side of ["node", "rust"]) {
      const before = auth.requests.length;
      answers[side] = shown(await ask(both[side], both.owner, method, path, body, raw, type));
      sent[side] = auth.requests.slice(before);
      assertNoSecrets(`${side} ${label}`, answers[side].text, secrets);
    }
    assert.deepEqual(answers.rust, answers.node, label);
    assertSameRequests(label, sent.node, sent.rust, { secrets });
    assert.deepEqual(store(both.rust.dir), store(both.node.dir), `mcp-oauth.json after ${label}`);
  }

  // Gap: a sign-out that would succeed answers with Node's whole MCP server list, which Rust does not build yet. It
  // must answer 501 before any revocation is sent or mcp-oauth.json changes.
  for (const name of ["signed", "public", "moved", "waiting"]) {
    const label = `POST /api/mcp/servers/${name}/sign-out`;
    const before = { requests: auth.requests.length, store: store(both.rust.dir) };
    const answer = await ask(both.rust, both.owner, "POST", `/api/mcp/servers/${name}/sign-out`);
    assert.deepEqual([answer.status, JSON.parse(answer.text).error], [501, "This backend does not list MCP servers yet"], label);
    assert.equal(auth.requests.length, before.requests, `${label} sends nothing`);
    assert.deepEqual(store(both.rust.dir), before.store, `mcp-oauth.json after ${label}`);
  }
});
