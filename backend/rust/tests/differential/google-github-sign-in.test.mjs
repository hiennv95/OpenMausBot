// Gives pinned Node and the Rust server the same Google card and GitHub sign-in requests on copies of one seeded
// workspace, and compares every answer and what each keeps: config.json's mcpServers, mcp-oauth.json, the GitHub sign-in
// folder and the pasted token in the saved-logins vault. Pinned Node's fixture refuses every socket off this computer
// (scripts/testing/bench-launch-block.cjs), so GitHub's API is unreachable for it; Rust asks a stand-in that answers as
// unreachable. A revocation endpoint is a saved address, so both are given the same stand-in for it.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createCipheriv, createDecipheriv, createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { carries, fakeService, fixtureBinary, releaseBinary } from "./integrations-rig.mjs";

const GITHUB_STAND_IN = "OMB_TEST_GITHUB_API";
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const SCOPE = (name) => `https://www.googleapis.com/auth/${name}`;
const GMAIL_SCOPES = [SCOPE("gmail.readonly"), SCOPE("gmail.compose"), SCOPE("gmail.modify")];
const CLIENT = "fake-client-1.apps.example";
const SECRET = "fake-secret-1";
const FAKE_TOKEN = `ghp_${"f".repeat(36)}`;
// The person's own GitHub CLI next to the fixture's node would be found by pinned Node and never by Rust.
const ghBesideNode = existsSync(join(dirname(process.execPath), "gh"));

async function seeded(t, files = {}) {
  const root = await mkdtemp(join(tmpdir(), "omb-google-github-"));
  t.after(() => removeTempDir(root));
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-search", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  for (const [name, content] of Object.entries(files)) {
    mkdirSync(dirname(join(root, name)), { recursive: true });
    writeFileSync(join(root, name), content, { mode: 0o600 });
  }
  return root;
}

const EXTRA = ["mcp-oauth.json", "logins-key", "logins.json.enc", "github/owner/config/hosts.yml"];

