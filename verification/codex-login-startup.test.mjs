import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, realpath, rename, symlink, writeFile } from "node:fs/promises";
import { connect } from "node:net";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { waitFor } from "../companion/test/e2e/wait.ts";
import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../backend/rust/target/release/omb-backend", import.meta.url));
const installedCodex = process.env.OMB_TEST_CODEX_CLI;
const fakeCodex = `#!${process.execPath}
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const args = process.argv.slice(2);
for (const name of ["OPENAI_API_KEY", "FIXTURE_SECRET", "HTTP_PROXY", "OMB_DESKTOP_PARENT"]) {
  assert.equal(process.env[name], undefined);
}
assert.equal(process.cwd(), fs.realpathSync(process.env.TMPDIR));
if (args[0] === "app-server") process.exit(0);
const codexHome = process.env.CODEX_HOME ?? path.join(process.env.HOME, ".codex");
const account = path.basename(codexHome);
fs.appendFileSync(path.join(__dirname, "calls"), JSON.stringify([args.at(-1), account]) + "\\n");
if (args[0] === "--version") {
  assert.equal(process.env.CODEX_HOME, process.env.HOME);
  console.log("codex-cli 1.2.3");
} else {
  assert.deepEqual(args, [
    "-c", 'model_provider="openai"', "-c", "analytics.enabled=false", "-c", "feedback.enabled=false",
    "-c", "check_for_update_on_startup=false", "login", "status",
  ]);
  if (process.env.CODEX_HOME === undefined) {
    assert.equal(path.basename(process.env.HOME), "first-run");
    fs.mkdirSync(path.join(codexHome, "tmp"), { recursive: true });
    if (fs.existsSync(path.join(process.env.HOME, "seed-during-probe"))) {
      fs.writeFileSync(path.join(codexHome, "auth.json"), "{}");
    }
    console.error("Not logged in");
    process.exit(1);
  }
  const fixture = fs.readFileSync(path.join(codexHome, "login-fixture"), "utf8");
  if (account === "account-b") assert.equal(path.basename(process.env.HOME), "second-home");
  if (fixture === "pause") {
    const sleep = new Int32Array(new SharedArrayBuffer(4));
    while (!fs.existsSync(path.join(__dirname, "resume"))) Atomics.wait(sleep, 0, 0, 10);
    console.error("Not logged in");
    process.exitCode = 1;
  } else if (fixture === "signed-out") {
    console.error("Not logged in");
    process.exitCode = 1;
  } else {
    console.log("API key configured - " + fixture);
  }
}
`;

