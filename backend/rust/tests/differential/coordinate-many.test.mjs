// A bot hands work to several teammates, or on down a chain: pinned Node and Rust are driven the same way on data formats 2
// and 3 and compared on the record, every conversation, the tasks and the prompts the engines got. Rust starts a teammate
// once the asker's turn ended; the scenes below do not depend on which of the two comes first.
import assert from "node:assert/strict";
import { test } from "node:test";
import { ASK, both, send } from "./coordinate-many-rig.mjs";

const NAMES = ["walk", "cloud", "stay", "place", "busy", "lapse"];
const counts = (s) => s.rows().map((row) => [row.status, row.outcome]);

for (const format of [2, 3]) {
  test(`one call to two teammates runs both and wakes the asker once they answered, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "fan-out", {
      names: ["walk", "cloud", "stay"], rows: 3,
      calls: (seeded) => ({ [`).\n\n${ASK}`]: [send(["cloud", "stay"], "Count this week's orders.")(seeded)] }),
      drive: async (s) => { await s.send("walk", ASK); },
    }, { inboxAsSet: true });
    assert.deepEqual(counts(node.s), [["completed", "done"], ["completed", "done"], ["completed", "done"]]);
    assert.ok(node.seen.runtime.assignments.filter((row) => row.includes("fanOut")).length === 2, "both rows carry the call's fan-out id");
  });

  test(`two calls in one turn, each to a teammate, run both and wake the asker, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "two-calls", {
      names: ["walk", "cloud", "stay"], rows: 3,
      calls: (seeded) => ({ [`).\n\n${ASK}`]: [send("cloud", "Count this week's orders.")(seeded), send("stay", "Count the invoices.")(seeded)] }),
      drive: async (s) => { await s.send("walk", ASK); },
    }, { inboxAsSet: true });
    assert.deepEqual(counts(node.s), [["completed", "done"], ["completed", "done"], ["completed", "done"]]);
    assert.ok(!node.seen.runtime.assignments.some((row) => row.includes("fanOut")), "two calls are not one fan-out");
  });

  test(`a teammate that hands on to a third is woken with its answer, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "hand-on", {
      names: ["walk", "cloud", "stay"], rows: 3,
      calls: (seeded) => ({ "Level 1 work.": [send("stay", "Level 2 work.")(seeded)], [`).\n\n${ASK}`]: [send("cloud", "Level 1 work.")(seeded)] }),
      drive: async (s) => { await s.send("walk", ASK); },
    });
    assert.deepEqual(counts(node.s), [["completed", "done"], ["completed", "done"], ["completed", "done"]]);
  });

  test(`a chain of six bots stops at the depth limit of 4 in Node's words, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "chain-six", {
      names: NAMES, rows: 5,
      calls: (seeded) => ({
        "Level 4 work.": [send("lapse", "Level 5 work.")(seeded)], "Level 3 work.": [send("busy", "Level 4 work.")(seeded)],
        "Level 2 work.": [send("place", "Level 3 work.")(seeded)], "Level 1 work.": [send("stay", "Level 2 work.")(seeded)],
        [`).\n\n${ASK}`]: [send("cloud", "Level 1 work.")(seeded)],
      }),
      drive: async (s) => { await s.send("walk", ASK); },
    });
    assert.equal(node.s.rows().length, 5, "the sixth bot was never asked");
    assert.ok(node.seen.messages["thread:walk"], "the asker's conversation is compared");
  });
}
