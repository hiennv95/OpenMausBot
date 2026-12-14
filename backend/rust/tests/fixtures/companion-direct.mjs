import assert from "node:assert/strict";
import { once } from "node:events";
import { get } from "node:http";
import { http, json } from "../../../../companion/test/e2e/rig.ts";
import { DeviceRegistry, MAX_DEVICES } from "../../../../companion/src/devices.ts";
import { standaloneTransportKey } from "../../../../companion/src/e2e/config.ts";
import { credentialHash, keyId, psk } from "../../../../companion/src/e2e/credentials.ts";
import { encodePayload1, newConn, phoneHello, TRANSPORT_DIRECT } from "../../../../companion/src/e2e/noise.ts";
import { dial, DIRECT_PROTOCOL } from "../../../../companion/src/e2e/phone.ts";
import { decodeFrame, GO_AWAY, TYPE } from "../../../../companion/src/e2e/yamux.ts";

if (["seed", "seed-local", "seed-fleet"].includes(process.argv[2])) {
  const registry = new DeviceRegistry();
  const key = standaloneTransportKey();
  const paired = registry.redeem(registry.openPairing().token, "Existing phone");
  assert.ok("device" in paired);
  assert.equal(registry.pairing(), null);
  if (process.argv[2] === "seed-local") assert.ok(registry.setRoutes(paired.device.id, "local"));
  const count = process.argv[2] === "seed-fleet" ? Number(process.argv[3]) : 2;
  assert.ok(Number.isInteger(count) && count >= 1 && count <= MAX_DEVICES);
  const seedState = process.argv[2] === "seed-fleet" ? process.argv[4] : null;
  if (seedState !== null) assert.ok(seedState === "encrypted" || seedState === "legacy");
  if (seedState === "encrypted") registry.markE2E(paired.device.id);
  let otherToken;
  for (let index = 1; index < count; index++) {
    const other = registry.redeem(registry.openPairing().token, "Other phone");
    assert.ok("device" in other);
    if (seedState !== null) registry.markE2E(other.device.id);
    otherToken ??= other.token;
  }
  console.log(JSON.stringify({
    device: paired.device.id,
    key: key.publicKey.toString("base64url"),
    token: paired.token,
    otherToken,
  }));
} else if (process.argv[2] === "verify-revoked") {
  let config = "";
  for await (const chunk of process.stdin) config += chunk;
  const { token, otherToken, revokedToken } = JSON.parse(config);
  const registry = new DeviceRegistry();
  assert.equal(registry.devicesUnreadable(), false);
  assert.equal(registry.authenticate(token), null);
  assert.equal(registry.authenticate(revokedToken), null);
  assert.ok(registry.authenticate(otherToken));
} else {
  const url = process.argv[2];
  let config = "";
  for await (const chunk of process.stdin) config += chunk;
  const { key, token, otherToken } = JSON.parse(config);
  const remoteStatic = Buffer.from(key, "base64url");
  const options = {
    url, remoteStatic, transportByte: TRANSPORT_DIRECT, app: "OpenMausBot",
    psk: psk(credentialHash(token), keyId(remoteStatic)), timeoutMs: 2000,
  };

  await assert.rejects(dial({ ...options, psk: Buffer.alloc(32) }), { code: 4001 });
  const client = new WebSocket(url, [DIRECT_PROTOCOL]);
  await new Promise((resolve, reject) => {
    client.addEventListener("open", () => client.send("not a Noise message"));
    client.addEventListener("message", () => reject(new Error("unexpected handshake response")));
    client.addEventListener("close", (event) => {
      try { assert.equal(event.code, 4001); resolve(); } catch (error) { reject(error); }
    });
    client.addEventListener("error", reject);
  });

  const malformed = new WebSocket(url, [DIRECT_PROTOCOL]);
  malformed.binaryType = "arraybuffer";
  const conn = newConn();
  const hello = phoneHello(
    { remoteStatic, psk: options.psk, transport: TRANSPORT_DIRECT },
    encodePayload1(conn, options.app), conn.toString("base64url"),
  );
  let keys;
  let goAway = false;
  await new Promise((resolve, reject) => {
    malformed.addEventListener("open", () => malformed.send(hello.message1));
    malformed.addEventListener("message", (event) => {
      try {
        if (!keys) {
          keys = hello.finish(Buffer.from(event.data));
          malformed.send(keys.send.seal(Buffer.alloc(11)));
        } else {
          const frame = decodeFrame(keys.receive.open(Buffer.from(event.data)));
          assert.equal(frame.type, TYPE.goAway);
          assert.equal(frame.length, GO_AWAY.protocol);
          goAway = true;
        }
      } catch (error) { reject(error); }
    });
    malformed.addEventListener("close", (event) => {
      try { assert.equal(event.code, 4000); assert.ok(goAway); resolve(); } catch (error) { reject(error); }
    });
    malformed.addEventListener("error", reject);
  });

  const session = await dial(options);
  const snapshotPath = "/api/bots?messages=200&tail=20";
  const unmounted = process.argv[3] === "without-workspace";
  const checks = [
    ["GET", "/api/health", {}, 200],
    ["GET", snapshotPath, {}, 401],
    ["GET", snapshotPath, { token: otherToken }, 401],
    ["GET", snapshotPath, { token, headers: { Origin: "https://example.invalid" } }, 403],
    ["GET", "/api/%62ots?messages=200&tail=20", { token }, 404],
    ["GET", "/api/auth/session", { token, headers: { "x-openmausbot-desktop-owner": "a".repeat(43) } }, 404],
    ["POST", "/api/bots", { token }, 404],
  ];
  await Promise.all(checks.map(async ([method, path, init, status]) => {
    const result = await http(session, method, path, init);
    assert.equal(result.status, status, `${method} ${path}: ${result.body}`);
    if (path === "/api/health") assert.deepEqual(json(result), { app: "openmausbot" });
  }));
  if (unmounted) {
    assert.equal((await http(session, "GET", snapshotPath, { token })).status, 404);
    session.close(1000);
    process.exit(0);
  }
  const snapshot = await http(session, "GET", snapshotPath, { token });
  assert.equal(snapshot.status, 200);
  assert.deepEqual(json(snapshot), {
    bots: [{ id: "bot1", title: "Local fixture" }],
    botQueuedMessages: {},
    cursor: "direct:1",
  });
  const request = get({
    host: "companion",
    path: "/api/events?frames=thread",
    headers: { authorization: `Bearer ${token}`, "last-event-id": "direct:0" },
    createConnection: () => session.openStream(),
    signal: AbortSignal.timeout(5000),
  });
  const [response] = await once(request, "response");
  assert.equal(response.statusCode, 200);
  assert.equal(response.headers["cache-control"], "private, no-store, no-transform");
  let replay = "";
  for await (const bytes of response) {
    replay += bytes;
    if (replay.includes("id: direct:1") && replay.includes('"title":"Edited"')) break;
  }
  assert.match(replay, /"resumed":true/);
  assert.doesNotMatch(replay, /resumeCursors|sshAlias|held/);
  request.destroy();
  session.close(1000);
}
