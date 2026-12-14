import assert from "node:assert/strict";
import { randomBytes, randomUUID } from "node:crypto";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { http, json } from "../companion/test/e2e/rig.ts";
import { pairReferencePhone } from "./fixtures/mobile-direct.mjs";
import { launchVerificationServer } from "./upstream-source.mjs";

test("pinned paired phone can read engine instances and active usage holds with distinct client scopes", { timeout: 45_000 }, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "omb-phone-data-"));
  t.after(() => rm(directory, { force: true, recursive: true }));
  const owner = randomBytes(32).toString("base64url");
  const companion = randomBytes(32).toString("base64url");
  const secret = "fixture-catalog-secret";
  const until = Date.now() + 3_600_000;
  const weekly = Date.now() + 7_200_000;
  const usage = join(directory, "usage.json");
  const window = (usedPercent, resetsAt) => ({
    available: true, usedPercent, remainingPercent: 100 - usedPercent, resetsAt: new Date(resetsAt).toISOString(),
  });
  await writeFile(usage, JSON.stringify({ providers: [{
    id: "codex", name: "Verification Codex", driver: "codex", ok: true, error: null, plan: "Fixture",
    fiveHour: window(100, until), weekly: window(35, weekly), extra: [], models: [],
  }] }));
  const upstream = await launchVerificationServer({
    OMB_TEST_PLAN_USAGE_FILE: usage, OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_TEST_DESKTOP_COMPANION_TOKEN: companion,
  }, t.signal, undefined, undefined, undefined, undefined, ["codex"], undefined, undefined, (config, target) => {
    config.instances.claude.displayName = "Configured Claire";
    config.instances.claude.environment = { ...config.instances.claude.environment, CATALOG_TEST_SECRET: secret };
    writeFileSync(join(target, "limit-holds.json"), JSON.stringify({ claude: { until, guessed: false, heldAt: until - 1000 } }), { mode: 0o600 });
  });
  t.after(() => upstream.close());
  const phone = await pairReferencePhone(t, upstream.info.url, companion);
  const socket = await phone.connect(phone.token);
  const wire = (method, path, token = phone.token, payload) => http(socket, method, path, {
    token, headers: payload ? { "content-type": "application/json" } : undefined,
    body: payload && JSON.stringify(payload),
  });
  const backend = (path, options) => fetch(upstream.info.url + path, { signal: t.signal, ...options });
  for (const path of ["/api/instances", "/api/limit-resets"]) {
    assert.equal((await wire("GET", path, "")).status, 401);
    assert.equal((await backend(path, { headers: {
      "x-openmausbot-companion": "1", "x-openmausbot-companion-device": "forged",
      "x-openmausbot-companion-auth": owner,
    } })).status, 403);
  }
  const catalog = await wire("GET", "/api/instances");
  assert.equal(catalog.status, 200);
  assert.ok(!catalog.body.includes(secret));
  const { instances, claudeSignIn } = json(catalog);
  assert.equal(claudeSignIn, "in-app");
  const claude = instances.find(({ instanceId }) => instanceId === "claude");
  assert.equal(claude.displayName, "Configured Claire");
  assert.equal(claude.driverKind, "claudeAgent");
  assert.ok(claude.models.options.length);
  assert.ok(instances.some(({ instanceId }) => instanceId === "codex"));

  const limits = await wire("GET", "/api/limit-resets");
  assert.equal(limits.status, 200);
  assert.equal(limits.headers["cache-control"], "private, no-store");
  const hostLimits = await backend("/api/limit-resets", { headers: { "x-openmausbot-desktop-owner": owner } });
  assert.equal(hostLimits.status, 200);
  assert.equal(hostLimits.headers.get("cache-control"), "no-store");
  const report = json(limits);
  assert.ok(report.checkedAt > 0);
  assert.deepEqual(report.engines.find(({ engine }) => engine === "codex"), {
    engine: "codex", name: "Verification Codex", driver: "codex", window: "5-hour",
    usedPercent: 100, resetsAt: until, blocked: true,
    windows: [{ window: "5-hour", usedPercent: 100, resetsAt: until }, { window: "weekly", usedPercent: 35, resetsAt: weekly }],
  });
  const hold = report.engines.find(({ engine }) => engine === "claude");
  assert.equal(hold.held, true);
  assert.equal(hold.blocked, true);
  assert.equal(hold.resetsAt, until);
  const refreshed = json(await wire("GET", "/api/limit-resets?refresh=1"));
  assert.deepEqual(refreshed.engines, report.engines);
  assert.equal((await wire("POST", "/api/limit-resets/continue", phone.token, {})).status, 400);
  assert.equal((await wire("POST", "/api/limit-resets/release", phone.token, { engine: "claude" })).status, 404);
  assert.equal((await wire("POST", "/api/limit-resets/after-reset", phone.token, { engine: "claude" })).status, 404);

  const post = (path, body, headers) => backend(path, {
    method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(body),
  });
  const invite = await post("/api/auth/pairing", { scopes: ["client"] }, { origin: upstream.info.url, "x-openmausbot-desktop-owner": owner });
  assert.equal(invite.status, 200);
  const { code } = await invite.json();
  const peer = { "x-forwarded-for": "192.0.2.42", "x-forwarded-proto": "https" };
  const paired = await post("/api/auth/pair", { code, cookie: false, label: "Fixture direct client", attemptId: randomUUID() }, peer);
  assert.equal(paired.status, 200);
  const { token } = await paired.json();
  const client = { ...peer, authorization: "Bearer " + token };
  const member = await backend("/api/instances?fresh=1", { headers: client });
  assert.equal(member.status, 200);
  const memberClaude = (await member.json()).instances.find(({ instanceId }) => instanceId === "claude");
  assert.equal(memberClaude.readOnly, true);
  assert.equal(memberClaude.displayName, claude.displayName);
  for (const field of ["cli", "cliCandidates", "install", "claudeAccount", "endpoint"]) {
    assert.ok(!(field in memberClaude), field);
  }
  assert.equal((await backend("/api/limit-resets", { headers: client })).status, 403);
});
