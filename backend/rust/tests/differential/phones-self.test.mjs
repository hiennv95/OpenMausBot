import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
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
const PHONE = { installId: "install-0001", name: "Fixture phone", platform: "ios", appVersion: "1.0", timeZone: "UTC" };

async function request(origin, path, { method = "GET", headers = {}, body, type = "application/json", timeout = 10_000 } = {}) {
  const response = await fetch(origin + path, {
    method, headers: body === undefined ? headers : { ...headers, "content-type": type },
    ...(body === undefined ? {} : { body: typeof body === "string" ? body : JSON.stringify(body) }), signal: AbortSignal.timeout(timeout),
  });
  const text = await response.text();
  let parsed = null;
  try { parsed = text ? JSON.parse(text) : null; } catch { parsed = text; }
  return { status: response.status, cache: response.headers.get("cache-control"), body: parsed };
}

const ownerHeaders = (origin) => ({ origin, "x-openmausbot-desktop-owner": owner });

async function pair(origin, scopes = ["admin", "client"]) {
  const invitation = await request(origin, "/api/auth/pairing", { method: "POST", headers: ownerHeaders(origin), body: { scopes } });
  assert.equal(invitation.status, 200, JSON.stringify(invitation.body));
  const paired = await request(origin, "/api/auth/pair", {
    method: "POST", headers: { origin }, body: { code: invitation.body.code, cookie: false, label: "Phone fixture", attemptId: randomUUID() },
  });
  assert.equal(paired.status, 200, JSON.stringify(paired.body));
  return { id: paired.body.session.id, headers: { authorization: `Bearer ${paired.body.token}` } };
}

/** Session ids and wall-clock times masked, so two servers' answers and files compare. */
function masker(ids) {
  return (text) => {
    if (text === null) return null;
    let out = text.replaceAll(/"(registeredAt|seen)":\d+/g, '"$1":0');
    ids.forEach((id, index) => { out = out.replaceAll(id, `session-${index}`); });
    return out;
  };
}

