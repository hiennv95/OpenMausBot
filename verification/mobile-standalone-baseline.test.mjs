import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import { readFile, stat } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { launchVerificationServer } from "./upstream-source.mjs";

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
