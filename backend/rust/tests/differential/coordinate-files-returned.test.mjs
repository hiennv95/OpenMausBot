// Files a teammate attaches to its chat while it works on a hand-off go back with its result: chips on the result line, copies in
// the asker's inbox, told once to the turn the result resumes. A result that is withheld takes nothing back. Played on pinned Node
// and on Rust on data formats 2 and 3, compared like coordinate-files.test.mjs. Run through verification/with-upstream.mjs.
import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { BRIEF, HOLD, play, request, workThread } from "./coordinate-edge-rig.mjs";
import { ASK, both, send } from "./coordinate-many-rig.mjs";
import { disk, write } from "./coordinate-files-rig.mjs";

const attach = (input) => ({ name: "attach_file", server: "agents", input });

for (const format of [2, 3]) {
  test(`files a teammate attaches go back with its result like pinned Node on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node, rust } = await both(t, format, "files-returned", {
      names: ["walk", "cloud"], rows: 2,
      calls: (seeded) => ({
        [BRIEF]: [attach({ path: "report.txt" }), attach({ path: "data.csv", name: "Table.csv" }), attach({ path: "report.txt" })],
        [`).\n\n${ASK}`]: [send("cloud", BRIEF)(seeded)],
      }),
      drive: async (s) => {
        const thread = await s.projectThread("walk");
        await write(s.place.project);
        await s.sendTo("walk", thread, ASK);
      },
    }, { inboxAsSet: true });
    const [left, right] = [await disk(node.s.place), await disk(rust.s.place)];
    if (process.env.OMB_SCRATCH) await writeFile(join(process.env.OMB_SCRATCH, `files-returned-${format}.json`), JSON.stringify({ node: left, rust: right }, null, 1));
    assert.ok(left.ledger.batches.some((batch) => batch.way === "returned"), JSON.stringify(left.ledger));
    assert.deepEqual(right, left);
  });
}

for (const format of [2, 3]) {
  test(`a result withheld because its asker was deleted takes the teammate's files nowhere like pinned Node on format ${format}`, { timeout: 300_000 }, async (t) => {
    const spec = {
      names: ["walk", "cloud"], rows: 2,
      calls: (seeded) => ({
        [BRIEF]: [attach({ path: "report.txt" }), HOLD],
        [`).\n\n${ASK}`]: [send("cloud", BRIEF)(seeded)],
      }),
      drive: async (s) => {
        const thread = await s.projectThread("walk");
        await write(s.place.project);
        await s.sendTo("walk", thread, ASK);
        await s.until(async () => {
          const work = await workThread(s);
          return Boolean(work) && (await s.messages(work)).some((row) => row.attachments?.length && row.sentInTurn);
        });
        const removed = await request(s.place.url, `/api/bots/${s.place.bot("walk")}`, { method: "DELETE", headers: { "content-type": "application/json", ...s.place.desk } });
        assert.equal(removed.status, 200, JSON.stringify(removed.body));
        await s.place.releaseCalls();
      },
    };
    const [node, rust] = [await play(t, "node", format, spec), await play(t, "rust", format, spec)];
    const [left, right] = [await disk(node.s.place), await disk(rust.s.place)];
    assert.deepEqual(right, left);
    assert.ok(left.ledger.batches.some((batch) => batch.way === "returned"), JSON.stringify(left.ledger));
    assert.equal(left.inboxes.filter((line) => line.includes("-returned")).length, 0, "a withheld result placed nothing");
  });
}
