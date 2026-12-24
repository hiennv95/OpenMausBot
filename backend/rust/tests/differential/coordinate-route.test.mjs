import assert from "node:assert/strict";
import { test } from "node:test";
import { both, bot, ownerHeader } from "./agents-rig.mjs";

const PATH = "/api/internal/coordinate-bots";
const work = (rigged, extra = {}) => ({ botIds: [rigged.ids.peer.bot], message: "Count this week's orders.", ...extra });
const post = (rigged, body, token, path = PATH) => rigged.agent(path, token, "POST", body);

const roster = {
  bots: [
    bot("asker", { section: "Ops" }),
    bot("peer", { section: "Ops", name: "Peer Review" }),
    bot("twinA", { section: "Ops", name: "Twin" }),
    bot("twinB", { section: "Ops", name: "Twin" }),
    bot("archived", { section: "Ops", patch: { hidden: true } }),
    bot("far", { section: "Zeta", name: "Far Away" }),
  ],
  rooms: [{ key: "team", name: "Pricing room", members: ["asker", "peer"] }],
};

test("POST /api/internal/coordinate-bots refuses a wrong caller or a wrong body like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const { node, rust } = await both(t, roster, async (rigged) => {
    const out = {
      noToken: await post(rigged, work(rigged), null),
      forged: await post(rigged, work(rigged), `Bearer ${"ab".repeat(32)}`),
      hooksToken: await post(rigged, work(rigged), rigged.hooks),
      ownerHeaderOnly: await fetch(rigged.server.url + PATH, {
        method: "POST", headers: { [ownerHeader]: rigged.server.owner, "content-type": "application/json" }, body: JSON.stringify(work(rigged)),
      }).then(async (response) => rigged.named({ status: response.status, body: await response.json().catch(() => null) })),
      ownerAsBearer: await post(rigged, work(rigged), `Bearer ${rigged.server.owner}`),
      botIdOther: await post(rigged, work(rigged, { botId: rigged.ids.peer.bot })),
      fromBotIdOther: await post(rigged, work(rigged, { fromBotId: rigged.ids.peer.bot })),
      fromThreadOther: await post(rigged, work(rigged, { fromThreadId: rigged.ids.peer.thread })),
      queryOther: await post(rigged, work(rigged), undefined, `${PATH}?self=${rigged.ids.peer.bot}`),
      bodies: [],
    };
    for (const body of [{}, [], "not json", "null", { botIds: [], message: "x" }, { botIds: ["a"], message: "" }, { botIds: [rigged.ids.peer.bot], message: "x".repeat(12_001) }, work(rigged, { reply: "later" }), work(rigged, { thread: "" })]) {
      out.bodies.push(await post(rigged, body));
    }
    return out;
  });
  assert.equal(node.noToken.status, 401, JSON.stringify(node.noToken));
  assert.equal(node.hooksToken.status, 403, JSON.stringify(node.hooksToken));
  assert.equal(node.fromThreadOther.status, 403, JSON.stringify(node.fromThreadOther));
  assert.deepEqual(rust, node);
});

test("a turn that has ended, or another turn's token, cannot hand work on, like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const { node, rust } = await both(t, roster, async (rigged) => {
    const own = rigged.token;
    const other = await rigged.turn("peer");
    const out = { otherNamesAsker: await post(rigged, work(rigged, { botId: rigged.ids.asker.bot }), other), otherOwn: await post(rigged, { botIds: ["nobody"], message: "x" }, other) };
    await rigged.end();
    out.ended = await post(rigged, work(rigged), own);
    return out;
  });
  assert.equal(node.otherNamesAsker.status, 403, JSON.stringify(node.otherNamesAsker));
  assert.equal(node.ended.status, 401, JSON.stringify(node.ended));
  assert.deepEqual(rust, node);
});

test("the teammates a call names are resolved, reached and refused in words like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const { node, rust } = await both(t, roster, async (rigged) => {
    const asker = rigged.ids.asker.bot, peer = rigged.ids.peer.bot, twin = rigged.ids.twinA.bot;
    const cases = {
      unknownId: { botIds: ["no-such-bot"], message: "x" },
      archived: { botIds: [rigged.ids.archived.bot], message: "x" },
      self: { botIds: [asker], message: "x" },
      selfByName: { botIds: ["asker"], message: "x" },
      ambiguous: { botIds: ["Twin"], message: "x" },
      byNameSameTwice: { botIds: ["Peer Review", peer], message: "x" },
      byLooseNameSameTwice: { botIds: ["peer-review", "@peer review"], message: "x" },
      idPrefix: { botIds: [peer.slice(0, 8), "no-such"], message: "x" },
      upperId: { botIds: [peer.toUpperCase(), twin, "Far Away", "no-such-bot"], message: "x" },
      consultNone: { botIds: [peer], message: "x", consult: true, reply: "none" },
      noRoom: { botIds: [peer], message: "x", groupId: "no-such-room" },
      missingAndRoom: { botIds: ["no-such-bot"], message: "x", groupId: "no-such-room" },
      consultAndMissing: { botIds: ["no-such-bot"], message: "x", consult: true, reply: "none" },
    };
    const out = {};
    for (const [key, body] of Object.entries(cases)) out[key] = await post(rigged, body);
    return out;
  });
  assert.equal(node.unknownId.status, 403, JSON.stringify(node.unknownId));
  assert.equal(node.noRoom.status, 404, JSON.stringify(node.noRoom));
  assert.equal(node.byNameSameTwice.status, 400, JSON.stringify(node.byNameSameTwice));
  assert.deepEqual(rust, node);
});

test("a department that is closed, or reached through Chiefs, refuses a hand-off like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const bots = [
    bot("asker", { section: "Ops", patch: { chiefOfStaff: false } }),
    bot("peer", { section: "Ops" }),
    bot("far", { section: "Zeta" }),
    bot("chief", { section: "Zeta", patch: { chiefOfStaff: true } }),
    bot("ownChief", { section: "Ops", patch: { chiefOfStaff: true } }),
    bot("general"),
  ];
  const outs = {};
  for (const [label, coordination] of [
    ["closed", { reach: "closed", enabled: false, mode: "all" }],
    ["chiefs", { reach: "chiefs", enabled: false, mode: "all" }],
    ["coordinator", { coordinator: true, enabled: false, mode: "all" }],
  ]) {
    const { node, rust } = await both(t, { bots, coordination }, async (rigged) => {
      const out = {};
      for (const key of ["peer", "far", "chief", "ownChief", "general"]) out[key] = await post(rigged, { botIds: [rigged.ids[key].bot], message: "x" });
      for (const key of ["far", "chief", "ownChief"]) out[`${key}ByName`] = await post(rigged, { botIds: [key], message: "x" });
      return out;
    });
    for (const [key, answer] of Object.entries(node)) {
      if (answer.status === 200) assert.equal(rust[key].status, /chief/iu.test(key) ? 409 : 200, `${label} ${key}: Rust hands a plain bot on and refuses a Chief in words`);
      else assert.deepEqual(rust[key], answer, `${label} ${key}`);
    }
    outs[label] = node;
  }
  assert.ok(outs.closed.farByName.status === 403 && outs.closed.farByName.body.error.includes("far"), JSON.stringify(outs.closed.farByName));
});
