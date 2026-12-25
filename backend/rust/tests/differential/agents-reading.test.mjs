import assert from "node:assert/strict";
import { test } from "node:test";
import { both, bot } from "./agents-rig.mjs";

const callers = async (rigged, path) => ({
  asker: await rigged.agent(path),
  noToken: await rigged.agent(path, null),
  hooks: await rigged.agent(path, rigged.hooks),
  otherBot: await rigged.agent(`${path}${path.includes("?") ? "&" : "?"}self=${rigged.ids.peer.bot}`),
});

test("GET /api/internal/room-targets on a workspace without rooms answers like pinned Node", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const spec = {
    bots: [
      bot("asker", { section: "Ops", title: "Lead" }),
      bot("peer", { section: "Ops", title: "Analyst" }),
      bot("elsewhere", { section: "Zeta" }),
      bot("archived", { patch: { hidden: true } }),
      bot("late", { section: " ops " }),
    ],
  };
  const { node, rust } = await both(t, spec, (rigged) => callers(rigged, "/api/internal/room-targets"));
  assert.equal(node.asker.status, 200, JSON.stringify(node.asker));
  assert.deepEqual(node.asker.body.rooms, []);
  assert.deepEqual(rust, node);
});

test("room-targets follows the department rule like pinned Node", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const bots = [
    bot("asker", { section: "Ops", patch: { chiefOfStaff: true } }),
    bot("peer", { section: "Ops" }),
    bot("chief", { section: "Zeta", patch: { chiefOfStaff: true } }),
    bot("elsewhere", { section: "Zeta" }),
  ];
  for (const coordination of [{ reach: "closed", enabled: false, mode: "all" }, { reach: "chiefs", enabled: false, mode: "all" }, { coordinator: true, enabled: false, mode: "all" }]) {
    const { node, rust } = await both(t, { bots, coordination }, (rigged) => callers(rigged, "/api/internal/room-targets"));
    assert.equal(node.asker.status, 200, JSON.stringify(node.asker));
    assert.deepEqual(rust, node, JSON.stringify(coordination));
  }
});

test("room-targets with a room is 501 in Rust where Node lists the room", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const spec = { bots: [bot("asker"), bot("peer")], rooms: [{ key: "team", name: "Team", members: ["asker", "peer"] }] };
  const { node, rust } = await both(t, spec, (rigged) => rigged.agent("/api/internal/room-targets"));
  assert.equal(node.status, 200, JSON.stringify(node));
  assert.equal(rust.status, 501, JSON.stringify(rust));
  assert.match(rust.body.error, /roomHandoffProblem/);
});
