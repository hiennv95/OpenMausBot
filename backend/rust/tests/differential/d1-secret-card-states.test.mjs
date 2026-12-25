import assert from "node:assert/strict";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { assertNoLeak, callers, fixture, normalize, owned, request } from "./d1-rig.mjs";

const skip = process.platform === "win32";
const seed = fileURLToPath(new URL("../fixtures/secret-cards.mjs", import.meta.url));
const TYPED = "fake-typed-value-0123456789abcdef";
const TOKEN = "ghp_FAKEfakeFAKEfakeFAKEfakeFAKEfake1234";

/** Cards in every state, written by pinned Node's Store. Requests that leave the card as it was are compared first;
 * requests pinned Node answers by saving a value or resuming a turn are Gaps here and run last, Rust side only. */
test("secret cards in every state are answered as pinned Node answers them", { skip, timeout: 300_000 }, async (t) => {
  const server = await fixture(t, { seed });
  const { root, owner, node, rust, seeded } = server;
  const { asker, peer, thread, roomThread, cards, fakeValue } = seeded;
  const at = (bot, card, action) => `/api/bots/${bot}/secret-cards/${cards[card]}/${action}`;
  const body = (threadId, more = {}) => JSON.stringify({ threadId, ...more });
  const values = [TYPED, TOKEN, fakeValue];

  const same = [
    ["GET", `${at(asker, "open", "saved")}?threadId=${thread}`],
    ["GET", `${at(asker, "file", "saved")}?threadId=${thread}`],
    ["GET", `${at(asker, "resumed", "saved")}?threadId=${thread}`],
    ["GET", `${at(asker, "email", "saved")}?threadId=${thread}`],
    ["GET", `${at(asker, "offBranch", "saved")}?threadId=${thread}`],
    ["POST", at(asker, "offBranch", "save"), body(thread, { value: TYPED })],
    ["POST", at(asker, "named", "save"), body(thread, { value: TYPED })],
    ["POST", at(asker, "saved", "save"), body(thread, { value: TYPED })],
    ["POST", at(asker, "resumed", "save"), body(thread, { value: TYPED })],
    ["POST", at(asker, "dismissed", "save"), body(thread, { value: TYPED })],
    ["POST", at(asker, "superseded", "save"), body(thread, { value: TYPED })],
    ["POST", at(asker, "stopped", "save"), body(thread, { value: TYPED })],
    ["POST", at(asker, "open", "save"), body(thread, { value: "   " })],
    ["POST", at(asker, "open", "save"), body(thread, { value: 5 })],
    ["POST", at(asker, "email", "save"), body(thread, { value: TYPED })],
    ["POST", at(asker, "open", "use"), body(thread, { itemId: "no-such-item" })],
    ["POST", at(asker, "resumed", "use"), body(thread, { itemId: "no-such-item" })],
    ["POST", at(asker, "open", "provided"), body(thread)],
    ["POST", at(asker, "redactedLabel", "provided"), body(thread)],
    ["POST", at(asker, "dismissed", "provided"), body(thread)],
    ["POST", at(asker, "superseded", "provided"), body(thread)],
    ["POST", at(asker, "resumed", "provided"), body(thread)],
    ["POST", at(asker, "open", "resume"), body(thread)],
    ["POST", at(asker, "superseded", "resume"), body(thread)],
    ["POST", at(asker, "resumed", "resume"), body(thread)],
    ["POST", at(asker, "dismissed", "resume"), body(thread)],
    ["POST", at(asker, "resumed", "dismiss"), body(thread)],
    ["POST", at(asker, "dismissed", "dismiss"), body(thread)],
    ["POST", at(asker, "superseded", "dismiss"), body(thread)],
    ["POST", at(peer, "open", "provided"), body(thread)],
    ["POST", at(asker, "open", "provided"), body(roomThread)],
    ["POST", at(asker, "roomByPeer", "provided"), body(roomThread)],
    ["POST", at(asker, "roomByPeer", "save"), body(roomThread, { value: TYPED })],
    ["POST", at(peer, "roomByAsker", "save"), body(roomThread, { value: TYPED })],
    ["POST", at(asker, "roomByAsker", "provided"), body(roomThread)],
    ["GET", `${at(peer, "roomByPeer", "saved")}?threadId=${roomThread}`],
  ];
  for (const [method, path, sent] of same) {
    const label = `${method} ${path} ${sent ?? ""}`;
    const ours = await request(rust, method, path, owned(owner), sent);
    const theirs = await request(node, method, path, owned(owner), sent);
    assertNoLeak(label, ours.text, { root, owner, values });
    assertNoLeak(`Node ${label}`, theirs.text, { root, owner, values: [TYPED, fakeValue] });
    assert.deepEqual(
      { status: ours.status, body: normalize(ours.text) },
      { status: theirs.status, body: normalize(theirs.text) },
      label,
    );
  }

  const gaps = [
    ["POST", at(asker, "open", "save"), body(thread, { value: TYPED })],
    ["POST", at(asker, "email", "save"), body(thread, { value: TYPED, address: "me@example.com" })],
    ["POST", at(asker, "named", "provided"), body(thread)],
    ["POST", at(asker, "saved", "provided"), body(thread)],
    ["POST", at(asker, "saved", "resume"), body(thread)],
    ["POST", at(asker, "dismissedWaiting", "resume"), body(thread)],
    ["POST", at(asker, "open", "dismiss"), body(thread)],
    ["POST", at(peer, "roomByPeer", "save"), body(roomThread, { value: TYPED })],
  ];
  for (const [method, path, sent] of gaps) {
    const ours = await request(rust, method, path, owned(owner), sent);
    assert.equal(ours.status, 501, `${path}: ${ours.text}`);
    assert.match(JSON.parse(ours.text).error, /^This backend does not .* yet$/);
    assertNoLeak(path, ours.text, { root, owner, values });
    const theirs = await request(node, method, path, owned(owner), sent);
    t.diagnostic(`Gap ${method} ${path}: Node ${theirs.status}`);
  }
});

test("a caller who is not the desktop's owner is refused at a secret card as pinned Node refuses", { skip, timeout: 300_000 }, async (t) => {
  const { root, owner, node, rust, seeded } = await fixture(t, { seed });
  const path = `/api/bots/${seeded.asker}/secret-cards/${seeded.cards.open}`;
  for (const [method, action, sent] of [["GET", `saved?threadId=${seeded.thread}`], ["POST", "save", JSON.stringify({ threadId: seeded.thread, value: TYPED })]]) {
    for (const [who, headers] of callers(owner)) {
      const ours = await request(rust, method, `${path}/${action}`, headers, sent);
      const theirs = await request(node, method, `${path}/${action}`, headers, sent);
      assert.deepEqual({ status: ours.status, text: ours.text }, { status: theirs.status, text: theirs.text }, `${method} ${action} as ${who}`);
      assertNoLeak(who, ours.text, { root, owner, values: [TYPED, seeded.fakeValue] });
    }
  }
});
