// A teammate that hands on to a third and is woken with its answer: every row ends done and no conversation reports a
// failure. Rust only. The same scenes against pinned Node still differ, and README.md of 2026-12-24-handoff-edges lists how.
import assert from "node:assert/strict";
import { test } from "node:test";
import { ASK, scene, workThread } from "./coordinate-edge-rig.mjs";

const send = (to, message) => (seeded) => ({ name: "coordinate_bots", server: "agents", input: { bot_ids: [seeded.bots[to]], message } });
const ENDED = ["completed", "failed", "cancelled"];

for (const format of [2, 3]) {
  test(`a teammate that hands on and is woken with its teammate's answer ends done, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const s = await scene(t, "rust", format, {
      names: ["walk", "cloud", "stay"],
      calls: (seeded) => ({ [`).\n\n${ASK}`]: [send("cloud", "Level 1 work.")(seeded)], "Level 1 work.": [send("stay", "Level 2 work.")(seeded)] }),
    });
    await s.send("walk", ASK);
    await s.until(() => s.rows().length === 3 && s.rows().every((row) => ENDED.includes(row.status)));
    assert.deepEqual(s.rows().map((row) => [row.status, row.outcome, row.detail]), [["completed", "done", null], ["completed", "done", null], ["completed", "done", null]]);
    await s.until(async () => (await s.messages(s.thread("walk"))).some((row) => row.kind === "digest" && row.text?.includes("Counted 42 orders.")));
    for (const thread of [s.thread("walk"), await workThread(s, "cloud"), await workThread(s, "stay")]) {
      assert.ok(thread);
      const lines = (await s.messages(thread)).filter((row) => row.kind === "activity").map((row) => row.tool.name);
      assert.deepEqual(lines.filter((line) => line.startsWith("error:")), []);
    }
    assert.equal(Buffer.concat(s.place.rust.err).toString(), "");
  });
}
