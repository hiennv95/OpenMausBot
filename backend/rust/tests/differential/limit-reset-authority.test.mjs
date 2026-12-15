import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { writeFileSync } from "node:fs";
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
const limitPath = "/api/limit-resets";
const syntheticOwner = randomBytes(32).toString("base64url");

async function request(server, path, { method = "GET", headers = {}, body } = {}) {
  const response = await fetch(server + path, {
    method, headers: body ? { ...headers, "content-type": "application/json" } : headers,
    ...(body ? { body: JSON.stringify(body) } : {}), signal: AbortSignal.timeout(10_000),
  });
  const [cookie, ...attributes] = response.headers.get("set-cookie")?.split("; ") ?? [];
  return {
    status: response.status, body: await response.json(),
    cookie, attributes,
    cache: response.headers.get("cache-control"),
  };
}

const ownerHeaders = (origin) => ({ origin, "x-openmausbot-desktop-owner": syntheticOwner });

async function pair(origin, scopes, cookie) {
  const invitation = await request(origin, "/api/auth/pairing", {
    method: "POST", headers: ownerHeaders(origin), body: { scopes },
  });
  assert.equal(invitation.status, 200, JSON.stringify(invitation.body));
  const paired = await request(origin, "/api/auth/pair", {
    method: "POST", headers: { origin }, body: {
      code: invitation.body.code, cookie, label: "Limit authority fixture", attemptId: randomUUID(),
    },
  });
  assert.equal(paired.status, 200, JSON.stringify(paired.body));
  assert.deepEqual(paired.body.session.scopes, scopes);
  return {
    id: paired.body.session.id,
    headers: cookie ? { cookie: paired.cookie } : { authorization: `Bearer ${paired.body.token}` },
  };
}

async function observe(origin) {
  const client = await pair(origin, ["client"], false);
  const cookieClient = await pair(origin, ["client"], true);
  const admin = await pair(origin, ["admin"], false);
  const cookieAdmin = await pair(origin, ["admin"], true);
  const observations = {};
  for (const [name, headers] of [
    ["desktop", ownerHeaders(origin)],
    ["client", client.headers],
    ["cookieClient", cookieClient.headers],
    ["admin", admin.headers],
    ["cookieAdmin", cookieAdmin.headers],
    ["bearerWithCookie", { ...admin.headers, ...cookieAdmin.headers }],
    ["crossOriginCookie", { ...cookieAdmin.headers, origin: "https://example.invalid" }],
  ]) {
    const answer = await request(origin, limitPath, { headers });
    if (name === "cookieAdmin") {
      assert.ok(answer.cookie && answer.cookie === headers.cookie, "renew the presented cookie");
      const maxAge = answer.attributes.find(value => value.startsWith("Max-Age="));
      assert.match(maxAge, /^Max-Age=[1-9]\d*$/);
      const seconds = Number(maxAge.slice(8));
      assert.ok(seconds <= 2592000 && seconds >= 2591980);
      assert.deepEqual(answer.attributes.filter(value => value !== maxAge).sort(),
        ["HttpOnly", "Path=/", "SameSite=Lax"]);
    } else {
      assert.ok(!answer.cookie, name);
    }
    if (answer.status === 200) {
      assert.ok(Number.isSafeInteger(answer.body.checkedAt));
      const { engines } = answer.body;
      assert.deepEqual(Object.keys(answer.body).sort(), ["checkedAt", "engines"]);
      answer.body = { engines };
    }
    const { status, body, cache } = answer;
    observations[name] = { status, body, cache };
  }
  for (const [name, session] of [["revokedAdmin", admin], ["revokedCookie", cookieAdmin]]) {
    const revoked = await request(origin, "/api/auth/sessions/" + session.id, {
      method: "DELETE", headers: ownerHeaders(origin),
    });
    assert.equal(revoked.status, 200);
    const { status, body, cache, cookie } = await request(origin, limitPath, { headers: session.headers });
    assert.ok(!cookie, name);
    observations[name] = { status, body, cache };
  }
  return observations;
}

test("standalone limit holds require admin scope on both pinned Node and default Rust", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-limit-authority-"));
  const until = Date.now() + 600_000;
  const holds = JSON.stringify({ "saved-engine": { until, privateNote: "fixture-private" } });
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
  await writeFile(join(root, "limit-holds.json"), holds, { mode: 0o600 });
  node = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: syntheticOwner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, target) => {
    writeFileSync(join(target, "limit-holds.json"), holds, { mode: 0o600 });
  });
  rust = spawn(binary, [], {
    stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" },
  });
  rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: syntheticOwner }) + "\n");
  lines = createInterface({ input: rust.stdout });
  const [line] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const origin = line.split(" ").at(-1);
  await waitFor(async () => (await request(origin, "/api/auth/session", { headers: ownerHeaders(origin) })).status === 200, 3_000);

  const expected = await observe(node.info.url);
  const actual = await observe(origin);
  assert.deepEqual(Object.fromEntries(Object.entries(expected).map(([name, value]) => [name, value.status])), {
    desktop: 200, client: 403, cookieClient: 403, admin: 200,
    cookieAdmin: 200, bearerWithCookie: 200, crossOriginCookie: 403, revokedAdmin: 401, revokedCookie: 401,
  });
  assert.deepEqual(expected.admin.body.engines, [{
    engine: "saved-engine", name: "saved-engine", driver: "claude", window: null, usedPercent: 100,
    resetsAt: until, blocked: true, held: true,
  }]);
  assert.equal(expected.admin.cache, "no-store");
  assert.deepEqual(actual, expected);
  assert.equal(await readFile(join(root, "limit-holds.json"), "utf8"), holds);
});
