import assert from "node:assert/strict";
import { test } from "node:test";
import { SERVERS } from "./cloud-send-callers.mjs";
import { KIND, OWNER, arrange, body, bytes, rig } from "./move-kind-rig.mjs";

const playbook = { key: "k", name: "N", summary: "s", triggers: ["t"], instructions: "i", extra: { kept: true } };
const fallback = (instanceId, extra = {}) => ({ instanceId, model: "claude-sonnet-5", ...extra });

const GOOD = [
  {},
  { hidden: true, pinned: true, sidebarHidden: true, welcomed: true },
  { hidden: false, pinned: false, sidebarHidden: false, welcomed: false },
  { managedSections: ["  Sales ", "", "Sales", "Ops", " "] },
  { managedSections: [] },
  { projects: [{ id: "p-1", name: "A", emoji: "x", extra: 1 }, { id: "proj-1", name: "Renamed" }] },
  { projects: [] },
  { playbooks: [playbook] },
  { playbooks: [] },
  { installedPackage: { id: "pkg", nested: { a: [1, 2.5, null] } } },
  { assignedSkills: ["not-in-the-library", "x".repeat(64)] },
  { assignedSkills: [] },
  { fallback: [fallback("claude"), fallback("claude", { effort: "high" }), fallback("claude", { variant: "fast" }), fallback("claude", { unknown: 1 })] },
  { fallback: [] },
  { fallback: [fallback("ghost-engine"), fallback("claude")] },
  { assignedSkills: ["constructor", "toString", "__proto__", "hasOwnProperty"] },
  { chiefOfStaff: false },
  { chiefOfStaff: null },
  { hidden: null, pinned: null, sidebarHidden: null, welcomed: null, managedSections: null, projects: null, playbooks: null, installedPackage: null, assignedSkills: null, fallback: null },
  { defaultBot: null },
  { pinned: true, hidden: true, welcomed: true, managedSections: ["Z"], projects: [{ id: "p-2", name: "B" }], playbooks: [playbook], installedPackage: { a: 1 }, assignedSkills: [], fallback: [] },
];

