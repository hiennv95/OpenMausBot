import assert from "node:assert/strict";
import { createInterface } from "node:readline";
import { DeviceRegistry } from "../../../../companion/src/devices.ts";
import { standaloneTransportKey } from "../../../../companion/src/e2e/config.ts";
import { b64u, credentialHash, keyId, psk } from "../../../../companion/src/e2e/credentials.ts";
import {
  encodePayload1, newConn, phoneHello, TRANSPORT_DIRECT, TRANSPORT_RELAY,
} from "../../../../companion/src/e2e/noise.ts";

import { decodeFrame, encodeFrame, Mux } from "../../../../companion/src/e2e/yamux.ts";

const registry = new DeviceRegistry();
assert.ok("device" in registry.redeem(registry.openPairing().token, "Other phone"));
const paired = registry.redeem(registry.openPairing().token, "Existing phone");
assert.ok("device" in paired);

const remoteStatic = standaloneTransportKey().publicKey;
const secret = psk(credentialHash(paired.token), keyId(remoteStatic));
const hello = (transport) => {
  const conn = newConn();
  return phoneHello({ remoteStatic, psk: secret, transport }, encodePayload1(conn, "OpenMausBot"), b64u(conn));
};
const direct = hello(TRANSPORT_DIRECT);
const relay = hello(TRANSPORT_RELAY);
console.log(JSON.stringify({
  device: paired.device.id,
  publicKey: b64u(remoteStatic),
  direct: b64u(direct.message1),
  relay: b64u(relay.message1),
}));

const input = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const read = async () => Buffer.from((await input.next()).value, "base64url");
const session = direct.finish(await read());
const accepted = [];
const ended = [];
const responses = new Map();
const mux = new Mux("phone", {
  send: (frame) => console.log(b64u(session.send.seal(encodeFrame(frame)))),
  accepted: (id) => accepted.push(id),
  data: (id, chunk) => responses.set(id, (responses.get(id) ?? "") + Buffer.from(chunk).toString()),
  ended: (id) => ended.push(id),
  reset: (id) => assert.fail(`unexpected stream reset ${id}`),
  writable: () => {},
});
const first = mux.open();
const second = mux.open();
assert.equal(mux.write(first, Buffer.from("GET /one")), 8);
assert.equal(mux.write(second, Buffer.from("GET /two HTTP/1.1\r\n\r\n")), 21);
mux.finish(second);
assert.equal(mux.write(first, Buffer.from(" HTTP/1.1\r\n\r\n")), 13);
mux.finish(first);
for (let i = 0; i < 6; i += 1) {
  mux.receive(decodeFrame(session.receive.open(await read())));
}
assert.deepEqual(accepted, [first, second]);
assert.deepEqual(ended, [second, first]);
assert.equal(responses.get(first), "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\none");
assert.equal(responses.get(second), "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\ntwo");
assert.equal(mux.activeStreams, 0);
await input.return();
