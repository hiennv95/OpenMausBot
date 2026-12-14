import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DeviceRegistry } from "../../../../companion/src/devices.ts";

const file = join(process.env.OMB_COMPANION_DIR, "devices.json");
const fixedTime = 1_750_000_000_000;
Date.now = () => fixedTime;
const registry = new DeviceRegistry();

if (process.argv[2] === "seed-unicode") {
  const paired = registry.redeem(registry.openPairing().token, "a".repeat(59) + "😀");
  assert.ok("device" in paired);
  assert.equal(paired.device.name.charCodeAt(59), 0xd83d);
  console.log(JSON.stringify({ id: paired.device.id, token: paired.token }));
} else if (process.argv[2] === "verify-unicode") {
  let input = "";
  for await (const chunk of process.stdin) input += chunk;
  const { token } = JSON.parse(input);
  const device = registry.authenticate(token);
  assert.equal(device.name, "a".repeat(59) + "\ud83d");
  assert.equal(device.browserControlAccess, true);
} else if (process.argv[2] === "pairing-transitions") {
  const events = [];
  const requestId = "retry-request-0001";
  const wrong = () => registry.redeem("not-a-credential", "Wrong").code;
  const original = registry.openPairing();
  events.push(wrong());
  const renewed = registry.renewPairing();
  const paired = registry.redeem(original.token, "a".repeat(59) + "😀", requestId);
  events.push(registry.redeem(original.token, "Ignored", requestId).token === paired.token);
  events.push(registry.redeem(renewed.token, "Wrong", requestId).code);
  Date.now = () => original.expiresAt;
  events.push(registry.redeem(original.token, "Ignored", requestId).code);
  const previous = registry.openPairing();
  events.push(wrong());
  const newest = registry.renewPairing();
  events.push(registry.closePairing(previous.token), registry.closePairing(previous.token));
  events.push(registry.pairing().token === newest.token);
  events.push(...Array.from({ length: 6 }, wrong));
  registry.openPairing();
  events.push(wrong());
  registry.renewPairing();
  events.push(...Array.from({ length: 5 }, wrong));
  for (let k = 1; k < 20; k++) {
    const added = registry.redeem(registry.openPairing().token, "Phone");
    assert.ok("device" in added);
  }
  const atCapacity = registry.openPairing();
  events.push(registry.redeem(atCapacity.token, "Another").code);
  events.push(wrong());
  const replacement = registry.redeem(atCapacity.token, "Replacement", undefined, paired.token);
  events.push("device" in replacement, registry.list().length);
  console.log(JSON.stringify({ events, name: paired.device.name }));
} else if (process.argv[2] === "verify-rust-pairing") {
  let input = "";
  for await (const chunk of process.stdin) input += chunk;
  const { retired, receipt } = JSON.parse(input);
  assert.equal(registry.authenticate(retired), null);
  const registered = registry.authenticate(receipt.token);
  assert.equal(registered.id, receipt.device.id);
  assert.equal(registered.name, "a".repeat(59) + "\ud83d");
  assert.equal(registered.routes, "local");
  assert.equal(registered.cloudDesktopAccess, false);
  assert.equal(registered.browserControlAccess, false);
  assert.equal(registered.e2eAt, undefined);
  assert.equal(registry.list().length, 3);
} else if (process.argv[2] === "seed") {
  const pair = (name) => {
    const paired = registry.redeem(registry.openPairing().token, name);
    assert.ok("device" in paired);
    return { id: paired.device.id, token: paired.token };
  };
  const retained = pair("  Existing\u0000phone  ");
  const revoked = pair("Retiring phone");
  const legacy = pair("Legacy phone");
  assert.equal(registry.setCloudDesktopAccess(retained.id, true), true);
  assert.equal(registry.setBrowserControlAccess(retained.id, true), true);
  registry.markE2E(retained.id);
  const state = JSON.parse(readFileSync(file, "utf8"));
  const row = state.devices.find((device) => device.id === legacy.id);
  delete row.name;
  delete row.lastSeenAt;
  delete row.cloudDesktopAccess;
  row.browserControlAccess = "true";
  state.devices.push({ name: "No ID", tokenHash: "0".repeat(64) });
  writeFileSync(file, JSON.stringify(state));
  const reloaded = new DeviceRegistry();
  console.log(JSON.stringify({
    retained, revoked, legacy, publicDevices: reloaded.list(),
  }));
} else {
  let input = "";
  for await (const chunk of process.stdin) input += chunk;
  const { retained, revoked, legacy } = JSON.parse(input);
  assert.equal(registry.devicesUnreadable(), false);
  const active = registry.authenticate(retained.token);
  assert.equal(active.id, retained.id);
  assert.equal(active.routes, "local");
  assert.equal(active.cloudDesktopAccess, false);
  assert.equal(active.browserControlAccess, true);
  assert.equal(active.e2eAt, fixedTime);
  assert.equal(registry.authenticate(revoked.token), null);
  assert.equal(registry.authenticate(legacy.token).e2eAt, fixedTime + 1000);
  assert.ok(registry.list().every((device) => !("tokenHash" in device)));
  assert.equal(registry.revoke(legacy.id), true);
}
