import assert from "node:assert/strict";
import { test } from "node:test";
import { assertNoLeak, callers, fixture, owned, request } from "./d1-rig.mjs";

const skip = process.platform === "win32";
const VALUE = "fake-card-value-0123456789abcdef";

/** Answers that need no card on screen, for every caller. The steps that resume a paused turn are Gaps in Rust. */
test("secret-card routes refuse every caller exactly as pinned Node does before a card is needed", { skip, timeout: 300_000 }, async (t) => {
  const { root, owner, node, rust } = await fixture(t);
  const bots = JSON.parse((await request(rust, "GET", "/api/bots", owned(owner))).text);
  const bot = (Array.isArray(bots) ? bots : bots.bots)[0];
  const base = `/api/bots/${bot.id}/secret-cards/no-such-card`;
  const cases = [
    ["GET", `${base}/saved?threadId=${bot.threadId}`],
    ["GET", `${base}/saved`],
    ["POST", `${base}/save`, JSON.stringify({ threadId: bot.threadId, value: VALUE })],
    ["POST", `${base}/save`, "x".repeat(70_000)],
    ["POST", `${base}/save`, "not json"],
    ["POST", `${base}/use`, JSON.stringify({ threadId: bot.threadId, itemId: "x" })],
    ["POST", `${base}/provide`, JSON.stringify({ version: 1 })],
    ["POST", `${base}/provided`, "null"],
    ["POST", `${base}/provided`, JSON.stringify({ threadId: bot.threadId })],
    ["POST", `${base}/resume`, JSON.stringify({ threadId: bot.threadId })],
    ["POST", `${base}/dismiss`, JSON.stringify({ threadId: bot.threadId })],
    ["POST", `${base}/other`, "{}"],
    ["GET", `${base}/save`],
    ["POST", `/api/bots/no-such-bot/secret-cards/c1/save`, JSON.stringify({ value: VALUE })],
  ];
  for (const [method, path, body] of cases) {
    for (const [who, headers] of callers(owner)) {
      const label = `${method} ${path} as ${who}`;
      const ours = await request(rust, method, path, headers, body);
      const theirs = await request(node, method, path, headers, body);
      assert.deepEqual({ status: ours.status, text: ours.text }, { status: theirs.status, text: theirs.text }, label);
      assertNoLeak(label, ours.text, { root, owner, values: [VALUE] });
    }
  }
});
