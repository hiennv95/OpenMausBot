import assert from "node:assert/strict";
import { test } from "node:test";
import { http } from "../../../../companion/test/e2e/rig.ts";
import { JSON_HEADERS, rig, TOPOLOGIES } from "./companion-rig.mjs";

const skip = process.platform === "win32";
const VALUE = "fake-crm-token-0123456789abcdef";
const PASSWORD = "fake-password-9876-zyxw";
const UUID = "0123abcd-0123-4567-89ab-0123456789ab";

/** A paired phone reaches the D1 routes pinned Companion lists and no others; T1 is pinned Node with its Companion. */
test("a paired phone reaches the Vault, logins, command rules and secret cards exactly where pinned Companion lets it", {
  skip, timeout: 300_000,
}, async (t) => {
  const results = {};
  for (const topology of TOPOLOGIES) {
    const r = await rig(t, topology, { reply: "Unused reply.", cadence: "8:100" });
    const token = r.devices[0].token;
    const session = await r.connect(token);
    const bot = r.bot;
    const cases = [
      ["GET", "/api/vault"],
      ["POST", "/api/vault/secrets", { name: "Phone secret", value: VALUE }],
      ["PATCH", `/api/vault/secrets/${UUID}`, { name: "Other" }],
      ["DELETE", `/api/vault/secrets/${UUID}`],
      ["POST", "/api/logins", { site: "accounts.example.com", username: "me", password: PASSWORD }],
      ["PATCH", `/api/logins/${UUID}`, { username: "you" }],
      ["DELETE", `/api/logins/${UUID}`],
      ["GET", `/api/bots/${bot}/command-allowlist`],
      ["POST", `/api/bots/${bot}/command-allowlist`, { command: "ls", cwd: "/work", providerInstanceId: "claude" }],
      ["DELETE", `/api/bots/${bot}/command-allowlist/no-such-rule`],
      ["POST", `/api/bots/${bot}/secret-cards/no-such-card/provide`, {}],
      ["POST", `/api/bots/${bot}/secret-cards/no-such-card/save`, {}],
      ["POST", `/api/bots/${bot}/secret-cards/no-such-card/resume`, {}],
      ["POST", `/api/bots/${bot}/secret-cards/no-such-card/dismiss`, {}],
      ["GET", "/api/logins"],
      ["GET", "/api/vault/secrets"],
      ["GET", "/api/vault/1password"],
      ["POST", "/api/vault/1password/connect", { token: "ops_fake" }],
      ["PATCH", "/api/vault/secrets/S1", { name: "x" }],
      ["PUT", `/api/bots/${bot}/command-allowlist`, {}],
    ];
    const seen = [];
    for (const [method, path, body] of cases) {
      const reply = await http(session, method, path, {
        token, ...(body === undefined ? {} : { headers: JSON_HEADERS, body: JSON.stringify(body) }),
      });
      const text = reply.body.toString();
      assert.ok(!text.includes(VALUE) && !text.includes(PASSWORD), `${topology} ${method} ${path} echoes a value`);
      seen.push([method, path.replace(bot, "<bot>"), reply.status, text ? JSON.parse(text) : null]);
    }
    session.shutdown();
    results[topology] = seen.map(([method, path, status, body]) => ({
      method, path, status, body: JSON.parse(JSON.stringify(body).replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<id>").replace(/"(createdAt|updatedAt)":\d+/g, "\"$1\":0")),
    }));
  }
  assert.deepEqual(results.T2, results.T1);
  assert.deepEqual(results.T3, results.T1);
});