async function launch(t, fixture, workspace, cliDir) {
  const owner = randomBytes(32).toString("base64url");
  await writeFile(join(workspace, "environment-id"), randomUUID());
  const child = spawn(binary, [], {
    stdio: ["pipe", "pipe", "inherit"],
    env: {
      PATH: [cliDir, process.env.PATH].join(delimiter),
      HOME: fixture, OMB_DATA_DIR: workspace, OMB_DESKTOP_PARENT: "1",
      OPENAI_API_KEY: "parent-api-key-must-stay-private", HTTP_PROXY: "http://127.0.0.1:9",
    },
  });
  const lines = createInterface({ input: child.stdout });
  t.after(async () => {
    try {
      await waitForExit(child, { signal: "SIGTERM" });
      assert.equal(child.exitCode, 0);
    } finally {
      lines.close();
      await removeTempDir(fixture);
    }
  });
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const [line] = await Promise.race([
    once(lines, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const url = line.split(" ").at(-1);
  const desktop = { origin: url, "x-openmausbot-desktop-owner": owner };
  const request = async (path, headers, body) => {
    const response = await fetch(url + path, {
      headers: body ? { ...headers, "content-type": "application/json" } : headers,
      method: body ? "POST" : "GET",
      body: body ? JSON.stringify(body) : undefined,
      signal: t.signal,
    });
    assert.equal(response.status, 200);
    return response.json();
  };
  await waitFor(async () => (
    await fetch(url + "/api/auth/session", { headers: desktop, signal: t.signal })
  ).status === 200, 3_000);
  const pair = async (scope) => {
    const { code } = await request("/api/auth/pairing", desktop, { scopes: [scope] });
    const proxy = { "x-forwarded-for": "192.0.2.42", "x-forwarded-proto": "https" };
    const { token } = await request("/api/auth/pair", proxy, {
      code, cookie: false, label: "Fixture", attemptId: randomUUID(),
    });
    return { ...proxy, authorization: "Bearer " + token };
  };
  const member = await pair("client");
  return {
    owner: () => request("/api/instances", desktop),
    refresh: () => request("/api/instances?fresh=1", desktop),
    fallback: () => request("/api/instances?fresh=1", {}),
    member: () => request("/api/instances?fresh=1", member),
    admin: async () => request("/api/instances?fresh=1", await pair("admin")),
  };
}

const snapshot = (rows, id) => rows.instances.find(({ instanceId }) => id === instanceId)?.snapshot;
const available = (version, authenticated) => ({ state: "available", version, authenticated, billing: "subscription" });
const native = (CODEX_HOME, extra = {}) => ({ driver: "codex", environment: { CODEX_HOME }, ...extra });

test("startup attributes native Codex sign-in to its account and projects a read-only mobile snapshot", {
  skip: process.platform === "win32", timeout: 25_000,
}, async (t) => {
  const fixture = await realpath(await mkdtemp(join(tmpdir(), "omb-login-startup-")));
  const workspace = join(fixture, "workspace");
  const cliDir = join(fixture, "bin");
  const homeA = join(fixture, "account-a");
  const homeB = join(fixture, "account-b");
  const link = join(fixture, "account-link");
  const secondHome = join(fixture, "second-home");
  const secret = randomBytes(32).toString("base64url");
  await Promise.all([workspace, cliDir, homeA, homeB, secondHome].map((path) => mkdir(path)));
  const cli = join(cliDir, "codex");
  await writeFile(cli, fakeCodex, { mode: 0o700 });
  await writeFile(join(homeA, "login-fixture"), secret);
  await writeFile(join(homeB, "login-fixture"), "signed-out");
  await symlink(homeA, link);
  const instances = {
    first: native(link, { environment: { CODEX_HOME: link, FIXTURE_SECRET: secret, OPENAI_API_KEY: secret } }),
    second: native(homeB, { environment: { HOME: secondHome, CODEX_HOME: homeB } }),
    plan: native(homeA, { config: { authMode: "chatgpt-plan" } }),
    custom: native(homeA, { config: { cli } }),
    hidden: native(homeA, { hidden: true }),
    disabled: native(homeA, { enabled: false }),
  };
  const config = join(workspace, "config.json");
  await writeFile(config, JSON.stringify({ instances }));
  const server = await launch(t, fixture, workspace, cliDir);
  const version = "codex-cli 1.2.3";
  let owner;
  await waitFor(async () => {
    owner = await server.owner();
    return snapshot(owner, "second")?.state === "available";
  }, 5_000);
  assert.deepEqual(snapshot(owner, "first"), { ...available(version, true), account: { method: "api-key" } });
  assert.deepEqual(snapshot(owner, "second"), available(version, false));
  for (const id of ["plan", "custom", "disabled"]) assert.equal(snapshot(owner, id)?.state, "unavailable");
  assert.equal(snapshot(owner, "hidden"), undefined);
  const member = await server.member();
  assert.deepEqual(snapshot(member, "first"), { state: "available", authenticated: true });
  assert.deepEqual(snapshot(member, "second"), { state: "available", authenticated: false });
  for (const rows of [owner, member]) {
    const wire = JSON.stringify(rows);
    assert.ok(!wire.includes(secret));
    assert.ok(!wire.includes("parent-api-key-must-stay-private"));
    assert.ok(!wire.includes(homeA));
  }
  await symlink(homeB, link + "-next");
  await rename(link + "-next", link);
  assert.equal(snapshot(await server.owner(), "first").state, "unavailable");
  assert.deepEqual(snapshot(await server.owner(), "second"), available(version, false));
  await writeFile(cli + "-next", fakeCodex, { mode: 0o700 });
  await rename(cli + "-next", cli);
  assert.equal(snapshot(await server.member(), "second").state, "unavailable");
  assert.equal(snapshot(await server.fallback(), "second").state, "unavailable");
  const readCalls = async () => (await readFile(join(cliDir, "calls"), "utf8")).trim().split("\n").map(JSON.parse);
  const calls = await readCalls();
  assert.deepEqual(calls.map(([mode]) => mode), ["--version", "status", "status"]);
  assert.deepEqual(calls.slice(1).map(([, home]) => home), ["account-a", "account-b"]);

  await writeFile(config, JSON.stringify({ instances: { second: instances.second } }));
  await writeFile(join(homeB, "login-fixture"), "pause");
  const pending = Promise.all(Array.from({ length: 4 }, () => server.refresh()));
  const concurrent = await Promise.race([
    pending,
    (async () => {
      await waitFor(async () => (await readCalls()).length === 5, 5_000);
      assert.equal(snapshot(await server.member(), "second").state, "unavailable");
      assert.equal(snapshot(await server.fallback(), "second").state, "unavailable");
      await writeFile(join(cliDir, "resume"), "");
      return pending;
    })(),
  ]);
  for (const rows of concurrent) assert.deepEqual(snapshot(rows, "second"), available(version, false));
  assert.deepEqual((await readCalls()).slice(3).map(([mode]) => mode), ["--version", "status"]);

  const firstRun = join(fixture, "first-run");
  await mkdir(firstRun);
  await writeFile(config, JSON.stringify({ instances: {
    firstRun: { driver: "codex", environment: { HOME: firstRun } },
  } }));
  await writeFile(join(firstRun, "seed-during-probe"), "");
  assert.equal(snapshot(await server.refresh(), "firstRun").state, "unavailable");
  await rename(join(firstRun, ".codex"), join(firstRun, "prior-scope"));
  await rename(join(firstRun, "seed-during-probe"), join(firstRun, "seed-disabled"));
  assert.deepEqual(snapshot(await server.refresh(), "firstRun"), available(version, false));
  assert.deepEqual(snapshot(await server.member(), "firstRun"), { state: "available", authenticated: false });
});

test("the installed Codex CLI reads two isolated accounts while external connections are denied", {
  skip: !installedCodex || process.platform !== "darwin", timeout: 25_000,
}, async (t) => {
  const outbound = connect({ host: "192.0.2.1", port: 443, signal: AbortSignal.timeout(1_000) });
  await assert.rejects(once(outbound, "connect"), { code: /^(EPERM|EACCES)$/ });
  const fixture = await realpath(await mkdtemp(join(tmpdir(), "omb-real-login-startup-")));
  const workspace = join(fixture, "workspace");
  const signedOut = join(fixture, "signed-out");
  const localKey = join(fixture, "local-key");
  const cliDir = join(fixture, "bin");
  await Promise.all([workspace, signedOut, localKey, cliDir].map((path) => mkdir(path)));
  const cli = await realpath(installedCodex);
  await symlink(cli, join(cliDir, "codex"));
  const key = "sk-omb-" + randomBytes(24).toString("hex");
  await writeFile(join(localKey, "auth.json"), JSON.stringify({
    auth_mode: "apikey", OPENAI_API_KEY: key,
  }), { mode: 0o600 });
  await writeFile(join(workspace, "config.json"), JSON.stringify({
    instances: { firstRun: { driver: "codex" }, signedOut: native(signedOut), localKey: native(localKey) },
  }));
  const server = await launch(t, fixture, workspace, cliDir);
  let actual;
  await waitFor(async () => {
    actual = await server.owner();
    return snapshot(actual, "localKey")?.state === "available";
  }, 6_000);
  const { version } = snapshot(actual, "signedOut");
  assert.match(version, /^codex-cli \d+\.\d+\.\d+/);
  assert.deepEqual(snapshot(actual, "firstRun"), available(version, false));
  assert.deepEqual(snapshot(actual, "signedOut"), available(version, false));
  assert.deepEqual(snapshot(actual, "localKey"), { ...available(version, true), account: { method: "api-key" } });
  const member = await server.member();
  assert.deepEqual(snapshot(member, "firstRun"), { state: "available", authenticated: false });
  assert.deepEqual(snapshot(member, "signedOut"), { state: "available", authenticated: false });
  assert.deepEqual(snapshot(member, "localKey"), { state: "available", authenticated: true });
  assert.ok(!JSON.stringify([actual, member]).includes(key));
  await rename(join(localKey, "auth.json"), join(localKey, "removed-auth.json"));
  assert.equal(snapshot(await server.owner(), "localKey").authenticated, undefined);
  assert.equal(snapshot(await server.member(), "localKey").authenticated, undefined);
  assert.deepEqual(snapshot(await server.member(), "signedOut"), { state: "available", authenticated: false });
  assert.deepEqual(snapshot(await server.refresh(), "localKey"), available(version, false));
  assert.deepEqual(snapshot(await server.member(), "localKey"), { state: "available", authenticated: false });
  await rename(join(localKey, "removed-auth.json"), join(localKey, "auth.json"));
  assert.deepEqual(snapshot(await server.admin(), "localKey"), { ...available(version, true), account: { method: "api-key" } });
  assert.deepEqual(snapshot(await server.member(), "localKey"), { state: "available", authenticated: true });
});
