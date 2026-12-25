import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { existsSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DATA_DIR } from "../../../../server/config.ts";
import { stampDataFormat } from "../../../../server/data-format.ts";
import { acquireDataDirLease } from "../../../../server/data-dir-lease.ts";
import { closeMessageDb } from "../../../../server/message-db.ts";
import { REGISTRY_DB_FILES } from "../../../../server/registry-db.ts";
import { closeThreadRows } from "../../../../server/registry-dual.ts";
import { flushLaterSaves } from "../../../../server/save-batch.ts";
import { Store } from "../../../../server/store.ts";
import { handFlip } from "../../../../server/testing/flipped-folder.ts";
import { VaultStore } from "../../../../server/vault-store.ts";
import { CUSTOM_SECRET_TARGET } from "../../../../packages/phone-protocol/src/credential-request.ts";

// Secret cards in every state pinned Node's routes read, written by pinned Node's own Store, and fake saved secrets.
// Prints the ids as JSON. Every value is fake.
const [directory] = process.argv.slice(2);
assert.equal(realpathSync(DATA_DIR), realpathSync(directory));
assert.equal(process.env.HOME, directory);
const FAKE_VALUE = "fake-saved-value-0123456789abcdef";
const lease = acquireDataDirLease(DATA_DIR);
const ids = { cards: {} };
try {
  const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
  const asker = store.createBot({ name: "Card Asker" }, { seedMessages: false });
  const peer = store.createBot({ name: "Card Peer" }, { seedMessages: false });
  assert.ok(asker && peer);
  store.patchBot(asker.id, { defaultBot: {} });
  const room = store.createGroup("Card room", [asker.id, peer.id]);
  Object.assign(ids, { asker: asker.id, peer: peer.id, thread: asker.threadId, room: room.id, roomThread: room.threadId });

  const custom = (label, extra = {}) => ({
    target: CUSTOM_SECRET_TARGET, label, description: `${label} for the fixture.`, reason: "For the fixture.",
    placeholder: "", helpUrl: "", delivery: "ref", requestKey: randomUUID(), ...extra,
  });
  const card = (key, thread, secret, extra = {}) => {
    const message = store.appendMessage(thread, { role: "bot", kind: "secret", text: `Enter ${secret.label} on your computer.`, secret, ...extra });
    ids.cards[key] = message.id;
    return message;
  };
  store.appendMessage(asker.threadId, { role: "user", kind: "text", text: "Please use the Stripe account." });
  const fork = store.appendMessage(asker.threadId, { role: "bot", kind: "text", text: "Asking for keys." });
  card("offBranch", asker.threadId, custom("Off branch key"), { parentId: fork.id });
  store.appendMessage(asker.threadId, { role: "bot", kind: "text", text: "Back on the main branch.", parentId: fork.id });
  card("open", asker.threadId, custom("Stripe secret key"));
  card("file", asker.threadId, custom("Stripe file key", { delivery: "file" }));
  card("saved", asker.threadId, custom("Saved key", { savedAt: 1, provided: true }));
  card("resumed", asker.threadId, custom("Resumed key", { savedAt: 1, provided: true, resumed: true }));
  card("dismissed", asker.threadId, custom("Dismissed key", { dismissed: true, resumed: true }));
  card("dismissedWaiting", asker.threadId, custom("Dismissed waiting key", { dismissed: true }));
  card("superseded", asker.threadId, custom("Old key", { superseded: true }));
  card("stopped", asker.threadId, custom("Stopped key", { stopped: true }));
  card("named", asker.threadId, { target: "xaiApiKey", label: "xAI API key", description: "", placeholder: "", helpUrl: "", requestKey: randomUUID() });
  card("email", asker.threadId, custom("Mailbox", { delivery: "email" }));
  card("redactedLabel", asker.threadId, custom("token=ghp_FAKEfakeFAKEfakeFAKEfakeFAKEfake1234"));
  store.appendMessage(asker.threadId, { role: "bot", kind: "text", text: "Waiting." });
  const from = (bot) => ({ from: { botId: bot.id, name: bot.name, color: bot.color } });
  card("roomByPeer", room.threadId, custom("Room key"), from(peer));
  card("roomByAsker", room.threadId, custom("Room asker key"), from(asker));

  const vault = new VaultStore({ dataDir: directory });
  for (const [name, bots, refOnly] of [
    ["STRIPE_LIVE_KEY", "all", false],
    ["Stripe secret key", [asker.id], false],
    ["Stripe ref", [peer.id], true],
    ["Other token", "all", false],
  ]) {
    vault.saveSecret({ name, value: FAKE_VALUE, source: "settings", bots, refOnly });
  }
  ids.fakeValue = FAKE_VALUE;

  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  for (const name of REGISTRY_DB_FILES) rmSync(join(directory, name), { force: true });
  if (!existsSync(join(directory, "groups.json"))) writeFileSync(join(directory, "groups.json"), "[]");
  handFlip(directory, {});
  stampDataFormat(directory, "fixture", { reads: 3, writes: 3 });
} finally {
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  lease.release();
}
console.log(JSON.stringify(ids));
