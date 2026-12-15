import assert from "node:assert/strict";
import { randomBytes, randomUUID } from "node:crypto";
import { launchVerificationServer } from "../../../../upstream-source.mjs";

const owner = randomBytes(32).toString("base64url");
const key = "fixture-only-cartesia-key-7R4K";
const email = "fixture-owner@example.invalid";
const server = await launchVerificationServer({
  OMB_TEST_DESKTOP_OWNER_TOKEN: owner,
  OMB_DEV_TRUST_LOCAL_BROWSER: "0",
}, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config) => {
  config.profile = { name: "Fixture Person", email, aboutMe: "Fixture profile notes" };
  config.tts = { cartesiaKey: key };
  config.everyBotRules = "Fixture owner rules";
});
try {
  const request = (path, headers, body) => fetch(server.info.url + path, {
    headers: body ? { ...headers, "content-type": "application/json" } : headers,
    method: body ? "POST" : "GET",
    body: body ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(5_000),
  });
  const desktop = { origin: server.info.url, "x-openmausbot-desktop-owner": owner };
  const forwarded = { "x-forwarded-for": "192.0.2.42", "x-forwarded-proto": "https" };
  const invite = await request("/api/auth/pairing", desktop, { scopes: ["client"] });
  assert.equal(invite.status, 200);
  const pair = await request("/api/auth/pair", forwarded, {
    code: (await invite.json()).code, label: "Fixture config reader", attemptId: randomUUID(),
  });
  assert.equal(pair.status, 200);
  const { token } = await pair.json();
  const responses = await Promise.all([
    request("/api/config", desktop),
    request("/api/config", { ...forwarded, authorization: `Bearer ${token}` }),
  ]);
  assert.deepEqual(responses.map(({ status }) => status), [200, 200]);
  const texts = await Promise.all(responses.map((response) => response.text()));
  assert.ok(texts.every((text) => !text.includes(key)));
  const [admin, client] = texts.map((text) => JSON.parse(text));
  assert.equal(admin.profile.email, email);
  assert.deepEqual(admin.savedKeys.cartesiaTtsKey, { configured: true, last4: "7R4K" });
  assert.equal(client.profile.email, "");
  assert.equal(client.everyBotRules, undefined);
  assert.deepEqual(client.savedKeys.cartesiaTtsKey, { configured: true });
  const keys = [...new Set([...Object.keys(admin), ...Object.keys(client)])].sort();
  const differing = keys.filter((key) => JSON.stringify(admin[key]) !== JSON.stringify(client[key]));
  process.stdout.write(JSON.stringify({
    adminFields: Object.keys(admin).sort(),
    clientFields: Object.keys(client).sort(),
    differences: Object.fromEntries(differing.map((name) => [name, {
      ...(Object.hasOwn(admin, name) ? { admin: admin[name] } : {}),
      ...(Object.hasOwn(client, name) ? { client: client[name] } : {}),
    }])),
    fullKeyReturned: false,
  }, null, 2) + "\n");
} finally {
  await server.close();
}
