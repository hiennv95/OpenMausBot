// A consultation (`consult: true`): a question the teammate answers from what it knows and acts on nothing. Pinned Node records it
// as a hand-off of mode "consult", opens the teammate's work thread without a level of its own, and words the teammate's prompt and the
// asker's resumption for a question. Played on pinned Node and on Rust on data formats 2 and 3 and compared on the record, every
// conversation, the tasks and the prompts.
import assert from "node:assert/strict";
import { test } from "node:test";
import { quiet } from "./coordinate-edge-rig.mjs";
import { ASK, both, send } from "./coordinate-many-rig.mjs";

const AGAIN = "Recount, via cloud.";
const QUESTION = "How many orders came in this week?";

for (const format of [2, 3]) {
  test(`a consultation is recorded as one and worded as a question, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "consult", {
      names: ["walk", "cloud"], rows: 2,
      calls: (seeded) => ({ [`).\n\n${ASK}`]: [send("cloud", QUESTION, { consult: true })(seeded)] }),
      drive: (s) => s.send("walk", ASK),
    }, { inboxAsSet: true });
    assert.ok(node.seen.runtime.assignments.some((row) => row.includes('"mode":"consult"')), "the row says consult");
    assert.ok(node.seen.prompts.some((prompt) => prompt.includes("asks you this question") || prompt.includes("consultation")), "the teammate was asked a question");
  });

  test(`a consultation and then work for the same teammate share its standing thread, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "consult-then-work", {
      names: ["walk", "cloud"], rows: 4,
      calls: (seeded) => ({
        [`).\n\n${ASK}`]: [send("cloud", QUESTION, { consult: true })(seeded)],
        [`).\n\n${AGAIN}`]: [send("cloud", "Now do the recount.")(seeded)],
      }),
      drive: async (s) => {
        await s.send("walk", ASK);
        await quiet(s, 2);
        await s.send("walk", AGAIN);
      },
    }, { inboxAsSet: true });
    const threads = new Set(node.seen.runtime.assignments.map((row) => /"assignee_thread_id":"(<id\d+>)"/u.exec(row)?.[1]).filter(Boolean));
    assert.equal(threads.size, 2, "walk's thread and one work thread of the teammate");
  });
}