async function servers(t, root, { mcpServers, githubApi }) {
  const owner = randomBytes(32).toString("base64url");
  let nodeDir;
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, copy) => {
      nodeDir = copy;
      if (mcpServers) config.mcpServers = mcpServers;
      copyVerificationWorkspace(root, copy);
      for (const name of EXTRA) {
        if (!existsSync(join(root, name))) continue;
        mkdirSync(dirname(join(copy, name)), { recursive: true });
        writeFileSync(join(copy, name), readFileSync(join(root, name)), { mode: 0o600 });
      }
    });
  t.after(() => node.close());
  if (mcpServers) writeFileSync(join(root, "config.json"), JSON.stringify({ mcpServers }, null, 2));
  // Only a contract-fixture build reads the GitHub stand-in; a release build would ask GitHub itself.
  const child = spawn(fixtureBinary(GITHUB_STAND_IN), [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", [GITHUB_STAND_IN]: githubApi } });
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

async function ask(server, owner, method, path, body, raw, type = "application/json") {
  const headers = { "sec-fetch-site": "same-origin", origin: server.url, [ownerHeader]: owner };
  const init = { method, headers, signal: AbortSignal.timeout(30_000) };
  if (body !== undefined || raw !== undefined) {
    if (type) headers["content-type"] = type;
    init.body = raw ?? JSON.stringify(body);
  }
  const response = await fetch(server.url + path, init);
  return { status: response.status, text: await response.text() };
}

function vaultOf(dir) {
  if (!existsSync(join(dir, "logins.json.enc"))) return null;
  const key = createHash("sha256").update(readFileSync(join(dir, "logins-key"), "utf8").trim()).digest();
  const data = readFileSync(join(dir, "logins.json.enc"));
  const decipher = createDecipheriv("aes-256-gcm", key, data.subarray(0, 12));
  decipher.setAuthTag(data.subarray(data.length - 16));
  const kept = JSON.parse(Buffer.concat([decipher.update(data.subarray(12, data.length - 16)), decipher.final()]).toString("utf8"));
  for (const slot of Object.values(kept.github ?? {})) slot.savedAt = "<now>";
  return kept;
}

function sealedVault(document) {
  const hex = randomBytes(32).toString("hex");
  const nonce = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", createHash("sha256").update(hex).digest(), nonce);
  const body = Buffer.concat([cipher.update(JSON.stringify(document), "utf8"), cipher.final()]);
  return { "logins-key": `${hex}\n`, "logins.json.enc": Buffer.concat([nonce, body, cipher.getAuthTag()]) };
}

function kept(dir) {
  const read = (name) => (existsSync(join(dir, name)) ? readFileSync(join(dir, name), "utf8") : null);
  const config = read("config.json");
  return {
    mcpServers: config === null ? null : JSON.parse(config).mcpServers ?? null,
    signIns: read("mcp-oauth.json"),
    githubFolder: existsSync(join(dir, "github", "owner")),
    vault: vaultOf(dir),
  };
}

const normal = (text) => text.replace(/"checkedAt":\d+/g, "\"checkedAt\":<now>");

async function compare(label, both, steps, revocations) {
  for (const [method, path, body, raw, type] of steps) {
    const answers = {};
    const told = {};
    for (const side of ["node", "rust"]) {
      const before = revocations?.requests.length ?? 0;
      const answer = await ask(both[side], both.owner, method, path, body, raw, type);
      answers[side] = { status: answer.status, text: normal(answer.text) };
      told[side] = (revocations?.requests.slice(before) ?? []).map(({ method, path, body }) => ({ method, path, body }));
    }
    const what = `${label}: ${method} ${path} ${JSON.stringify(body) ?? raw ?? ""}`;
    assert.deepEqual(answers.rust, answers.node, what);
    assert.deepEqual(told.rust, told.node, `${what}: revocation requests`);
    assert.deepEqual(kept(both.rust.dir), kept(both.node.dir), `${what}: what each keeps`);
  }
}

test("the Google card's answers, refusals and saved entries match pinned Node", { skip: process.platform === "win32", timeout: 240_000 }, async (t) => {
  const github = await fakeService({});
  t.after(() => github.close());
  github.mode("offline");
  const root = await seeded(t);
  const both = await servers(t, root, { mcpServers: { "google-drive": { command: "drive-tool" } }, githubApi: github.url });
  const app = { clientId: CLIENT, clientSecret: SECRET };
  await compare("empty", both, [
    ["GET", "/api/mcp/google"],
    ["POST", "/api/mcp/google/check"],
    ["GET", "/api/mcp/google/check"],
    ["PATCH", "/api/mcp/google", {}],
    ["DELETE", "/api/mcp/google"],
  ]);
  await compare("refusals", both, [
    ["PUT", "/api/mcp/google", { services: [] }, undefined, null],
    ["PUT", "/api/mcp/google", { services: [] }, undefined, "text/plain"],
    ["PUT", "/api/mcp/google", undefined, "{not json"],
    ["PUT", "/api/mcp/google", undefined, JSON.stringify({ services: [], pad: "x".repeat(17_000) })],
    ["PUT", "/api/mcp/google", { services: "gmail" }],
    ["PUT", "/api/mcp/google", { services: Array(33).fill("gmail") }],
    ["PUT", "/api/mcp/google", { services: [1] }],
    ["PUT", "/api/mcp/google", undefined, "[]"],
    ["PUT", "/api/mcp/google", { services: [], app: "x" }],
    ["PUT", "/api/mcp/google", { services: [], app: [] }],
    ["PUT", "/api/mcp/google", { services: [], app: { clientId: 1 } }],
    ["PUT", "/api/mcp/google", { services: [], app: { clientId: CLIENT, clientSecret: false } }],
    ["PUT", "/api/mcp/google", { services: ["maps"] }],
    ["PUT", "/api/mcp/google", { services: ["gmail"] }],
    ["PUT", "/api/mcp/google", { services: ["drive"], app }],
    ["PUT", "/api/mcp/google", { services: ["gmail"], app: { clientId: " ", clientSecret: SECRET } }],
    ["PUT", "/api/mcp/google", { services: ["gmail"], app: { clientId: CLIENT } }],
    ["PUT", "/api/mcp/google", { services: ["gmail"], app: { clientId: CLIENT, clientSecret: true } }],
    ["PUT", "/api/mcp/google", { services: ["gmail"], app: { clientId: CLIENT, clientSecret: "two words" } }],
    ["PUT", "/api/mcp/google", { services: [], app }],
  ]);
  await compare("turn on", both, [
    ["PUT", "/api/mcp/google", { services: ["gmail", "calendar", "gmail"], app: { clientId: ` ${CLIENT} `, clientSecret: ` ${SECRET}\n` } }],
    ["GET", "/api/mcp/google"],
    ["POST", "/api/mcp/google/check"],
  ]);
  await compare("change", both, [
    ["PUT", "/api/mcp/google", { services: ["gmail"] }],
    ["PUT", "/api/mcp/google", { services: ["gmail"], app: { clientId: CLIENT, clientSecret: true } }],
    ["PUT", "/api/mcp/google", { services: ["gmail", "tasks"], app: { clientId: "fake-client-2.apps.example", clientSecret: true } }],
    ["PUT", "/api/mcp/google", { services: ["gmail", "tasks"], app: { clientId: "fake-client-2.apps.example", clientSecret: "fake-secret-2" } }],
    ["PUT", "/api/mcp/google", { services: [], app: null }],
    ["PUT", "/api/mcp/google", { services: [] }],
    ["GET", "/api/mcp/google"],
    ["DELETE", "/api/mcp/google"],
  ]);
});

test("a Google sign-in reads, signs out and is ended at its revocation address alike", { skip: process.platform === "win32", timeout: 240_000 }, async (t) => {
  const github = await fakeService({});
  t.after(() => github.close());
  github.mode("offline");
  const revocations = await fakeService({ "POST /revoke": () => ({ status: 200, body: {} }) });
  t.after(() => revocations.close());
  const record = (extra) => ({
    servers: {
      "google:account": {
        url: "https://accounts.google.com/", state: "signed-in", issuer: "https://accounts.google.com", clientId: CLIENT,
        tokenAuth: "client_secret_post", revocationEndpoint: `${revocations.url}/revoke`, account: "someone@example.com",
        tokens: { access: "fake-access", refresh: "fake-refresh", scope: [...GMAIL_SCOPES, "openid", "email"].join(" ") }, ...extra,
      },
    },
    spentRefresh: {},
    spentAt: {},
  });
  const mcpServers = {
    "google-gmail": { type: "http", url: "https://gmailmcp.googleapis.com/mcp/v1", headers: {}, enabled: true, oauth: { clientId: CLIENT, clientSecret: SECRET, scopes: GMAIL_SCOPES } },
    "google-tasks": { url: " https://tasksmcp.googleapis.com/mcp/v1 ", enabled: true, oauth: { clientId: CLIENT, clientSecret: SECRET, scopes: [SCOPE("tasks.readonly"), SCOPE("tasks")] } },
  };

  await t.test("signed in, then another app", async (t) => {
    const root = await seeded(t, { "mcp-oauth.json": JSON.stringify(record({ refused: "agent-app", stray: 1 }), null, 2) });
    const both = await servers(t, root, { mcpServers, githubApi: github.url });
    await compare("signed in", both, [
      ["GET", "/api/mcp/google"],
      ["PUT", "/api/mcp/google", { services: ["gmail", "tasks"], app: { clientId: "fake-client-2.apps.example", clientSecret: "fake-secret-2" } }],
      ["GET", "/api/mcp/google"],
    ], revocations);
  });

  await t.test("signing out when Google can't be told", async (t) => {
    const root = await seeded(t, { "mcp-oauth.json": JSON.stringify(record({ tokenAuth: undefined }), null, 2) });
    const both = await servers(t, root, { mcpServers, githubApi: github.url });
    revocations.mode("offline");
    await compare("revoke fails", both, [["DELETE", "/api/mcp/google"], ["GET", "/api/mcp/google"]], revocations);
  });

  await t.test("the last service off ends the sign-in", async (t) => {
    const root = await seeded(t, { "mcp-oauth.json": JSON.stringify(record({}), null, 2) });
    const both = await servers(t, root, { mcpServers, githubApi: github.url });
    revocations.mode("ok");
    await compare("all off", both, [["PUT", "/api/mcp/google", { services: [] }], ["GET", "/api/mcp/google"]], revocations);
  });

  await t.test("a sign-ins file that is not one reads as none and is left as it is", async (t) => {
    const root = await seeded(t, { "mcp-oauth.json": JSON.stringify({ servers: { "google:account": { url: 1 } } }) });
    const both = await servers(t, root, { mcpServers, githubApi: github.url });
    await compare("not a sign-ins file", both, [["GET", "/api/mcp/google"], ["DELETE", "/api/mcp/google"]], revocations);
  });
});

test("GitHub sign-in's answers, refusals and kept sign-ins match pinned Node", { skip: process.platform === "win32" || (ghBesideNode && "GitHub CLI beside node would be pinned Node's own"), timeout: 240_000 }, async (t) => {
  const github = await fakeService({});
  t.after(() => github.close());
  github.mode("offline");

  await t.test("signed out", async (t) => {
    const both = await servers(t, await seeded(t), { githubApi: github.url });
    await compare("signed out", both, [
      ["GET", "/api/github/sign-in"],
      ["GET", "/api/github/sign-in?check=1"],
      ["POST", "/api/github/sign-in/cancel"],
      ["POST", "/api/github/sign-in/sign-out"],
      ["POST", "/api/github/sign-in/nope"],
      ["GET", "/api/github/sign-in/"],
      ["GET", "/api/github/sign-in/start"],
      ["POST", "/api/github/sign-in"],
      ["POST", "/api/github/sign-in/token"],
      ["POST", "/api/github/sign-in/token", { token: 5 }],
      ["POST", "/api/github/sign-in/token", undefined, "{bad"],
      ["POST", "/api/github/sign-in/token", undefined, "null"],
      ["POST", "/api/github/sign-in/token", { token: FAKE_TOKEN, pad: "x".repeat(5_000) }],
      ["POST", "/api/github/sign-in/token", { token: "ghp_short" }],
      ["POST", "/api/github/sign-in/token", { token: `ghp_${"f".repeat(20)} x` }],
      ["POST", "/api/github/sign-in/token", { token: ` ${FAKE_TOKEN}\n` }],
    ]);
  });

  await t.test("OpenMausBot's own GitHub CLI sign-in folder", async (t) => {
    const hosts = "github.com:\n    git_protocol: https\n    users:\n        fake-login:\n    user: fake-login\n";
    const both = await servers(t, await seeded(t, { "github/owner/config/hosts.yml": hosts }), { githubApi: github.url });
    await compare("own folder", both, [
      ["GET", "/api/github/sign-in"],
      ["POST", "/api/github/sign-in/start"],
      ["POST", "/api/github/sign-in/sign-out"],
      ["GET", "/api/github/sign-in"],
    ]);
  });

  await t.test("a pasted token GitHub can't be asked about", async (t) => {
    const vault = sealedVault({ version: 1, logins: [], github: { owner: { token: FAKE_TOKEN, login: "fake-login", savedAt: 1 } } });
    const both = await servers(t, await seeded(t, vault), { githubApi: github.url });
    await compare("saved token", both, [
      ["GET", "/api/github/sign-in"],
      ["GET", "/api/github/sign-in?check=1"],
      ["POST", "/api/github/sign-in/sign-out"],
      ["GET", "/api/github/sign-in"],
    ]);
  });
});

test("the release build does not read the GitHub stand-in, a fixture build does", () => {
  assert.ok(!carries(releaseBinary(), GITHUB_STAND_IN), `${releaseBinary()} must not carry ${GITHUB_STAND_IN}`);
  assert.ok(carries(fixtureBinary(GITHUB_STAND_IN), GITHUB_STAND_IN));
});

// Pinned Node's fixture cannot reach a GitHub stand-in (see scripts/control-omb.ts.patch), so these are Rust's own.
test("Rust keeps a token GitHub accepts and refuses one it does not", { skip: process.platform === "win32", timeout: 120_000 }, async (t) => {
  const github = await fakeService({
    "GET /user": () => ({ status: 200, body: { login: "fake-login" }, headers: { "x-oauth-scopes": "repo, 'read:org', repo" } }),
  });
  t.after(() => github.close());
  const root = await seeded(t);
  const both = await servers(t, root, { githubApi: github.url });
  const post = (body) => ask(both.rust, both.owner, "POST", "/api/github/sign-in/token", body);
  github.mode("ok");
  const accepted = await post({ token: FAKE_TOKEN });
  assert.equal(accepted.status, 200);
  assert.deepEqual({ ...JSON.parse(accepted.text), checkedAt: 0 }, { state: "signed-in", login: "fake-login", source: "token", scopes: ["read:org", "repo"], checkedAt: 0 });
  assert.equal(github.requests.at(-1).headers.authorization, `Bearer ${FAKE_TOKEN}`);
  assert.deepEqual(vaultOf(root).github, { owner: { token: FAKE_TOKEN, login: "fake-login", savedAt: "<now>" } });
  assert.ok(!accepted.text.includes(FAKE_TOKEN));
  github.mode("expired");
  const checked = await ask(both.rust, both.owner, "GET", "/api/github/sign-in?check=1");
  assert.deepEqual(JSON.parse(checked.text), { state: "invalid", login: "fake-login", source: "token", reason: "GitHub no longer accepts this token. Paste a new one." });
  const refused = await post({ token: `ghp_${"e".repeat(36)}` });
  assert.deepEqual({ status: refused.status, body: JSON.parse(refused.text) }, { status: 400, body: { error: "GitHub did not accept this token. Check it and paste it again." } });
  assert.equal(vaultOf(root).github.owner.token, FAKE_TOKEN);
  github.mode("forbidden");
  const limited = await post({ token: `ghp_${"d".repeat(36)}` });
  assert.equal(limited.status, 502);
});
