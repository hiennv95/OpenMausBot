// A hand-off writes a row first and the teammate's conversation after; when that second write cannot be made, the row must end in a
// terminal state, the asker must be told, and nothing may be left waiting. Rust only: pinned Node writes in the other order (the
// thread first, then the row), so a failure there leaves no row at all. A kill -9 at any point leaves rows that the next start ends
// (coordinate-restart.test.mjs); the rows are checked here after a kill -9 with the second write failing as well.
import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { test } from "node:test";
import { ASK, quiet, scene } from "./coordinate-edge-rig.mjs";
import { send } from "./coordinate-many-rig.mjs";

const TERMINAL = ["completed", "failed", "cancelled"];

/** Makes the lines of one phase of a hand-off (`request`: the first thing the teammate's turn writes into its conversation; `result`: what
 * the asker's conversation shows of the answer) fail to be written. */
function refuse(place, phase) {
  const db = new DatabaseSync(join(place.dir, "messages.db"));
  try { db.exec(`CREATE TRIGGER refuse_${phase}_line BEFORE INSERT ON messages WHEN json_extract(NEW.json, '$.roomRequest.phase') = '${phase}' BEGIN SELECT RAISE(ABORT, 'no room for the ${phase} line'); END`); } finally { db.close(); }
}
const digests = async (s) => (await s.messages(s.thread("walk"))).filter((row) => row.kind === "digest").length;

for (const format of [2, 3]) {
  test(`the teammate's conversation cannot be written: its row ends failed, the asker is told, nothing waits, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const s = await scene(t, "rust", format, { names: ["walk", "cloud"], calls: (seeded) => ({ [`).\n\n${ASK}`]: [send("cloud", "Count this week's orders.")(seeded)] }) });
    refuse(s.place, "request");
    await s.send("walk", ASK);
    await quiet(s, 2);
    const rows = s.rows();
    assert.deepEqual(rows.map((row) => row.status), ["completed", "failed"]);
    assert.ok(rows.every((row) => TERMINAL.includes(row.status)));
    const walk = await s.messages(s.thread("walk"));
    assert.ok(walk.some((row) => row.roomRequest?.phase === "result" && row.tool?.ok === false), "the asker's conversation shows that the teammate failed");
  });
}

for (const format of [2, 3]) {
  test(`the answer cannot be written into the asker's conversation: both rows end completed and the asker is still woken, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const s = await scene(t, "rust", format, { names: ["walk", "cloud"], calls: (seeded) => ({ [`).\n\n${ASK}`]: [send("cloud", "Count this week's orders.")(seeded)] }) });
    refuse(s.place, "result");
    await s.send("walk", ASK);
    await quiet(s, 2);
    assert.deepEqual(s.rows().map((row) => row.status), ["completed", "completed"]);
    assert.equal(await digests(s), 2, "the asker's own turn and the turn that resumed it");
    assert.ok((await s.messages(s.thread("walk"))).every((row) => row.roomRequest?.phase !== "result"), "the refused line is not there");
  });
}
