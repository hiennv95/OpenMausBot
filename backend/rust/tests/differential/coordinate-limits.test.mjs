// The limit of hand-offs one request may make since any work last came back (64): the asker's turn makes 65 calls, one teammate
// each, and the teammates hold their answers until all 65 were made (work that comes back renews the limit); the 65th is refused and
// leaves nothing, the 64 before it are recorded and run. Pinned Node and Rust are driven the same way on data formats 2 and 3.
// The depth limit (4) is in coordinate-many.test.mjs. The limits of turns (96 without progress, 300 in all for an outside request)
// and of wakes are compared against Node at small limits in runtime-coordinator.test.mjs. At the server's own limits they are not
// comparable side by side: a call names at most 4 teammates, so 96 turns take 24 calls, and pinned Node starts each teammate while
// the asker's turn still runs and renews the count when that turn ends or any teammate completes, at a moment that varies from
// run to run (a probe started 99 of 100 turns and ended one); Rust starts them after the asker's turn.
import assert from "node:assert/strict";
import { test } from "node:test";
import { HOLD } from "./coordinate-edge-rig.mjs";
import { ASK, both, send } from "./coordinate-many-rig.mjs";

const TEAMMATES = Array.from({ length: 65 }, (_, index) => `t${String(index + 1).padStart(2, "0")}`);
const LIMIT = 64;

for (const format of [2, 3]) {
  test(`the 65th hand-off of a request is refused and leaves nothing, the 64 before it run, on format ${format}`, { timeout: 900_000 }, async (t) => {
    const { node } = await both(t, format, "limit-requests", {
      names: ["walk", ...TEAMMATES], rows: LIMIT + 1,
      calls: (seeded) => ({ "Brief number": [HOLD], [`).\n\n${ASK}`]: TEAMMATES.map((name, index) => send(name, `Brief number ${index + 1}.`)(seeded)) }),
      drive: async (s) => {
        await s.send("walk", ASK);
        await s.until(async () => (await s.messages(s.thread("walk"))).some((row) => row.kind === "digest"), 240_000);
        await s.until(() => s.rows().filter((row) => row.status === "running").length === LIMIT, 240_000);
        await s.place.releaseCalls();
      },
    }, { inboxAsSet: true, rosterGone: true });
    assert.equal(node.s.rows().length, LIMIT + 1, "the refused call wrote no row");
    assert.ok(node.seen.runtime.events["<root0>"].includes("budget requests: 64 since last progress"));
  });
}
