// A hand-off sent from a conversation that works in a project folder. Pinned Node opens the teammate's work thread in that same
// folder (`in_my_folder`, on unless false) and in its own folder when the call says false. Played on pinned Node and on Rust on data
// formats 2 and 3 and compared on the record, every conversation, the tasks (their working folders too, the project folder named
// `<project>`) and the prompts.
import assert from "node:assert/strict";
import { test } from "node:test";
import { ASK, both, send } from "./coordinate-many-rig.mjs";

for (const format of [2, 3]) {
  for (const [name, extra, shared] of [["by default", {}, true], ["with in_my_folder false", { in_my_folder: false }, false]]) {
    test(`a hand-off from a project-folder conversation opens the teammate's thread ${shared ? "in that folder" : "in its own folder"}, ${name}, on format ${format}`, { timeout: 300_000 }, async (t) => {
      const { node } = await both(t, format, `folder-${shared}`, {
        names: ["walk", "cloud"], rows: 2,
        calls: (seeded) => ({ [`).\n\n${ASK}`]: [send("cloud", "Count this week's orders.", extra)(seeded)] }),
        drive: async (s) => {
          const thread = await s.projectThread("walk");
          await s.sendTo("walk", thread, ASK);
        },
      }, { inboxAsSet: true });
      const shown = JSON.stringify(node.seen.tasks.cloud);
      assert.equal(shown.includes('"cwd":"<project>"'), shared, shown);
    });
  }
}
