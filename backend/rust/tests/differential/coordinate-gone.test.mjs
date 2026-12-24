// A hand-off whose teammate or asker has been deleted: pinned Node and Rust are asked the same
// thing on formats 2 and 3 and must answer in the same words, leave the same record, conversations and tasks, and start no turn.
import assert from "node:assert/strict";
import { copyFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { ASK, BRIEF, engineOf, play, request } from "./coordinate-edge-rig.mjs";
import { TIME, UUID, toolAnswer } from "./coordinate-rig.mjs";

const json = (place) => ({ "content-type": "application/json", ...place.desk });
const remove = async (s, name) => assert.equal((await request(s.place.url, `/api/bots/${s.place.bot(name)}`, { method: "DELETE", headers: json(s.place) })).status, 200);
/** The engine's tool config, copied before the bot that owns it goes away and takes its temporary folder along. */
async function keep(s, args) {
  const at = args.indexOf("--mcp-config") + 1;
  const copy = join(s.place.root, "kept-mcp.json");
  await copyFile(args[at], copy);
  return args.with(at, copy);
}

const cases = {
  "the teammate was deleted": { before: (s) => remove(s, "cloud") },
  "the asker was deleted while its turn runs": { before: (s) => remove(s, "walk") },
};

for (const format of [2, 3]) {
  for (const [name, spec] of Object.entries(cases)) {
    test(`${name}: the hand-off is answered in Node's words and leaves what Node leaves, on format ${format}`, { timeout: 300_000 }, async (t) => {
      const answers = {};
      const sides = {};
      for (const kind of ["node", "rust"]) {
        sides[kind] = await play(t, kind, format, {
          names: ["walk", "cloud"], startHold: "turns", rows: 1,
          drive: async (s) => {
            await s.send("walk", ASK);
            const asking = await keep(s, await engineOf(s.place, s.place.bot("walk")));
            await spec.before(s);
            const answer = await toolAnswer(asking, "coordinate_bots", { bot_ids: [s.place.bot("cloud")], message: BRIEF });
            await s.place.letStart();
            const names = new Map([[s.place.bot("walk"), "bot:walk"], [s.place.bot("cloud"), "bot:cloud"]]);
            answers[kind] = JSON.parse(JSON.stringify(answer).replace(UUID, (id) => names.get(id) ?? "<id>").replace(TIME, "<time>"));
          },
        });
      }
      assert.deepEqual(answers.rust, answers.node);
      assert.deepEqual(sides.rust.seen.runtime, sides.node.seen.runtime);
      assert.deepEqual(sides.rust.seen.messages, sides.node.seen.messages);
      assert.deepEqual(sides.rust.seen.tasks, sides.node.seen.tasks);
    });
  }
}
