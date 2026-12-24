// A hand-off to a teammate that takes no new work. Paused by the person, it is refused as it is sent and nothing is written. Held by a
// move to another team, it is recorded, its request is written in the teammate's thread and its turn is refused as it starts.
// Pinned Node and Rust are asked the same on data formats 2 and 3 and must answer in the same words and leave the same record,
// conversations, tasks and prompts. The pause is made through Node's own route and, for Rust (which has no route for it),
// by writing the file that holds it.
import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { request } from "./coordinate-edge-rig.mjs";
import { ASK, both, send } from "./coordinate-many-rig.mjs";

const json = (place) => ({ "content-type": "application/json", ...place.desk });
const ACME = { id: "team-acme", name: "Acme" };

const holds = {
  "paused by the person": { rows: 1, apply: async (s) => {
    const to = s.place.bot("cloud");
    if (s.place.rust) return writeFile(join(s.place.root, "paused-bots.json"), JSON.stringify({ bots: [to] }));
    const paused = await request(s.place.url, "/api/paused", { method: "POST", headers: json(s.place), body: JSON.stringify({ kind: "bot", id: to, paused: true }) });
    assert.equal(paused.status, 200, JSON.stringify(paused.body));
  } },
  "held by a move to another team": { rows: 2, apply: async (s) => {
    const held = await request(s.place.url, `/api/bot-moves/${s.place.bot("cloud")}`, { method: "POST", headers: json(s.place), body: JSON.stringify({ v: 1, state: "moving", team: ACME }) });
    assert.equal(held.status, 200, JSON.stringify(held.body));
  } },
};

for (const format of [2, 3]) {
  for (const [name, { rows, apply }] of Object.entries(holds)) {
    test(`a teammate ${name} does not take the work, in Node's words, on format ${format}`, { timeout: 300_000 }, async (t) => {
      const { node } = await both(t, format, `held-${format}-${name.split(" ")[0]}`, {
        names: ["walk", "cloud"], rows,
        calls: (seeded) => ({ [`).\n\n${ASK}`]: [send("cloud", "Count this week's orders.")(seeded)] }),
        drive: async (s) => {
          await apply(s);
          await s.send("walk", ASK);
        },
      }, { thin: true, wakesMasked: true });
      assert.equal(node.s.rows().length, rows, rows === 1 ? "the refused hand-off wrote no row" : "the held teammate's turn was refused as it started");
    });
  }
}
