// A hand-off to a bot stored above the Ask level. While milind-soni/OpenMausBot#9726 is open this backend always asks before running
// commands, so it hands no work to a bot whose stored level is higher, whatever Node does: the hand-off is refused in words, no row
// and no work thread are written, the teammate's engine never starts, and no engine process of the place runs with a permission mode
// other than the default one. Rust only: the comparison with Node holds for the Ask level (the other scenes of this folder).
import assert from "node:assert/strict";
import { readFile, readdir } from "node:fs/promises";
import { join } from "node:path";
import { test } from "node:test";
import { scene } from "./coordinate-edge-rig.mjs";
import { ASK, send } from "./coordinate-many-rig.mjs";

const permissionModes = async (root) => {
  const modes = new Set();
  for (const file of (await readdir(root)).filter((one) => one.startsWith("argv-"))) {
    const args = (await readFile(join(root, file), "utf8")).split("\0");
    for (let at = 0; at < args.length; at += 1) if (args[at] === "--permission-mode") modes.add(args[at + 1]);
  }
  return [...modes];
};

for (const format of [2, 3]) {
  for (const level of ["edits", "auto", "full"]) {
    test(`a hand-off to a bot stored at ${level} is refused, or the turn does not start, and runs nothing, on format ${format}`, { timeout: 300_000 }, async (t) => {
      const s = await scene(t, "rust", format, {
        names: ["walk", "cloud"], patches: { cloud: { approvalMode: level } },
        calls: (seeded) => ({ [`).\n\n${ASK}`]: [send("cloud", "Count this week's orders.")(seeded)] }),
      });
      await s.send("walk", ASK);
      const walk = async () => JSON.stringify(await s.messages(s.thread("walk")));
      const words = level === "full" ? "Could not start Claude" : "not ported to the Rust backend: coordinate_bots to a bot that is not at the Ask level";
      await s.until(async () => (await walk()).includes(words));
      const said = await walk();
      assert.equal(s.rows().length, level === "full" ? 0 : 1, "no row but the person's own request was written");
      if (level !== "full") assert.match(said, /issue 9726/u);
      const work = (await s.messages(s.thread("cloud"))).filter((row) => row.roomRequest);
      assert.deepEqual(work, [], "the teammate was written no request");
      assert.deepEqual(await permissionModes(s.place.root), level === "full" ? [] : ["default"], "every engine process asks");
    });
  }
}
