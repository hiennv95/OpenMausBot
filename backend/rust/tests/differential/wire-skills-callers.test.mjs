import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { readFile, readdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { SERVERS, callers, fetchBoth, view } from "./cloud-send-callers.mjs";
import { ARRANGE, CARDS, LIBRARY, cardsOf } from "./skills-cards-rig.mjs";

const json = (value) => JSON.stringify(value);

const HOME = mkdtempSync(join(tmpdir(), "omb-skills-callers-home-"));
process.env.OMB_TEST_HOME = HOME;
process.once("exit", () => rmSync(HOME, { recursive: true, force: true }));

const CALLERS = 14;
const BATCHES = 10;
const seeded = (starters) => `${ARRANGE}${CARDS}
  const threadId = store.bot(bots.one).threadId;
  for (let i = 0; i < ${CALLERS}; i++) receipt(bots.one, threadId, "r-" + i);
  const { writeFileSync } = await import("node:fs");
  const { join } = await import("node:path");
  if (${starters}) writeFileSync(join(process.env.OMB_DATA_DIR, "thread-starters.json"), JSON.stringify({ [threadId]: "p_aaaaaaaaaaaaaaaaaaaaaa" }));
  for (const [requestId, extra] of [["outside-1", { outsideWrite: { kind: "file" } }], ["team-1", { teamMemoryRequest: { name: "x" } }]]) {
    store.appendMessage(threadId, { role: "bot", kind: "options", from: from(bots.one), card: { title: requestId, subtitle: "", options: ["Allow", "Deny"], requestId, ...extra } });
  }
  for (let i = 0; i < ${BATCHES}; i++) await batch(bots.one, threadId, ["b" + i + "-one", "b" + i + "-two"]);
`;
const CLOCK = /"(at|updatedAt|createdAt|importedAt|enabledAt|disabledAt|answeredAt)":\s?("[^"]*"|\d+)/g;

const decisions = async (dir) => {
  const rows = [];
  for (const file of (await readdir(join(dir, "decisions")).catch(() => [])).sort()) {
    for (const line of (await readFile(join(dir, "decisions", file), "utf8")).split("\n").filter(Boolean)) rows.push(JSON.parse(line.replace(CLOCK, '"$1":"<x>"')));
  }
  return rows;
};

for (const [server, config] of Object.entries(SERVERS)) for (const starters of [false, true]) {
  test(`undo and answering a skill card, ${server}, ${starters ? "with" : "without"} a recorded starter: every caller is refused or recorded as pinned Node does`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, 2, { names: ["one", "two"], config: (ids) => ({ ...config(ids), ...LIBRARY }), arrange: seeded(starters), rustEnv: { HOME, OMB_CLAUDE_DISPATCH: "1" } });
    const [node, rust] = found.sides;
    const bot = found.live.ids.one;
    const owner = (side, method, path) => found.ask(side, side === node ? 0 : 1, "owner", method, path);
    const { thread, cards } = await cardsOf((side, method, path) => owner(side, method, path), node, bot);
    const receipts = cards.filter((message) => message.card.skillRequest).map((message) => message.card.requestId);
    const batches = cards.filter((message) => message.card.skillBatch).map((message) => message.card.requestId);
    assert.equal(receipts.length, CALLERS);
    assert.equal(batches.length, BATCHES);
    assert.ok(found.who.length <= CALLERS);
    const statuses = [];
    const narrower = [];
    for (const [index, caller] of found.who.entries()) {
      for (const [label, method, path, body] of [
        ["undo", "POST", `/api/threads/${thread}/undo`, json({ requestId: receipts[index] })],
        ["undo of outside write", "POST", `/api/threads/${thread}/undo`, json({ requestId: "outside-1" })],
        ["undo of team memory", "POST", `/api/threads/${thread}/undo`, json({ requestId: "team-1" })],
        ["deny", "POST", `/api/bots/${bot}/respond`, json({ requestId: batches[index % BATCHES], behavior: "deny" })],
      ]) {
        const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
        const [wanted, got] = [view(node, theirs), view(rust, ours)];
        // The respond route of the default Rust backend serves only the owner's own calls: any other caller is refused there,
        // which is never wider than Node, and what it serves must be Node's answer.
        if (label === "deny" && got.status >= 400 && caller !== "owner") narrower.push(index % BATCHES);
        else if (label === "undo of team memory" && got.status === 501) assert.equal(wanted.status, 409, `${server} ${caller} ${label}`);
        else assert.deepEqual(got, wanted, `${server} ${caller} ${label}`);
        statuses.push(`${caller} ${label} ${theirs.status}`);
      }
    }
    assert.ok(statuses.some((line) => line.endsWith(" 200")), statuses.join("\n"));
    const left = new Set(narrower.map((index) => batches[index]));
    const kept = (text) => ![...left].some((id) => text.includes(id));
    const stored = async (side) => (await cardsOf((one, method, path) => owner(one, method, path), side, bot)).cards.map((message) => JSON.stringify(message.card).replace(CLOCK, '"$1":"<x>"')).filter(kept).map((text) => JSON.parse(text));
    assert.deepEqual(await stored(rust), await stored(node), "the cards each caller closed");
    const logged = async (side) => (await decisions(side.dir)).filter((row) => kept(JSON.stringify(row)));
    assert.deepEqual(await logged(rust), await logged(node), "the decision log");
  });
}
