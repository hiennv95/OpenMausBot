// Smoke test for launcher topologies (b) Rust + Node Companion and
// (c) Rust + Rust Companion: health, pairing, an encrypted device round
// trip, and the denial cases. Run through the pinned archive:
// node verification/with-upstream.mjs node --experimental-strip-types --test verification/mobile-topologies.test.mjs
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { readFile } from "node:fs/promises";
import { test } from "node:test";
import { launchTopology } from "./mobile-topologies.mjs";
import { importUpstream } from "./upstream-source.mjs";
import { http, json } from "../companion/test/e2e/rig.ts";

const [
  { credentialHash, keyId, psk },
  { parseDescriptor },
  { TRANSPORT_DIRECT },
  { dial },
] = await Promise.all([
  importUpstream("companion/src/e2e/credentials.ts"),
  importUpstream("companion/src/e2e/descriptor.ts"),
  importUpstream("companion/src/e2e/noise.ts"),
  importUpstream("companion/src/e2e/phone.ts"),
]);

const snapshotPath = "/api/bots?messages=200&tail=20";

async function tokensFor(launched) {
  return JSON.parse(await readFile(launched.tokensFile, "utf8"));
}

async function expectHealth(launched) {
  const response = await fetch(`${launched.backendUrl}/api/health`, { signal: AbortSignal.timeout(5_000) });
  assert.equal(response.status, 200);
  const body = await response.json();
  assert.equal(body.app, "openmausbot");
  assert.equal(body.pid, launched.backendPid);
}

async function dialInvite({ url, remoteStatic, credential }) {
  const session = await dial({
    url, remoteStatic, transportByte: TRANSPORT_DIRECT,
    psk: psk(credentialHash(credential), keyId(remoteStatic)),
    app: "OpenMausBot",
  });
  return session;
}

test("topology (b): Rust backend behind a Node Companion pairs, serves, and refuses", { timeout: 90_000 }, async (t) => {
  const launched = await launchTopology("b");
  t.after(() => launched.close());
  await expectHealth(launched);
  const { controlToken } = await tokensFor(launched);
  assert.ok(launched.control, "topology (b) exposes the Node Companion control URL");

  const forged = await fetch(`${launched.controlUrl}/pairing`, {
    method: "POST", headers: { "x-openmausbot-control-token": "x".repeat(43) }, signal: AbortSignal.timeout(5_000),
  });
  assert.equal(forged.status, 403);
  await forged.arrayBuffer();

  const invite = await launched.control("/pairing", "POST");
  assert.equal(invite.status, 201);
  const state = await invite.json();
  assert.match(state.token, /^omb_pair_[A-Za-z0-9_-]{43}$/);
  const descriptor = parseDescriptor(state.e2e.descriptor);
  assert.equal(descriptor.outcome, "ok");
  const key = descriptor.transportKey;
  const devicePort = new URL(launched.companionUrl).port;
  const phone = await dialInvite({
    url: `ws://127.0.0.1:${devicePort}/v1/e2e`, remoteStatic: key, credential: state.token,
  });
  t.after(() => phone.shutdown());

  assert.equal((await http(phone, "GET", snapshotPath)).status, 401);
  const paired = await http(phone, "POST", "/api/pair", {
    body: JSON.stringify({ credential: state.token, deviceName: "Topology smoke phone" }),
    headers: { "content-type": "application/json" },
  });
  assert.equal(paired.status, 201, paired.body.toString());
  const { token, device } = json(paired);
  assert.equal(device.name, "Topology smoke phone");

  const snapshot = await http(phone, "GET", snapshotPath, { token });
  assert.equal(snapshot.status, 200, snapshot.body.toString());
  assert.ok(json(snapshot).bots?.[0]?.id);

  const endpoints = await http(phone, "GET", "/api/companion/endpoints");
  assert.equal(endpoints.status, 401);
  await endpoints.body;

  const revoked = await launched.control(`/devices/${device.id}`, "DELETE");
  assert.equal(revoked.status, 200);
  // Revocation closes the device's live sessions, so reprobe on a fresh one:
  // either the dial is refused or the old token reads 401.
  const reprobe = await dialInvite({
    url: `ws://127.0.0.1:${devicePort}/v1/e2e`, remoteStatic: key, credential: token,
  }).then((session) => session, () => null);
  if (reprobe) {
    t.after(() => reprobe.shutdown());
    assert.equal((await http(reprobe, "GET", snapshotPath, { token })).status, 401);
  }
});

