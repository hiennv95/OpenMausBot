import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { createServer } from "node:http";
import { mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { launchVerificationServer } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const owner = randomBytes(32).toString("base64url");
/** A synthetic installation credential in the shape the server checks; it opens nothing anywhere. */
const credential = `omb_install_${randomBytes(16).toString("base64url").slice(0, 22)}.${randomBytes(32).toString("base64url").slice(0, 43)}`;
const APNS = "a".repeat(64);
const APNS_NEXT = "b".repeat(64);
const FCM = "F".repeat(70);

/** The push relay of a control plane on loopback: it records each call and answers 503 to a register of a token in
 * `busy`, else 200. */
async function fakeControlPlane() {
  const calls = [];
  const busy = new Set();
  const server = createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    const call = { method: request.method, path: request.url, authorization: request.headers.authorization === `Bearer ${credential}`, type: request.headers["content-type"], body: JSON.parse(body) };
    calls.push(call);
    const [status, answer] = call.path.endsWith("/register") && busy.has(call.body.token) ? [503, { error: "busy" }] : [200, { ok: true }];
    response.writeHead(status, { "content-type": "application/json" });
    response.end(JSON.stringify(answer));
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return { url: `http://127.0.0.1:${server.address().port}`, calls, busy, close: () => new Promise((done) => server.close(done)) };
}

async function request(origin, path, { method = "GET", headers = {}, body, type = "application/json" } = {}) {
  const response = await fetch(origin + path, {
    method, headers: body === undefined ? headers : { ...headers, "content-type": type },
    ...(body === undefined ? {} : { body: typeof body === "string" ? body : JSON.stringify(body) }), signal: AbortSignal.timeout(10_000),
  });
  const text = await response.text();
  return { status: response.status, cache: response.headers.get("cache-control"), body: text ? JSON.parse(text) : null };
}

const ownerHeaders = (origin) => ({ origin, "x-openmausbot-desktop-owner": owner });

async function pair(origin) {
  const invitation = await request(origin, "/api/auth/pairing", { method: "POST", headers: ownerHeaders(origin), body: { scopes: ["admin", "client"] } });
  assert.equal(invitation.status, 200, JSON.stringify(invitation.body));
  const paired = await request(origin, "/api/auth/pair", {
    method: "POST", headers: { origin }, body: { code: invitation.body.code, cookie: false, label: "Push fixture", attemptId: randomUUID() },
  });
  assert.equal(paired.status, 200, JSON.stringify(paired.body));
  return { id: paired.body.session.id, headers: { authorization: `Bearer ${paired.body.token}` } };
}

/** The saved registrations with each session id and wall-clock time masked. */
function masked(text, ids) {
  if (text === null) return null;
  let out = text.replaceAll(/"(createdAt|updatedAt)": \d+/g, '"$1": 0');
  ids.forEach((id, index) => { out = out.replaceAll(id, `session-${index}`); });
  return out;
}

async function observe(origin, dir, plane) {
  const said = {};
  const phone = await pair(origin);
  const other = await pair(origin);
  const ids = [phone.id, other.id];
  const step = async (name, path, options) => {
    const answer = await request(origin, path, options);
    if (answer.body?.device?.updatedAt) answer.body.device.updatedAt = 0;
    said[name] = answer;
  };
  await step("desktop", "/api/push/device", { headers: ownerHeaders(origin) });
  await step("desktopPresence", "/api/push/presence", { method: "PUT", headers: ownerHeaders(origin), body: { away: true } });
  await step("empty", "/api/push/device", { headers: phone.headers });
  await step("notJson", "/api/push/device", { method: "PUT", headers: phone.headers, body: "{}", type: "text/plain" });
  await step("invalid", "/api/push/device", { method: "PUT", headers: phone.headers, body: { platform: "apns", token: "short" } });
  await step("strict", "/api/push/device", { method: "PUT", headers: phone.headers, body: { platform: "apns", token: APNS, botChannels: ["b"] } });
  await step("patch", "/api/push/device", { method: "PATCH", headers: phone.headers, body: {} });
  await step("register", "/api/push/device", { method: "PUT", headers: phone.headers, body: { platform: "apns", token: ` ${APNS.toUpperCase()} `, environment: "sandbox", pairing: "pairing-tag-1", kinds: ["approval", "approval", "done"], mutedBots: ["bot-1"], routineReports: false } });
  await step("read", "/api/push/device", { headers: phone.headers });
  plane.busy.add(APNS_NEXT);
  await step("newToken", "/api/push/device", { method: "PUT", headers: phone.headers, body: { platform: "apns", token: APNS_NEXT } });
  await step("fcm", "/api/push/device", { method: "PUT", headers: other.headers, body: { platform: "fcm", token: FCM, botChannels: ["b1", "b1"] } });
  said.file = masked(await readFile(join(dir, "push-devices.json"), "utf8"), ids);
  await step("away", "/api/push/presence", { method: "PUT", headers: phone.headers, body: { away: true } });
  await step("awayInvalid", "/api/push/presence", { method: "PUT", headers: phone.headers, body: { away: "yes" } });
  await step("awayGet", "/api/push/presence", { headers: phone.headers });
  await step("remove", "/api/push/device", { method: "DELETE", headers: phone.headers });
  await step("removeAgain", "/api/push/device", { method: "DELETE", headers: phone.headers });
  const before = plane.calls.length;
  const revoked = await request(origin, `/api/auth/sessions/${other.id}`, { method: "DELETE", headers: ownerHeaders(origin) });
  assert.equal(revoked.status, 200);
  await waitFor(async () => plane.calls.length > before, 5_000);
  await step("revoked", "/api/push/device", { headers: other.headers });
  said.fileAfter = masked(await readFile(join(dir, "push-devices.json"), "utf8"), ids);
  // Node starts the unregister of a replaced token without waiting, so the two calls may land in either order.
  said.calls = plane.calls.map((call) => JSON.stringify(call)).sort().map((call) => JSON.parse(call));
  return said;
}

test("phone push registration, presence and revocation match pinned Node against a loopback push relay", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-phone-push-"));
  const nodePlane = await fakeControlPlane();
  const rustPlane = await fakeControlPlane();
  let node;
  let rust;
  let lines;
  t.after(async () => {
    await waitForExit(rust, { signal: "SIGTERM" });
    lines?.close();
    await node?.close();
    await nodePlane.close();
    await rustPlane.close();
    await removeTempDir(root);
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  const push = { OMB_PUSH_CREDENTIAL: credential, OMB_PHONE_PUSH: "1" };
  node = await launchVerificationServer({
    ...push, OMB_CONTROL_PLANE_URL: nodePlane.url, OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
  });
  rust = spawn(binary, [], {
    stdio: ["pipe", "pipe", "inherit"],
    env: { ...push, OMB_CONTROL_PLANE_URL: rustPlane.url, OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" },
  });
  rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  lines = createInterface({ input: rust.stdout });
  const [line] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const origin = line.split(" ").at(-1);
  await waitFor(async () => (await request(origin, "/api/auth/session", { headers: ownerHeaders(origin) })).status === 200, 5_000);

  const expected = await observe(node.info.url, node.info.dataDir, nodePlane);
  const actual = await observe(origin, root, rustPlane);
  assert.equal(expected.register.status, 200, JSON.stringify(expected.register.body));
  assert.equal(expected.register.body.relay, "registered");
  assert.equal(expected.newToken.body.relay, "pending");
  assert.deepEqual(expected.calls.map((call) => call.path).sort(), [
    ...Array(3).fill("/v1/installations/self/push/register"),
    ...Array(3).fill("/v1/installations/self/push/unregister"),
  ]);
  assert.ok(expected.calls.every((call) => call.authorization && call.method === "POST"));
  for (const name of Object.keys(expected)) assert.deepEqual(actual[name], expected[name], name);
});
