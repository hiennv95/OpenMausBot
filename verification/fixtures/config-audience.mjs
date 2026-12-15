import assert from "node:assert/strict";
import { randomBytes, randomUUID } from "node:crypto";
import { launchVerificationServer } from "../upstream-source.mjs";

const owner = randomBytes(32).toString("base64url");
const key = "fixture-only-cartesia-key-7R4K";
const customSecret = "fixture-only-forwarding-key";
const identity = {
  vps: { sshAlias: "fixture-private-ssh" },
  vpsServers: [{ name: "Private workstation", sshAlias: "fixture-private-server" }],
  browserProfiles: [{
    id: "work", name: "Work", partitionId: "fixture-private-partition",
    browser: "chrome", cdpUrl: "ws://127.0.0.1:9222/fixture-private-cdp",
  }],
  billing: { currency: "EUR", prices: { default: { inputPerMillion: 0.5, outputPerMillion: 2 } } },
  decisions: { retentionDays: 95 },
  localVm: { mode: "per-bot", maxInstances: 4, preserveInstalledApps: true },
  newBots: { effort: "high" },
  automaticRecovery: { enabled: true, backup: { instanceId: "local", model: "backup/model" } },
  teammateSkills: "ask",
  profile: {
    name: "Fixture Person", email: "fixture@example.invalid", aboutMe: "Owner profile notes",
    avatarUrl: "/api/attachments/owner-avatar.png",
  },
  signIn: { admins: ["fixture@example.invalid"], members: ["reader@example.invalid"] },
  live: {
    provider: "custom", customEndpoint: "http://127.0.0.1:9/v1", customModel: "fixture-private-voice",
  },
  openaiCompat: {
    url: "http://127.0.0.1:9/v1",
    customHeaders: { enabled: true, headers: [
      { name: "X-Fixture-Secret", value: customSecret, secret: true },
      { name: "X-Fixture-Public", value: "fixture-header-value" },
      { name: "X-Fixture-Route", value: "sk-proj-synthetic-api-key-123456789" },
    ] },
  },
};
const server = await launchVerificationServer({
  OMB_TEST_DESKTOP_OWNER_TOKEN: owner,
  OMB_DEV_TRUST_LOCAL_BROWSER: "0",
}, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config) => {
  Object.assign(config, identity);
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
    code: (await invite.json()).code, label: "Config fixture", cookie: false, attemptId: randomUUID(),
  });
  assert.equal(pair.status, 200);
  const { token } = await pair.json();
  const responses = await Promise.all([
    request("/api/config", desktop),
    request("/api/config", { ...forwarded, authorization: `Bearer ${token}` }),
  ]);
  assert.deepEqual(responses.map(({ status }) => status), [200, 200]);
  const texts = await Promise.all(responses.map((response) => response.text()));
  assert.ok(texts.every((text) => !text.includes(key) && !text.includes(customSecret) && !text.includes("fixture-private-cdp")));
  const [admin, client] = texts.map((text) => JSON.parse(text));
  assert.equal(admin.profile.email, "fixture@example.invalid");
  assert.equal(admin.savedKeys.cartesiaTtsKey.last4, "7R4K");
  assert.equal(admin.vps.sshAlias, "fixture-private-ssh");
  assert.equal(admin.vps.servers[0].sshAlias, "fixture-private-server");
  assert.ok(admin.browserProfiles.some((profile) => profile.partitionId === "fixture-private-partition"));
  assert.equal(admin.live.customModel, "fixture-private-voice");
  assert.equal(admin.openaiCompat.customHeaders.headers[1].value, "fixture-header-value");
  assert.equal(admin.openaiCompat.customHeaders.headers[2].value, undefined);
  assert.deepEqual(client.openaiCompat.customHeaders, { configured: true });
  process.stdout.write(JSON.stringify({ admin, client, identity: JSON.stringify(identity) }) + "\n");
} finally {
  await server.close();
}
