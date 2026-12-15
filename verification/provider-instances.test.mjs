import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { writeFileSync } from "node:fs";
import { mkdir, mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { waitFor } from "../companion/test/e2e/wait.ts";
import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";
import { launchVerificationServer } from "./upstream-source.mjs";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../backend/rust/target/release/omb-backend", import.meta.url));
const route = "/api/instances";
const ownerHeader = "x-openmausbot-desktop-owner";

test("production Rust exposes the pinned provider picker contract", { skip: process.platform === "win32", timeout: 45_000 }, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "omb-provider-instances-"));
  const owner = randomBytes(32).toString("base64url");
  const secret = randomBytes(32).toString("base64url");
  let upstream;
  let rust;
  let lines;
  t.after(async () => {
    try {
      if (rust) await waitForExit(rust, { signal: "SIGTERM" });
      lines?.close();
      await upstream?.close();
    } finally {
      await removeTempDir(directory);
    }
  });
  upstream = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
    t.signal, undefined, undefined, undefined, undefined, [], undefined, undefined, (config) => {
      config.instances.claude = {
        driver: "claudeAgent", displayName: "Fixture Claire", enabled: false,
        icon: { kind: "preset", preset: "anthropic" }, environment: { FIXTURE_SECRET: secret },
      };
      config.instances.cacheFixture = { driver: "codex", config: { cli: "codex" } };
      config.instances.hiddenFixture = { driver: "claudeAgent", hidden: true, enabled: false };
      config.instances.unknownFixture = { driver: "fixtureUnknown" };
      writeFileSync(join(directory, "config.json"), JSON.stringify(config));
    });
  await writeFile(join(directory, "environment-id"), randomUUID());
  rust = spawn(binary, [], {
    stdio: ["pipe", "pipe", "inherit"],
    env: { HOME: directory, OMB_DATA_DIR: directory, OMB_DESKTOP_PARENT: "1", PATH: directory },
  });
  rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  lines = createInterface({ input: rust.stdout });
  const [line] = await Promise.race([
    once(lines, "line", { signal: AbortSignal.timeout(10_000) }),
    once(rust, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const candidate = line.split(" ").at(-1);
  const desktop = (url) => ({ origin: url, [ownerHeader]: owner });
  await waitFor(async () => (await fetch(candidate + "/api/auth/session", { headers: desktop(candidate) })).status === 200, 3_000);
  const get = (url, path, headers) => fetch(url + path, { headers, signal: t.signal });
  const post = (url, path, payload, headers) => fetch(url + path, {
    method: "POST", headers: { "content-type": "application/json", ...headers },
    body: JSON.stringify(payload), signal: t.signal,
  });
  const catalog = async (url, headers, path = route) => {
    const response = await get(url, path, headers);
    assert.equal(response.status, 200);
    const body = await response.text();
    assert.ok(!body.includes(secret));
    return JSON.parse(body);
  };
  const readMember = async (url) => {
    const invite = await post(url, "/api/auth/pairing", { scopes: ["client"] }, desktop(url));
    assert.equal(invite.status, 200);
    const { code } = await invite.json();
    const proxy = { "x-forwarded-for": "192.0.2.42", "x-forwarded-proto": "https" };
    const pair = await post(url, "/api/auth/pair", { code, cookie: false, label: "Fixture", attemptId: randomUUID() }, proxy);
    assert.equal(pair.status, 200);
    const { token } = await pair.json();
    const headers = { ...proxy, authorization: "Bearer " + token };
    assert.equal((await get(url, route + "/hidden", headers)).status, 403);
    return catalog(url, headers, route + "?fresh=1");
  };
  const row = (result, id) => result.instances.find(({ instanceId }) => instanceId === id);
  const oracle = await catalog(upstream.info.url, desktop(upstream.info.url));
  const actual = await catalog(candidate, desktop(candidate));
  assert.equal(actual.claudeSignIn, oracle.claudeSignIn);
  assert.equal(actual.claudeSignIn, "terminal");
  assert.deepEqual(actual.instances.map(({ instanceId }) => instanceId), oracle.instances.map(({ instanceId }) => instanceId));
  assert.deepEqual(row(actual, "unknownFixture"), row(oracle, "unknownFixture"));
  const pick = ({ instanceId, displayName, driverKind, icon, access, enabled, models, capabilities }) =>
    ({ instanceId, displayName, driverKind, icon, access, enabled, models, capabilities });
  assert.deepEqual(pick(row(actual, "claude")), pick(row(oracle, "claude")));

  const referenceMember = await readMember(upstream.info.url);
  const member = await readMember(candidate);
  assert.equal(member.claudeSignIn, referenceMember.claudeSignIn);
  assert.deepEqual(row(member, "claude"), row(referenceMember, "claude"));
  assert.deepEqual(await catalog(candidate, {}), { ...actual, claudeSignIn: "in-app" });
  assert.equal((await get(candidate, route, {
    "x-openmausbot-companion": "1", "x-openmausbot-companion-device": "forged", "x-openmausbot-companion-auth": owner,
  })).status, 403);
  assert.equal((await get(candidate, route, { "sec-fetch-site": "cross-site" })).status, 401);
  assert.equal((await post(candidate, route, {}, desktop(candidate))).status, 405);

  const models = { default: "fixture-model", options: [{ id: "fixture-model", label: "Fixture Model" }] };
  const modelDir = join(directory, "providers", "engine-models");
  await mkdir(modelDir, { recursive: true });
  await writeFile(join(modelDir, "cacheFixture.json"), JSON.stringify(models));
  const status = { state: "available", authenticated: true, account: { email: "fixture@example.test" } };
  const statusPath = join(directory, "providers", "engine-status.json");
  const storeStatus = (cli) => writeFile(statusPath, JSON.stringify({
    engines: [{ instanceId: "cacheFixture", driverKind: "codex", cli, snapshot: status }],
  }));
  await storeStatus("codex");
  const restored = row(await catalog(candidate, desktop(candidate)), "cacheFixture");
  assert.deepEqual(restored.models, models);
  assert.deepEqual(restored.snapshot, status);
  assert.deepEqual(row(await readMember(candidate), "cacheFixture").snapshot, { state: "available", authenticated: true });
  await storeStatus("other-codex");
  assert.equal(row(await catalog(candidate, desktop(candidate)), "cacheFixture").snapshot.state, "unavailable");
});
