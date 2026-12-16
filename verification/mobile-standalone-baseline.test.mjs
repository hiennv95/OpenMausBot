import assert from "node:assert/strict";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { writeFileSync } from "node:fs";
import { mkdtemp, readFile, stat, symlink, unlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { join } from "node:path";
import { test } from "node:test";
import { copyVerificationWorkspace, importUpstream, launchVerificationServer, upstreamPath } from "./upstream-source.mjs";
import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";
import { openSse } from "../server/testing/sse.ts";
import { waitFor } from "../companion/test/e2e/wait.ts";

test("the pinned standalone server pairs, scopes, and revokes a native phone session", { timeout: 60_000 }, async (t) => {
  const server = await launchVerificationServer();
  t.after(() => server.close());
  const url = server.info.url;
  const request = (path, options) => fetch(url + path, { signal: AbortSignal.timeout(5_000), ...options });
  const post = (path, body, headers) => request(path, {
    method: "POST",
    headers: { "content-type": "application/json", ...headers },
    body: JSON.stringify(body),
  });
  const forwarded = { "x-forwarded-for": "192.0.2.42", "x-forwarded-proto": "https" };
  assert.equal((await request("/api/bots", { headers: forwarded })).status, 403);

  const invite = await post("/api/auth/pairing", { scopes: ["client"] }, { origin: url });
  assert.equal(invite.status, 200);
  const { credential } = await invite.json();
  assert.equal(typeof credential, "string");

  const phone = { credential, deviceName: "Fixture phone", platform: "ios", pairRequestId: randomUUID() };
  const pairing = await post("/api/pair", phone, forwarded);
  assert.equal(pairing.status, 200);
  const { token, device, serverName } = await pairing.json();
  assert.equal(typeof token, "string");
  assert.equal(device.name, "Fixture phone");
  assert.equal(typeof serverName, "string");
  const retry = await post("/api/pair", phone, forwarded);
  assert.equal(retry.status, 200);
  assert.deepEqual(await retry.json(), { token, device, serverName });
  const reuse = await post("/api/pair", { ...phone, pairRequestId: randomUUID() }, forwarded);
  assert.equal(reuse.status, 401);
  assert.equal((await reuse.json()).code, "pairing_code_wrong");

  const sessionsPath = join(server.info.dataDir, "sessions.json");
  const persisted = await readFile(sessionsPath, "utf8");
  assert.ok(!persisted.includes(token) && !persisted.includes(credential));
  const { version, sessions } = JSON.parse(persisted);
  assert.equal(version, 1);
  assert.equal(sessions.length, 1);
  assert.equal(sessions[0].id, device.id);
  assert.equal(sessions[0].tokenHash, createHash("sha256").update(token).digest("hex"));
  assert.deepEqual(sessions[0].scopes, ["client"]);
  if (process.platform !== "win32") assert.equal((await stat(sessionsPath)).mode & 0o777, 0o600);

  const headers = { ...forwarded, authorization: `Bearer ${token}` };
  const session = await request("/api/auth/session", { headers });
  assert.equal(session.status, 200);
  const identity = await session.json();
  assert.equal(identity.kind, "session");
  assert.equal(identity.id, device.id);
  assert.deepEqual(identity.scopes, ["client"]);
  assert.equal((await request("/api/bots", { headers })).status, 200);
  assert.equal((await request("/api/auth/sessions", { headers })).status, 403);

  const revoke = await request(`/api/auth/sessions/${device.id}`, { method: "DELETE", headers: { origin: url } });
  assert.equal(revoke.status, 200);
  assert.equal((await request("/api/bots", { headers })).status, 401);

  const typedInvite = await post("/api/auth/pairing", { scopes: ["client"] }, { origin: url });
  assert.equal(typedInvite.status, 200);
  const { code } = await typedInvite.json();
  const typed = await post("/api/auth/pair", {
    code, cookie: false, label: "Fixture Android", attemptId: randomUUID(),
  }, forwarded);
  assert.equal(typed.status, 200);
  const typedSession = await typed.json();
  assert.equal(typed.headers.get("set-cookie"), null);
  assert.deepEqual(typedSession.session.scopes, ["client"]);
  assert.equal(typedSession.session.label, "Fixture Android");
  assert.equal(typedSession.environment.environmentId, identity.environmentId);
  const typedHeaders = { ...forwarded, authorization: `Bearer ${typedSession.token}` };
  assert.equal((await request("/api/bots?messages=50", { headers: typedHeaders })).status, 200);
  assert.equal((await request("/api/auth/sessions", { headers: typedHeaders })).status, 403);
});


function normalizeSession(body) {
  const normalize = (session) => ({
    ...session, id: "session-id", createdAt: 0, lastSeenAt: 0, expiresAt: 0,
  });
  return {
    ...body, token: "session-token", session: normalize(body.session),
    environment: { ...body.environment, environmentId: "environment-id" },
  };
}

async function startupReplay(url, headers, cursor) {
  const match = /^([^:]+):(\d+)$/.exec(cursor);
  assert.ok(match, "snapshot returns an SSE cursor");
  const [, epoch, rawSequence] = match;
  const sequence = Number(rawSequence);
  assert.ok(Number.isSafeInteger(sequence));
  const stream = await openSse(
    `${url}/api/events?since=${encodeURIComponent(`${epoch}:0`)}`, headers,
  );
  try {
    const hello = await stream.until((frame) => frame.kind === "hello", 5_000);
    assert.equal(hello.cursor, cursor);
    assert.equal(hello.resumed, true);
    if (sequence > 0) await stream.until((frame) => frame.seq === sequence, 5_000);
    const replay = stream.frames.filter((frame) => Number.isSafeInteger(frame.seq));
    let previous = 0;
    for (const frame of replay) {
      assert.ok(frame.seq > previous && frame.seq <= sequence, "startup replay is ordered and bounded by the snapshot");
      previous = frame.seq;
    }
    return replay.map(({ kind, seq }) => ({ kind, seq }));
  } finally {
    stream.close();
  }
}

async function standaloneContracts(url, owner, dataDir) {
  const request = async (path, options = {}) => {
    const response = await fetch(url + path, { ...options, signal: AbortSignal.timeout(5_000) });
    return { status: response.status, body: await response.json(), cookie: response.headers.get("set-cookie") };
  };
  const post = (path, body, headers) => request(path, {
    method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(body),
  });
  const desktop = { origin: url, "x-openmausbot-desktop-owner": owner };
  const invite = await post("/api/auth/pairing", { scopes: ["client"] }, desktop);
  assert.equal(invite.status, 200, JSON.stringify(invite));
  assert.match(invite.body.code, /^[A-Z2-9]{4}-[A-Z2-9]{4}-[A-Z2-9]{4}$/);
  const typed = { code: invite.body.code.toLowerCase().replaceAll("-", " "), cookie: false, label: "Fixture Android", attemptId: randomUUID() };
  const paired = await post("/api/auth/pair", typed);
  assert.equal(paired.status, 200, JSON.stringify(paired));
  assert.equal(paired.cookie, null);
  assert.deepEqual(paired.body.session.scopes, ["client"]);
  assert.equal(paired.body.session.label, typed.label);
  const retry = await post("/api/auth/pair", typed);
  assert.deepEqual(retry, paired);
  const reused = await post("/api/auth/pair", { ...typed, attemptId: randomUUID() });
  assert.equal(reused.status, 401);
  assert.equal(reused.body.code, "pairing_code_wrong");
  const { token, session } = paired.body;
  const headers = { authorization: `Bearer ${token}` };
  const identity = await request("/api/auth/session", { headers });
  assert.equal(identity.status, 200, JSON.stringify(identity));
  assert.equal(identity.body.id, session.id);
  assert.equal(identity.body.environmentId, paired.body.environment.environmentId);
  const person = `p_${createHash("sha256").update(`session:${session.id}`).digest("base64url").slice(0, 22)}`;
  assert.equal(identity.body.reactor, person);
  assert.equal(identity.body.speaker, person);
  const stored = await readFile(join(dataDir, "sessions.json"), "utf8");
  assert.ok(!stored.includes(token) && !stored.includes(invite.body.credential));
  const rows = JSON.parse(stored).sessions;
  assert.equal(rows.length, 1);
  assert.equal(rows[0].id, session.id);
  assert.equal(rows[0].tokenHash, createHash("sha256").update(token).digest("hex"));
  assert.deepEqual(rows[0].scopes, ["client"]);
  if (process.platform !== "win32") assert.equal((await stat(join(dataDir, "sessions.json"))).mode & 0o777, 0o600);
  const administrative = await request("/api/auth/sessions", { headers });
  const workspace = await request("/api/bots?messages=50", { headers });
  const startup = workspace.status === 200 ? await startupReplay(url, headers, workspace.body.cursor) : null;
  const tickets = [];
  for (let i = 0; i < 6; i++) {
    const issued = await post("/api/auth/stream-ticket", {}, headers);
    assert.equal(issued.status, 200);
    assert.match(issued.body.ticket, /^omb_tick_[A-Za-z0-9_-]{32}$/);
    assert.ok(issued.body.expiresAt > Date.now());
    tickets.push(issued.body.ticket);
  }
  assert.equal(new Set(tickets).size, tickets.length);
  const ticketPath = (ticket) => `/api/events?ticket=${encodeURIComponent(ticket)}`;
  assert.equal((await request(ticketPath(tickets[0]))).status, 401);
  const streamPath = ticketPath(tickets[1]);
  assert.equal((await request(streamPath, { headers: { authorization: "Bearer omb_sess_invalid" } })).status, 401);
  const ticketStream = await openSse(url + streamPath);
  try {
    const hello = await ticketStream.until((frame) => frame.kind === "hello", 5_000);
    assert.equal(hello.cursor, workspace.body.cursor);
    assert.equal(hello.resumed, false);
    assert.equal((await request(streamPath)).status, 401);
  } finally {
    ticketStream.close();
  }
  assert.equal((await request(`/api/auth/session?ticket=${encodeURIComponent(tickets[2])}`, {
    headers: { "x-forwarded-for": "192.0.2.42" },
  })).status, 403);
  const withTicket = await readFile(join(dataDir, "sessions.json"), "utf8");
  assert.ok(tickets.every((ticket) => !withTicket.includes(ticket)));
  const revoked = await request(`/api/auth/sessions/${session.id}`, { method: "DELETE", headers: desktop });
  assert.equal(revoked.status, 200, JSON.stringify(revoked));
  assert.equal((await request(ticketPath(tickets[2]))).status, 401);
  const ended = await request("/api/auth/session", { headers });
  const endedWorkspace = await request("/api/bots?messages=50", { headers });
  const invalid = await request("/api/auth/session", { headers: { authorization: "Bearer omb_sess_neverissued" } });
  const openSession = async (cookie, previousCookie) => {
    const invitation = await post("/api/auth/pairing", { scopes: ["client"] }, desktop);
    assert.equal(invitation.status, 200);
    const body = { code: invitation.body.code, cookie, label: "Logout fixture", attemptId: randomUUID() };
    const headers = { origin: url, ...(previousCookie && { cookie: previousCookie }) };
    const joined = await post("/api/auth/pair", body, headers);
    assert.equal(joined.status, 200);
    if (previousCookie) {
      const retry = await post("/api/auth/pair", body, headers);
      assert.equal(retry.status, 200);
      assert.deepEqual(retry.body, joined.body);
      assert.equal(retry.cookie.split(";", 1)[0], joined.cookie.split(";", 1)[0]);
    }
    return joined;
  };
  const browser = await openSession(true);
  const phone = await openSession(false);
  assert.ok(browser.cookie);
  const cookie = browser.cookie.split(";", 1)[0];
  const cookieName = cookie.split("=", 1)[0];
  const logout = (headers) => post("/api/auth/logout", {}, headers);
  const browserHeaders = { cookie, origin: url };
  const phoneHeaders = { authorization: `Bearer ${phone.body.token}` };
  assert.equal((await logout({ cookie, origin: "https://other.invalid" })).status, 403);
  assert.equal((await logout({ ...browserHeaders, authorization: "Bearer omb_sess_invalid" })).status, 401);
  assert.equal((await request("/api/auth/session", { headers: browserHeaders })).status, 200);
  const browserStream = await openSse(`${url}/api/events`, browserHeaders);
  let replacement;
  try {
    await browserStream.until((frame) => frame.kind === "hello", 5_000);
    const closed = assert.rejects(browserStream.until(() => false, 5_000), /stream closed/);
    [replacement] = await Promise.all([openSession(true, cookie), closed]);
  } finally {
    browserStream.close();
  }
  assert.equal(replacement.body.token, undefined);
  assert.equal(replacement.body.session.pairedAgainAt, undefined);
  const nextCookie = replacement.cookie.split(";", 1)[0];
  assert.notEqual(nextCookie, cookie);
  const nextHeaders = { cookie: nextCookie, origin: url };
  const nextIdentity = await request("/api/auth/session", { headers: nextHeaders });
  assert.equal(nextIdentity.status, 200);
  assert.equal(nextIdentity.body.id, replacement.body.session.id);
  const listed = await request("/api/auth/sessions", { headers: desktop });
  assert.equal(listed.status, 200);
  const replacedStore = JSON.parse(await readFile(join(dataDir, "sessions.json"), "utf8"));
  const newRow = replacedStore.sessions.find((row) => row.id === nextIdentity.body.id);
  assert.ok(newRow.pairedAgainAt >= newRow.createdAt);
  assert.equal(listed.body.sessions.find((row) => row.id === newRow.id)?.pairedAgainAt, newRow.pairedAgainAt);
  assert.ok(!replacedStore.sessions.some((row) => row.id === browser.body.session.id));
  const rePair = await request("/api/auth/session", { headers: browserHeaders });
  assert.equal(rePair.status, 401);
  assert.equal(rePair.body.code, "session_revoked");
  const browserLogout = await logout(nextHeaders);
  assert.equal(browserLogout.status, 200);
  assert.deepEqual(browserLogout.body, { ok: true });
  assert.equal(browserLogout.cookie, `${cookieName}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0`);
  assert.equal((await request("/api/auth/session", { headers: browserHeaders })).body.code, "session_revoked");
  assert.equal((await request("/api/auth/session", { headers: phoneHeaders })).status, 200);
  const phoneStream = await openSse(`${url}/api/events`, phoneHeaders);
  try {
    await phoneStream.until((frame) => frame.kind === "hello", 5_000);
    const closed = assert.rejects(phoneStream.until(() => false, 5_000), /stream closed/);
    await Promise.all([logout(phoneHeaders).then((result) => assert.equal(result.status, 200)), closed]);
  } finally {
    phoneStream.close();
  }
  assert.equal((await request("/api/auth/session", { headers: phoneHeaders })).body.code, "session_revoked");
  const signedOut = JSON.parse(await readFile(join(dataDir, "sessions.json"), "utf8"));
  assert.deepEqual(signedOut.sessions, []);
  return {
    paired: normalizeSession(paired.body),
    identity: { ...identity, body: { ...identity.body, id: "session-id", environmentId: "environment-id", expiresAt: 0, reactor: "session-person", speaker: "session-person" } },
    administrative, reused, revoked, ended, invalid,
    workspace: workspace.status === 200 ? { ...workspace, body: { ...workspace.body, cursor: workspace.body.cursor.replace(/^[^:]+:/, "stream-epoch:") } } : workspace,
    startup,
    rePair,
    logout: { ...browserLogout, cookie: browserLogout.cookie.replace(cookieName, "session-cookie") },
    endedWorkspace,
  };
}

test("the default Rust standalone typed-code session matches pinned Node over HTTP", {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "omb-standalone-parity-"));
  const owner = randomBytes(32).toString("base64url");
  let rust;
  let node;
  let lines;
  t.after(async () => {
    if (rust) await waitForExit(rust, { signal: "SIGTERM" });
    lines?.close();
    if (node) await node.close();
    await removeTempDir(directory);
  });
  await promisify(execFile)(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), directory, "seed-http", randomUUID()], {
    env: { HOME: directory, OMB_DATA_DIR: directory, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 15_000,
  });
  await writeFile(join(directory, "environment-id"), randomUUID());
  node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, copy) => {
      copyVerificationWorkspace(directory, copy);
      writeFileSync(join(directory, "config.json"), JSON.stringify(config, null, 2), { mode: 0o600 });
    });
  const reference = await standaloneContracts(node.info.url, owner, node.info.dataDir);
  const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../backend/rust/target/release/omb-backend", import.meta.url));
  rust = spawn(binary, [], {
    stdio: ["pipe", "pipe", "inherit"],
    env: { HOME: directory, OMB_DATA_DIR: directory, OMB_DESKTOP_PARENT: "1", OMB_APP_VERSION: reference.paired.environment.version },
  });
  rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  lines = createInterface({ input: rust.stdout });
  const [line] = await Promise.race([
    once(lines, "line", { signal: AbortSignal.timeout(10_000) }),
    once(rust, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const url = line.split(" ").at(-1);
  await waitFor(async () => (await fetch(url + "/api/auth/session", {
    headers: { origin: url, "x-openmausbot-desktop-owner": owner }, signal: AbortSignal.timeout(3_000),
  })).status === 200, 3_000);
  const candidate = await standaloneContracts(url, owner, directory);
  for (const contract of Object.keys(reference)) {
    await t.test(contract, () => assert.deepEqual(candidate[contract], reference[contract]));
  }
});

test("the default Rust backend projects hidden providers and config by session scope", {
  skip: process.platform === "win32", timeout: 60_000,
}, async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "omb-hidden-providers-"));
  const owner = randomBytes(32).toString("base64url");
  const secret = randomBytes(32).toString("base64url");
  const { BUILT_IN_DRIVERS } = await importUpstream("server/drivers/builtIn.ts");
  let node;
  let rust;
  let lines;
  t.after(async () => {
    if (rust) await waitForExit(rust, { signal: "SIGTERM" });
    lines?.close();
    if (node) await node.close();
    await removeTempDir(directory);
  });
  const hidden = (driver, rest = {}) => ({ driver, hidden: true, ...rest });
  const configured = {
    "10": hidden("piAgent"),
    "2": hidden("qwenAgent"),
    "01": hidden("unregistered", { displayName: "" }),
    "remembered-🐭": hidden("unregistered"),
    "deleted": hidden("boxAgent"),
    "computer": hidden("claudeAgent", { enabled: false, displayName: "Reused id" }),
    "off": { driver: "claudeAgent", hidden: false, enabled: false },
    "openai": hidden("openai-compat", { environment: { API_KEY: secret }, config: { authorization: secret } }),
    "openrouter": hidden("openai-compat"),
    "claudeApi": hidden("claudeAgent"),
    "xaiApi": hidden("grok"),
    "chatgpt": hidden("codex"),
    "invalid-name": hidden("codex", { displayName: false }),
    "invalid-hidden": hidden("qwenAgent", { hidden: "true" }),
    "invalid-driver": hidden(42),
    ...Object.fromEntries(BUILT_IN_DRIVERS.map(({ driverKind }, index) => [`driver-${index}`, hidden(driverKind)])),
  };
  node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config) => {
      config.instances = { ...config.instances, ...configured };
      config.profile = { name: "Fixture owner", email: "fixture-owner@example.invalid", aboutMe: "Private profile" };
      config.everyBotRules = "Private bot rules";
      config.openai = { key: "fixture-openai-key-CONF" };
      config.tts = { ...config.tts, geminiKey: "fixture-video-gemini-key" };
      config.videoGen = { model: "google/legacy-video", maxPerTurn: 6, dailyUsd: 9.5 };
      writeFileSync(join(directory, "config.json"), "\ufeff" + JSON.stringify(config), { mode: 0o600 });
    });
  await writeFile(join(directory, "environment-id"), randomUUID());
  const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../backend/rust/target/release/omb-backend", import.meta.url));
  rust = spawn(binary, [], {
    stdio: ["pipe", "pipe", "inherit"],
    env: { HOME: directory, OMB_DATA_DIR: directory, OMB_DESKTOP_PARENT: "1" },
  });
  rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  lines = createInterface({ input: rust.stdout });
  const [line] = await Promise.race([
    once(lines, "line", { signal: AbortSignal.timeout(10_000) }),
    once(rust, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const rustUrl = line.split(" ").at(-1);

  const projection = async (url) => {
    const request = (path, options) => fetch(url + path, { signal: AbortSignal.timeout(5_000), ...options });
    const path = "/api/instances/hidden";
    const forwarded = { "x-forwarded-for": "192.0.2.42", "x-forwarded-proto": "https" };
    assert.ok([401, 403].includes((await request(path, { headers: forwarded })).status));
    assert.ok([401, 403].includes((await request("/api/config", { headers: forwarded })).status));
    const desktop = { origin: url, "x-openmausbot-desktop-owner": owner };
    const response = await request(path, { headers: desktop });
    assert.equal(response.status, 200);
    const raw = await response.text();
    assert.ok(!raw.includes(secret));
    const ownerProjection = JSON.parse(raw);
    assert.deepEqual(Object.keys(ownerProjection), ["instances"]);
    assert.ok(ownerProjection.instances.length >= BUILT_IN_DRIVERS.length);
    for (const instance of ownerProjection.instances) {
      assert.deepEqual(Object.keys(instance).sort(), ["displayName", "driverKind", "instanceId"]);
    }
    const configByScope = {};
    for (const [scope, scopes] of [["client", ["client"]], ["adminOnly", ["admin"]], ["admin", ["admin", "client"]]]) {
      const invite = await request("/api/auth/pairing", {
        method: "POST", headers: { ...desktop, "content-type": "application/json" },
        body: JSON.stringify({ scopes }),
      });
      assert.equal(invite.status, 200);
      const pair = await request("/api/auth/pair", {
        method: "POST", headers: { ...forwarded, "content-type": "application/json" },
        body: JSON.stringify({ code: (await invite.json()).code, label: "Provider reader", cookie: false, attemptId: randomUUID() }),
      });
      assert.equal(pair.status, 200);
      const { token, session } = await pair.json();
      const client = { headers: { ...forwarded, authorization: `Bearer ${token}` } };
      const activity = await request("/api/push/activity", client);
      if (scope === "adminOnly") {
        assert.equal(activity.status, 403);
        assert.deepEqual((await activity.json()).errorParams, { scope: "client" });
      } else {
        assert.equal(activity.headers.get("cache-control"), "no-store");
        assert.equal(activity.status, 200);
        assert.deepEqual(await activity.json(), { push: "no-account", activity: null });
      }
      const configResponse = await request("/api/config", client);
      if (scope === "adminOnly") {
        assert.equal(configResponse.status, 403);
        assert.deepEqual((await configResponse.json()).errorParams, { scope: "client" });
      } else {
        const configText = await configResponse.text();
        assert.equal(configResponse.status, 200, `${scope}: ${configText}`);
        assert.ok(!configText.includes("fixture-openai-key-CONF"));
        assert.ok(!configText.includes("fixture-video-gemini-key"));
        const config = JSON.parse(configText);
        configByScope[scope] = {
          profile: config.profile, openai: config.openai, everyBotRules: config.everyBotRules,
          pausedByPerson: config.pausedByPerson, heldBots: config.heldBots,
          videoGen: config.videoGen,
        };
      }
      const clientResponse = await request(path, client);
      if (scopes.includes("admin")) {
        assert.equal(clientResponse.status, 200);
        assert.deepEqual(await clientResponse.json(), ownerProjection);
      } else {
        assert.equal(clientResponse.status, 403);
        const refusal = await clientResponse.json();
        assert.equal(refusal.errorKey, "serverError.auth.lacksScope");
        assert.deepEqual(refusal.errorParams, { scope: "admin" });
      }
      assert.equal((await request(`/api/auth/sessions/${session.id}`, { method: "DELETE", headers: desktop })).status, 200);
      assert.equal((await request(path, client)).status, 401);
      assert.equal((await request("/api/config", client)).status, 401);
      assert.equal((await request("/api/push/activity", client)).status, 401);
    }
    return { instances: ownerProjection.instances, configByScope };
  };

  const [expected, got] = await Promise.all([projection(node.info.url), projection(rustUrl)]);
  assert.deepEqual(got, expected);
  assert.deepEqual(got.configByScope.client, {
    profile: { name: "Fixture owner", email: "" }, openai: { configured: true },
    everyBotRules: undefined, pausedByPerson: { bots: [], departments: [] }, heldBots: [],
    videoGen: {
      provider: "openrouter", model: "google/legacy-video", ready: false, auto: false,
      connections: { openai: true, gemini: true, openrouter: false, xai: false, modelgo: false },
      maxPerTurn: 6, dailyUsd: 9.5,
    },
  });
  assert.equal(got.configByScope.admin.openai.last4, "CONF");
  assert.deepEqual(got.instances.slice(0, 2).map(({ instanceId }) => instanceId), ["2", "10"]);

  const config = join(directory, "config.json");
  const original = await readFile(config);
  const ownerHeaders = { origin: rustUrl, "x-openmausbot-desktop-owner": owner };
  const fetchRust = () => fetch(`${rustUrl}/api/instances/hidden`, { headers: ownerHeaders, signal: AbortSignal.timeout(5_000) });
  const outside = join(directory, "outside.json");
  await writeFile(outside, original);
  await unlink(config);
  await symlink(outside, config);
  assert.equal((await fetchRust()).status, 503);
  assert.deepEqual(await readFile(outside), original);
  await unlink(config);
  assert.deepEqual(await (await fetchRust()).json(), { instances: [] });
  await writeFile(config, `{"instances":{
    "duplicate":{"driver":"codex","hidden":false},
    "next":{"driver":"piAgent","hidden":true},
    "duplicate":{"driver":"claudeAgent","hidden":true},
    "2":{"driver":"qwenAgent","hidden":true},
    "__proto__":{"driver":"codex","hidden":true}
  }}`);
  assert.deepEqual((await (await fetchRust()).json()).instances.map(({ instanceId, driverKind }) =>
    [instanceId, driverKind]), [["2", "qwenAgent"], ["duplicate", "claudeAgent"], ["next", "piAgent"]]);
  await writeFile(config, Buffer.alloc(4 * 1024 * 1024 + 1, 0x20));
  assert.equal((await fetchRust()).status, 503);
});