const BAD = [
  null, [], "x", 1, true, { unknown: 1 }, { id: "x" }, { name: "x" }, { soul: "x" }, { tasks: [] }, { movedTo: {} }, { modelSelection: {} }, { toolScope: {} }, { connectorTools: [] },
  { connectorScopes: {} }, { mcpServers: {} }, { approvalMode: "auto" }, { autoApprove: true }, { permissions: {} }, { hidden: "yes" }, { pinned: 1 }, { sidebarHidden: [] }, { welcomed: {} },
  { chiefOfStaff: "yes" }, { managedSections: "x" }, { managedSections: [1] }, { managedSections: ["x".repeat(61)] }, { managedSections: Array(101).fill("a") }, { managedSections: [" ".repeat(70) + "a"] },
  { fallback: "x" }, { fallback: Array(6).fill(fallback("claude")) }, { fallback: [fallback("bad id")] }, { fallback: [fallback("")] }, { fallback: [{ instanceId: "claude" }] },
  { fallback: [{ instanceId: "claude", model: "" }] }, { fallback: [{ instanceId: "claude", model: "m".repeat(501) }] }, { fallback: [fallback("claude", { effort: "huge" })] },
  { fallback: [fallback("claude", { variant: " x" })] }, { fallback: [fallback("claude", { variant: "" })] }, { fallback: [fallback("claude", { effort: "high", variant: "fast" })] },
  { fallback: [fallback("a".repeat(129))] }, { fallback: [fallback("a.b-c")] }, { fallback: [null] },
  { projects: "x" }, { projects: [{ id: "bad id", name: "A" }] }, { projects: [{ id: "a", name: "" }] }, { projects: [{ id: "a", name: "n".repeat(81) }] }, { projects: [{ id: "a", name: "n", emoji: "e".repeat(17) }] },
  { projects: Array(201).fill({ id: "a", name: "n" }) }, { projects: [1] }, { playbooks: "x" }, { playbooks: [{ key: "k" }] }, { playbooks: [{ ...playbook, triggers: Array(51).fill("t") }] },
  { playbooks: [{ ...playbook, instructions: "i".repeat(50_001) }] }, { playbooks: Array(51).fill(playbook) }, { installedPackage: [] }, { installedPackage: "x" },
  { assignedSkills: "x" }, { assignedSkills: [1] }, { assignedSkills: ["x".repeat(65)] }, { assignedSkills: Array(201).fill("a") },
  { defaultBot: "x" }, { defaultBot: { person: "p", other: 1 } }, { defaultBot: { person: "p".repeat(321) } }, { defaultBot: [] },
];

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`a moved bot's own fields, asked as every caller, format ${format}, ${server}`, { timeout: 900_000 }, async (t) => {
    const world = await rig(t, format, config);
    const { found, ids, same } = world;
    await t.test("every kind of caller is answered alike, and only the owner writes", async () => {
      for (const caller of found.who) {
        await same(caller, "PUT", KIND, body(ids.one, { welcomed: false, pinned: false }), "valid");
        await same(caller, "PUT", KIND, body("ghost", { welcomed: false }), "ghost");
        await same(caller, "PUT", KIND, body("ghost", { unknown: 1 }), "ghost with a bad record");
        await same(caller, "PUT", KIND, body(ids.one, { unknown: 1 }), "bad");
      }
    });
    await t.test("a valid record is kept as Node keeps it, and open apps are told as Node tells them", async () => {
      for (const [index, fields] of GOOD.entries()) {
        for (const id of [ids.one, ids.two, ids.three]) await same(OWNER, "PUT", KIND, body(id, fields), `good ${index}`);
      }
    });
    await t.test("a record that is not Node's schema is refused as Node refuses it and writes nothing", async () => {
      const before = bytes(found);
      for (const [index, fields] of BAD.entries()) await same(OWNER, "PUT", KIND, body(ids.one, fields), `bad ${index}`);
      assert.deepEqual(bytes(found).map((text) => JSON.parse(text).length), before.map((text) => JSON.parse(text).length));
    });
    await t.test("the flags of a copy change what is carried", async () => {
      const fields = { chiefOfStaff: false, managedSections: ["Copied"], hidden: true, welcomed: true };
      for (const extra of [{ copy: true }, { copy: false }, { copy: true, first: true }, { copy: true, first: false, owned: true }, { copy: true, bringing: ["a"] }, { sourceDefault: true }, { absent: true }, { computer: "Mac" }]) {
        await same(OWNER, "PUT", KIND, body(ids.two, fields, extra), JSON.stringify(extra));
        await same(OWNER, "PUT", KIND, body(ids.three, { chiefOfStaff: null, managedSections: null }, extra), JSON.stringify(extra));
      }
    });
    await t.test("what the move reads back is what it wrote", async () => {
      for (const id of Object.values(ids)) await same("owner", "GET", `${KIND}?key=bot:${id}`);
    });
  });
}

test("a bot that is coming back keeps its hold and its place", { timeout: 900_000 }, async (t) => {
  const coming = `${arrange}
    store.patchBot(bots.four, { hidden: true, movedTo: { team: { id: "computer-laptop", name: "Laptop" }, state: "moving", back: true, lapseAt: 4102444800000 } });
    store.patchBot(bots.three, { movedTo: { team: { id: "computer-laptop", name: "Laptop" }, state: "moved" } });
  `;
  const world = await rig(t, 3, SERVERS["one owner"], { arrange: coming });
  const { ids, same } = world;
  for (const fields of [{ hidden: true }, { hidden: false, chiefOfStaff: true, managedSections: ["A"], pinned: true }, { pinned: false, hidden: null }, { hidden: true, welcomed: true }, {}]) {
    await same(OWNER, "PUT", KIND, body(ids.four, fields), JSON.stringify(fields));
    if (fields.chiefOfStaff !== true) await same(OWNER, "PUT", KIND, body(ids.three, fields), JSON.stringify(fields));
  }
});
