// A hand-off that carries files: `coordinate_bots` with `files`. The asker's turn sends files from its project folder; the
// teammate gets copies in its own conversation's inbox when its turn starts, told they are data from another bot, and the line
// of the hand-off shows them as chips. Played on pinned Node and on Rust on data formats 2 and 3 and compared on the record,
// every conversation, the prompts, the ledger file (each server opens the other's), the inbox folders and the store, with
// names, bytes and modes. Run through verification/with-upstream.mjs.
import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { ASK, both, send } from "./coordinate-many-rig.mjs";
import { disk, write } from "./coordinate-files-rig.mjs";

for (const format of [2, 3]) {
  for (const [name, files] of [["two files", ["report.txt", "data.csv"]], ["two files of one name and a repeat", ["report.txt", "sub/report.txt", "report.txt", "data.csv"]]]) {
    test(`a hand-off carries ${name} to the teammate's inbox like pinned Node on format ${format}`, { timeout: 300_000 }, async (t) => {
      const { node, rust } = await both(t, format, `files-${files.length}`, {
        names: ["walk", "cloud"], rows: 2,
        calls: (seeded) => ({ [`).\n\n${ASK}`]: [send("cloud", "Count this week's orders.", { files })(seeded)] }),
        drive: async (s) => {
          const thread = await s.projectThread("walk");
          await write(s.place.project);
          await s.sendTo("walk", thread, ASK);
        },
      }, { inboxAsSet: true });
      const [left, right] = [await disk(node.s.place), await disk(rust.s.place)];
      if (process.env.OMB_SCRATCH) await writeFile(join(process.env.OMB_SCRATCH, `files-${files.length}-${format}.json`), JSON.stringify({ node: left, rust: right }, null, 1));
      assert.ok(left.inboxes.length >= 2, JSON.stringify(left));
      assert.deepEqual(right, left);
    });
  }
}