test("topology (c): Rust backend with Rust Companion pairs, serves, and refuses", { timeout: 90_000 }, async (t) => {
  const launched = await launchTopology("c");
  t.after(() => launched.close());
  await expectHealth(launched);
  const { owner } = await tokensFor(launched);
  const asOwner = { "x-openmausbot-desktop-owner": owner, origin: launched.backendUrl };

  const anonymous = await fetch(`${launched.backendUrl}/__contract/companion/pairing`, {
    method: "POST", signal: AbortSignal.timeout(5_000),
  });
  assert.equal(anonymous.status, 403);
  await anonymous.arrayBuffer();

  const invitationResponse = await fetch(`${launched.backendUrl}/__contract/companion/pairing`, {
    method: "POST", headers: asOwner, signal: AbortSignal.timeout(5_000),
  });
  assert.equal(invitationResponse.status, 201);
  assert.equal(invitationResponse.headers.get("cache-control"), "private, no-store");
  const invitation = await invitationResponse.json();
  assert.match(invitation.code, /^\d{6}$/);
  assert.equal(invitation.token, invitation.pairing.token);
  assert.deepEqual(invitation.e2e.descriptor, launched.seededCompanion ? { v: 1, k: launched.seededCompanion.key } : invitation.e2e.descriptor);
  assert.deepEqual(invitation.hosts, ["127.0.0.1"]);
  const [endpoint] = invitation.endpoints;
  const descriptorUrl = new URL("/v1/e2e", endpoint.url.replace(/^http:/, "ws:")).href;

  const nativePhone = {
    connect: (credential) => dialInvite({ url: descriptorUrl, remoteStatic: Buffer.from(invitation.e2e.descriptor.k, "base64url"), credential }),
  };
  const pairing = await nativePhone.connect(invitation.token);
  t.after(() => pairing.shutdown());
  assert.equal((await http(pairing, "GET", snapshotPath)).status, 401);

  const redemption = {
    credential: invitation.token, deviceName: "Topology smoke phone", pairRequestId: randomUUID(),
  };
  const accepted = await http(pairing, "POST", "/api/pair", {
    body: JSON.stringify(redemption), headers: { "content-type": "application/json" },
  });
  assert.equal(accepted.status, 201, accepted.body.toString());
  const paired = json(accepted);
  assert.equal(paired.device.name, "Topology smoke phone");

  const snapshot = await http(pairing, "GET", snapshotPath, { token: paired.token });
  assert.equal(snapshot.status, 200, snapshot.body.toString());
  assert.ok(json(snapshot).bots?.[0]?.id);

  assert.equal((await http(pairing, "GET", snapshotPath, { token: `${paired.token}x` })).status, 401);

  const revoked = await fetch(`${launched.backendUrl}/__contract/companion/devices/${paired.device.id}`, {
    method: "DELETE", headers: asOwner, signal: AbortSignal.timeout(5_000),
  });
  assert.equal(revoked.status, 204);
  await revoked.arrayBuffer();
  // Revocation closes the device's live sessions, so reprobe on a fresh one:
  // either the dial is refused or the old token reads 401.
  const reprobe = await nativePhone.connect(paired.token).then((session) => session, () => null);
  if (reprobe) {
    t.after(() => reprobe.shutdown());
    assert.equal((await http(reprobe, "GET", snapshotPath, { token: paired.token })).status, 401);
  }
  const revokedAgain = await fetch(`${launched.backendUrl}/__contract/companion/devices/${paired.device.id}`, {
    method: "DELETE", headers: asOwner, signal: AbortSignal.timeout(5_000),
  });
  assert.equal(revokedAgain.status, 404);
  await revokedAgain.arrayBuffer();
});
