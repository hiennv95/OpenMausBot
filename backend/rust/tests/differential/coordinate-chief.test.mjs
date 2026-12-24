// A Chief of Staff in a hand-off, as the bot that asks and as the teammate that is asked, at the Ask level. Pinned Node records the
// asker's `chief` flag, words the teammate's and the asker's prompts for it, and leaves the work thread the same as for any bot.
// Played on pinned Node and on Rust on data formats 2 and 3 and compared on the record, every conversation, the tasks and the prompts.
import assert from "node:assert/strict";
import { test } from "node:test";
import { ASK, both, send } from "./coordinate-many-rig.mjs";

const patches = { boss: { chiefOfStaff: true } };

for (const format of [2, 3]) {
  test(`a plain bot hands work to a Chief of Staff, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "chief-teammate", {
      names: ["walk", "boss"], rows: 2, patches,
      calls: (seeded) => ({ [`).\n\n${ASK}`]: [send("boss", "Count this week's orders.")(seeded)] }),
      drive: (s) => s.send("walk", ASK),
    }, { inboxAsSet: true });
    assert.equal(node.seen.runtime.assignments.length, 2);
  });

  test(`a Chief of Staff hands work to a plain bot, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "chief-asker", {
      names: ["boss", "cloud"], rows: 2, patches,
      calls: (seeded) => ({ [`).\n\n${ASK}`]: [send("cloud", "Count this week's orders.")(seeded)] }),
      drive: (s) => s.send("boss", ASK),
    }, { inboxAsSet: true });
    assert.ok(node.seen.runtime.assignments.some((row) => row.includes('"chief":true')), "the root says a Chief asked");
  });
}