async function observe(origin, dir) {
  const said = {};
  const phone = await pair(origin);
  const client = await pair(origin, ["client"]);
  const other = await pair(origin);
  const leaving = await pair(origin);
  const mask = masker([phone.id, client.id, other.id, leaving.id]);
  const step = async (name, path, options) => {
    const answer = await request(origin, path, options);
    said[name] = JSON.parse(mask(JSON.stringify(answer)));
    return answer;
  };
  const file = async () => mask(await readFile(join(dir, "phones.json"), "utf8").catch((error) => (error.code === "ENOENT" ? null : Promise.reject(error))));

  await step("desktopSelf", "/api/phones/self", { headers: ownerHeaders(origin) });
  await step("clientSelf", "/api/phones/self", { headers: client.headers });
  await step("clientRegister", "/api/phones/self", { method: "PUT", headers: client.headers, body: { ...PHONE, capabilities: {} } });
  await step("clientList", "/api/phones", { headers: client.headers });
  await step("clientRemove", `/api/phones/session%3A${phone.id}`, { method: "DELETE", headers: client.headers });
  await step("empty", "/api/phones/self", { headers: phone.headers });
  await step("pollFirst", "/api/phones/self/jobs", { headers: phone.headers });
  await step("notJson", "/api/phones/self", { method: "PUT", headers: phone.headers, body: "{}", type: "text/plain" });
  await step("badJson", "/api/phones/self", { method: "PUT", headers: phone.headers, body: "{", type: "application/json; charset=utf-8" });
  await step("emptyBody", "/api/phones/self", { method: "PUT", headers: phone.headers, body: "" });
  await step("invalid", "/api/phones/self", { method: "PUT", headers: phone.headers, body: { ...PHONE, installId: "short", capabilities: {} } });
  await step("tooLarge", "/api/phones/self", { method: "PUT", headers: phone.headers, body: { ...PHONE, capabilities: {}, pad: "x".repeat(17_000) } });
  await step("register", "/api/phones/self", {
    method: "PUT", headers: phone.headers, body: { ...PHONE, extra: true, capabilities: { messages: "send", teleport: "full", calendar: "full" } },
  });
  await step("read", "/api/phones/self", { headers: phone.headers });
  said.fileRegistered = await file();
  await step("twin", "/api/phones/self", { method: "PUT", headers: other.headers, body: { ...PHONE, name: "Same phone, paired again", capabilities: {} } });
  await step("replaced", "/api/phones/self", { headers: phone.headers });
  await step("list", "/api/phones", { headers: ownerHeaders(origin) });
  await step("post", "/api/phones/self", { method: "POST", headers: other.headers, body: {} });
  await step("lease", "/api/phones/self/jobs/job-1/lease", { method: "POST", headers: other.headers });
  await step("resultNotJson", "/api/phones/self/jobs/job-1/result", { method: "POST", headers: other.headers, body: "{}", type: "text/plain" });
  await step("resultInvalid", "/api/phones/self/jobs/job-1/result", { method: "POST", headers: other.headers, body: { ok: true } });
  await step("result", "/api/phones/self/jobs/job-1/result", { method: "POST", headers: other.headers, body: { ok: false, error: "no", code: "later" } });
  await step("poll", "/api/phones/self/jobs", { headers: other.headers, timeout: 40_000 });
  await step("removeBadKey", "/api/phones/%E0%A4%A", { method: "DELETE", headers: ownerHeaders(origin) });
  await step("remove", `/api/phones/session%3A${other.id}`, { method: "DELETE", headers: ownerHeaders(origin) });
  await step("removedRegister", "/api/phones/self", { method: "PUT", headers: other.headers, body: { ...PHONE, capabilities: {} } });
  said.fileRemoved = await file();
  await step("again", "/api/phones/self", { method: "PUT", headers: phone.headers, body: { ...PHONE, installId: "install-0002", capabilities: {} } });
  await step("selfDelete", "/api/phones/self", { method: "DELETE", headers: phone.headers });
  await step("selfDeleteAgain", "/api/phones/self", { method: "DELETE", headers: phone.headers });

  await step("leavingRegister", "/api/phones/self", { method: "PUT", headers: leaving.headers, body: { ...PHONE, installId: "install-0003", capabilities: {} } });
  const polling = request(origin, "/api/phones/self/jobs", { headers: leaving.headers, timeout: 40_000 });
  await new Promise((resolve) => setTimeout(resolve, 500));
  const revoked = await request(origin, `/api/auth/sessions/${leaving.id}`, { method: "DELETE", headers: ownerHeaders(origin) });
  assert.equal(revoked.status, 200, JSON.stringify(revoked.body));
  said.revokedPoll = JSON.parse(mask(JSON.stringify(await polling)));
  await waitFor(async () => !(await file())?.includes("session-3"), 5_000);
  await step("afterRevoke", "/api/phones", { headers: ownerHeaders(origin) });
  said.fileAfter = await file();
  return said;
}

test("a phone's own registration, job polls and removal match pinned Node", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-phones-"));
  let node;
  let rust;
  let lines;
  t.after(async () => {
    await waitForExit(rust, { signal: "SIGTERM" });
    lines?.close();
    await node?.close();
    await removeTempDir(root);
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" });
  rust = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" } });
  rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  lines = createInterface({ input: rust.stdout });
  const [line] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const origin = line.split(" ").at(-1);
  await waitFor(async () => (await request(origin, "/api/auth/session", { headers: ownerHeaders(origin) })).status === 200, 5_000);

  const expected = await observe(node.info.url, node.info.dataDir);
  const actual = await observe(origin, root);
  assert.equal(expected.register.status, 200, JSON.stringify(expected.register.body));
  assert.deepEqual(expected.register.body.phone.registration.capabilities, { messages: "send", calendar: "full" });
  assert.equal(expected.replaced.body.phone, null);
  assert.deepEqual(expected.poll.body, { job: null });
  assert.equal(expected.removedRegister.status, 403);
  assert.equal(expected.revokedPoll.status, 401);
  for (const name of Object.keys(expected)) assert.deepEqual(actual[name], expected[name], name);
});
