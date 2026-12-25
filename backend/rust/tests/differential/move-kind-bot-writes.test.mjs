import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { SERVERS, fetchBoth, view } from "./cloud-send-callers.mjs";
import { KIND, OWNER, body, bytes, rig, stored } from "./move-kind-rig.mjs";

const REFUSED = [
  ["a copy that may crown", (ids) => body(ids.two, { defaultBot: {}, chiefOfStaff: true }, { copy: true, first: true })],
];
const HANDED = [
  ["a Chief", (ids) => body(ids.two, { chiefOfStaff: true, managedSections: ["Sales"] })],
  ["a MausBot", (ids) => body(ids.two, { defaultBot: {} }, { computer: "Mac" })],
  ["a MausBot with a person", (ids) => body(ids.three, { defaultBot: { person: "p@example.test" } }, { sourceDefault: true })],
  ["a copy that keeps this place's MausBot", (ids) => body(ids.four, { defaultBot: {}, chiefOfStaff: true }, { copy: true, computer: "Mac" })],
];

for (const format of [2, 3]) {
  test(`what Rust refuses whole writes nothing and tells nobody, format ${format}`, { timeout: 900_000 }, async (t) => {
    const world = await rig(t, format, SERVERS["one owner"]);
    for (const [label, make] of REFUSED) await world.refused(OWNER, make(world.ids), label);
  });

  test(`the Chief and the MausBot change hands as Node hands them, format ${format}`, { timeout: 900_000 }, async (t) => {
    const world = await rig(t, format, SERVERS["one owner"]);
    for (const [label, make] of HANDED) {
      const [theirs, ours] = await fetchBoth(world.found, OWNER, "PUT", KIND, JSON.stringify(make(world.ids)));
      assert.deepEqual(view(world.found.sides[1], ours), view(world.found.sides[0], theirs), label);
      for (const id of Object.values(world.ids)) {
        const [node, rust] = stored(world.found, id);
        assert.deepEqual(rust, node, `${label}: ${id}`);
      }
    }
  });

  test(`a frozen folder answers a bot's fields as Node does, format ${format}`, { timeout: 900_000 }, async (t) => {
    const world = await rig(t, format, SERVERS["one owner"], { files: () => ({ "moved.json": { v: 1, at: 1 } }) });
    for (const fields of [{ pinned: true }, { unknown: 1 }]) {
      const [theirs, ours] = await fetchBoth(world.found, OWNER, "PUT", KIND, JSON.stringify(body(world.ids.two, fields)));
      assert.deepEqual(view(world.found.sides[1], ours), view(world.found.sides[0], theirs), JSON.stringify(fields));
    }
    assert.equal(existsSync(join(world.found.sides[1].dir, "moved-from.json")), false);
  });

  test(`a kill -9 leaves a folder both servers open, and a repeat changes nothing, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const world = await rig(t, format, SERVERS["one owner"]);
    const { found } = world;
    const all = { hidden: true, pinned: true, sidebarHidden: true, welcomed: true, managedSections: ["K"], projects: [{ id: "k", name: "K" }], playbooks: [], installedPackage: { a: 1 }, assignedSkills: [], fallback: [] };
    const asked = found.ask(found.sides[1], 1, OWNER, "PUT", KIND, JSON.stringify(body(world.ids.two, all))).catch(() => null);
    const exited = new Promise((resolve) => found.live.live.rust.child.once("exit", resolve));
    found.live.live.rust.child.kill("SIGKILL");
    await Promise.all([asked, exited]);
    const parsed = JSON.parse(readFileSync(join(found.sides[1].dir, "bots.json"), "utf8"));
    const bot = parsed.find((entry) => entry.id === world.ids.two);
    assert.ok(bot.welcomed === true ? bot.pinned === true && bot.sidebarHidden === true && bot.managedSections?.[0] === "K" : bot.managedSections?.[0] !== "K", "whole or not at all");
    found.live.live.rust = await found.live.startRust(found.sides[1].dir);
    await found.live.watch();
    const again = await found.ask(found.live.live.rust, 1, OWNER, "PUT", KIND, JSON.stringify(body(world.ids.two, all)));
    assert.equal(again.status, 200);
    await found.live.cross();
    assert.ok(bytes(found)[1].length > 0);
  });
}
