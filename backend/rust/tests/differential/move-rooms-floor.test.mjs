// A room's audience floor, as pinned Node narrows it: on a room a send makes, and by a conversation's settings.
import assert from "node:assert/strict";
import { once } from "node:events";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { OWNER, SERVERS, callers, fetchBoth, view } from "./cloud-send-callers.mjs";
import { fixture, request } from "./bot-move-rest-harness.mjs";
import { CHATS, NAMES, answered, arrange as seeded, conversations, frames, framesCounted, post, send, state } from "./chat-merge-rig.mjs";
import { entry, unclock, unkeyed } from "./move-rooms-rig.mjs";

/** What a room can hold before a send narrows it: nothing, each stored kind, and what a damaged file holds. */
const HELD = [undefined, "admins", { people: ["a@x.test", "b@corp.test"] }, { people: ["@corp.test"] }, { people: ["a@x.test"] }, "weird", { people: ["a@x.test", "c@z.test", "d@corp.test"] }];
/** What a send may say: the schema keeps any value. */
const SAID = [
  null, "everyone", "admins", { people: [] }, { people: ["a@x.test"] }, { people: ["  A@X.test ", "a@x.test"] }, { people: ["@corp.test"] }, { people: ["b@corp.test"] },
  { people: ["a@x.test", "b@corp.test", "a@x.test"] }, { people: ["not an email"] }, { people: ["a@x.test"], extra: 1 }, "bogus", 5, true, ["a@x.test"], { people: [1] },
  { people: ["@corp.test", "c@corp.test"] }, { people: [" ", "d@x.test"] }, { people: ["x@y"] }, { people: ["@x.test"] }, { people: ["\u00c9@x.test"] },
  { people: ["a".repeat(320 - 7) + "@x.test"] }, { people: ["a".repeat(321 - 7) + "@x.test"] }, { people: Array.from({ length: 500 }, (_, i) => `p${i}@x.test`) },
  { people: Array.from({ length: 501 }, (_, i) => `p${i}@x.test`) }, { people: ["a@x.test\u00a0"] }, { people: ["\u0085a@x.test"] }, { people: ["a@@x.test"] }, { people: ["@corp.test", "@corp.test"] },
  { people: ["@.test"] }, { people: ["a@b.c"] }, { people: ["a@b."] }, { people: ["A@CORP.TEST"] },
];
const rooms = HELD.flatMap((held, h) => SAID.map((_, s) => ({ held, h, s })));
const arrange = `${seeded}
  const held = ${JSON.stringify(HELD.map((one) => (one === undefined ? null : one)))};
  for (let h = 0; h < held.length; h++) for (let s = 0; s < ${SAID.length}; s++) {
    const room = store.createGroup(\`Floor \${h}-\${s}\`, [bots.one, bots.two]);
    store.appendMessage(room.threadId, { role: "user", kind: "text", text: \`floor \${h}-\${s}\`, at: 1_850_000_000_000 });
    if (held[h] !== null) store.patchGroup(room.id, { audienceFloor: held[h] });
  }
`;
/** Rust's companion gate refuses `GET /api/bots` for a companion header where Node answers it: a difference of the companion routes, which a room's floor does not touch. */
const KNOWN = ["companion /api/bots?messages=0: 403 against 200", "companion without token /api/bots?messages=0: 403 against 200"];

for (const format of [2, 3]) {
  test(`a room a send makes holds the floor as sent, on format ${format}`, { skip: process.platform === "win32", timeout: 1_200_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange: seeded });
    const { dataDir } = await conversations(found);
    const ids = (await state(found, 0, format)).bots.bots.filter((one) => NAMES.includes(one.name)).map((one) => one.id);
    const began = Date.now();
    const agree = async (label, body, groups = 3) => {
      let count = 0;
      const { result: [theirs, ours], frames: seen } = await frames(found, () => post(found, OWNER, body), (frame) => frame.kind === "group" && ++count >= groups);
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${label}: the answer`);
      assert.equal(theirs.status, 200, label);
      const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
      const clocks = [new Map(), new Map()];
      for (const part of ["registry", "db", "bots", "chats"]) assert.deepEqual(unclock(rust[part], began, clocks[1]), unclock(node[part], began, clocks[0]), `${label}: ${part}`);
      assert.deepEqual(unclock(seen[1], began, clocks[1]), unclock(seen[0], began, clocks[0]), `${label}: what open apps are told`);
    };
    const said = [
      "admins", { people: ["a@x.test"] }, { people: ["  A@X.test ", "a@x.test"] }, "everyone", true, 5, [1], { x: 1 }, { people: [] }, "weird",
      null, false, 0, "", undefined,
    ];
    for (const [n, floor] of said.entries()) await agree(`floor ${JSON.stringify(floor)}`, send(dataDir, [entry(ids, 100 + n, { info: { audienceFloor: floor } })]));
    const [theirs, ours] = await post(found, OWNER, send(dataDir, [entry(ids, 100)]));
    assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), "the same again");
    assert.deepEqual(answered(theirs).body.conversations + answered(theirs).body.messages, 0);
  });
}

for (const format of [2, 3]) {
  test(`a conversation's settings narrow a room as Node narrows it, on format ${format}`, { skip: process.platform === "win32", timeout: 1_800_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { list } = await conversations(found);
    const thread = (h, s) => list.find((one) => one.rows.some((row) => row.text === `floor ${h}-${s}`)).threadId;
    const set = (entries) => post(found, OWNER, { v: 1, conversations: entries.map(([threadId, settings]) => ({ threadId, settings })) }, `${CHATS}/settings`);
    const agree = async (label, entries) => {
      const { result: [theirs, ours], frames: seen } = await framesCounted(found, () => set(entries), ([node]) => answered(node).body.changed ?? 0);
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${label}: the answer`);
      assert.equal(theirs.status, 200, label);
      const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
      for (const part of ["db", "registry", "bots", "chats"]) assert.deepEqual(rust[part], node[part], `${label}: ${part}`);
      assert.deepEqual(seen[1], seen[0], `${label}: what open apps are told`);
      return answered(theirs).body.changed;
    };
    let changed = 0;
    await t.test("every floor a send may say, on a room that holds each kind", async () => {
      for (const [s, said] of SAID.entries()) changed += await agree(`says ${JSON.stringify(said).slice(0, 60)}`, HELD.map((_, h) => [thread(h, s), { audienceFloor: said }]));
      assert.ok(changed > 40, `many rooms were narrowed: ${changed}`);
      assert.equal(rooms.length, HELD.length * SAID.length);
    });
    await t.test("a floor beside a time limit, the same floor again, and a floor the room has", async () => {
      await agree("both", [[thread(0, 0), { turnTimeoutMinutes: 15, audienceFloor: "admins" }], [thread(1, 0), { turnTimeoutMinutes: 15, audienceFloor: { people: ["z@z.test"] } }]]);
      assert.equal(await agree("again", [[thread(0, 0), { audienceFloor: "admins" }], [thread(2, 0), { audienceFloor: { people: ["b@corp.test", "a@x.test"] } }]]), 0);
    });
    await t.test("a thread of nobody's, and a bot's conversation beside a room's", async () => {
      await agree("beside", [["nothing-here", { audienceFloor: "admins" }], [thread(0, 1), { audienceFloor: { people: ["q@q.test"] } }]]);
    });
  });
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`every caller is answered as Node answers it when it narrows a room or sends one with a floor, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange, config });
    const { dataDir, list } = await conversations(found);
    const ids = (await state(found, 0, format)).bots.bots.filter((one) => NAMES.includes(one.name)).map((one) => one.id);
    const thread = (h, s) => list.find((one) => one.rows.some((row) => row.text === `floor ${h}-${s}`)).threadId;
    let served = 0;
    for (const [n, caller] of found.who.entries()) {
      const narrow = { v: 1, conversations: [{ threadId: thread(0, n + 1), settings: { audienceFloor: { people: [`a${n}@x.test`] } } }] };
      const [s0, s1] = await post(found, caller, narrow, `${CHATS}/settings`);
      const [mine, wanted] = [view(found.sides[1], s1), view(found.sides[0], s0)];
      if (caller === "bot-link sign-in") assert.deepEqual([mine.status, mine.body], [wanted.status, wanted.body], `${caller} narrows`);
      else assert.deepEqual(mine, wanted, `${caller} narrows`);
      const sent = send(dataDir, [entry(ids, 200 + n, { info: { audienceFloor: { people: [`m${n}@x.test`] } } })]);
      const [a0, a1] = await post(found, caller, sent);
      const [theirs, ours] = [view(found.sides[0], a0), view(found.sides[1], a1)];
      if (caller === "bot-link sign-in") assert.deepEqual([ours.status, ours.body], [theirs.status, theirs.body], `${caller} sends`);
      else assert.deepEqual(ours, theirs, `${caller} sends`);
      if (a0.status === 200) served++;
    }
    assert.ok(served > 0, "someone may send");
    const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
        for (const part of ["registry", "db", "bots", "chats"]) assert.deepEqual(unkeyed(unclock(rust[part], 0, new Map())), unkeyed(unclock(node[part], 0, new Map())), part);
    const differ = [];
    for (const caller of found.who) for (const path of ["/api/bots?messages=0", CHATS]) {
      const [n0, n1] = await fetchBoth(found, caller, "GET", path);
      const [mine, wanted] = [view(found.sides[1], n1), view(found.sides[0], n0)];
      for (const read of [mine, wanted]) if (read.body?.cursor) read.body.cursor = "<cursor>";
      try { assert.deepEqual(unkeyed(unclock(mine, 0, new Map())), unkeyed(unclock(wanted, 0, new Map()))); } catch { differ.push(`${caller} ${path}: ${mine.status} against ${wanted.status}`); }
    }
    assert.deepEqual(differ, KNOWN, "what each caller reads, and only the known difference");
  });
}

const mini = (f) => ({ get sides() { return [f.live.node, f.live.rust]; }, live: f,
  ask: (side, _i, _caller, method, path) => request(side.url, path, { method, headers: f.ownerHeaders(side.url) }) });

for (const format of [2, 3]) {
  test(`a floor is whole after a restart, a kill -9 and each opening the other's folder, and sent again adds nothing, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: NAMES, arrange });
    const found = mini(f);
    const ask = (path, method = "GET", body = undefined) => Promise.all([f.live.node, f.live.rust].map((side) => fetch(side.url + path, { method, headers: { ...f.ownerHeaders(side.url), ...(body ? { "content-type": "application/json" } : {}) }, ...(body ? { body } : {}), signal: AbortSignal.timeout(60_000) }).then(async (r) => ({ status: r.status, body: await r.json() }))));
    const [heads] = await ask(CHATS);
    const threadOf = new Map();
    for (const head of heads.body.conversations) {
      const [page] = await ask(`${CHATS}/rows?thread=${head.threadId}&after=0`);
      threadOf.set(page.body.rows[0]?.text, head.threadId);
    }
    const narrow = (cells, floor) => JSON.stringify({ v: 1, conversations: cells.map(([h, s]) => ({ threadId: threadOf.get(`floor ${h}-${s}`), settings: { audienceFloor: floor } })) });
    const held = async (label) => {
      const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
      for (const part of ["registry", "db", "bots"]) assert.deepEqual(rust[part], node[part], `${label}: ${part}`);
    };
    const body = narrow([[0, 1], [1, 1], [2, 1], [3, 1], [4, 1], [5, 1]], { people: ["kept@x.test"] });
    const [theirs, ours] = await ask(`${CHATS}/settings`, "POST", body);
    assert.deepEqual(ours, theirs);
    assert.ok(theirs.body.changed >= 4, `rooms were narrowed: ${theirs.body.changed}`);
    const changed = theirs.body.changed;
    await held("after the send");
    const again = await ask(`${CHATS}/settings`, "POST", body);
    assert.deepEqual(again[1], again[0]);
    assert.deepEqual(again[0].body, { v: 1, changed: 0 }, "the same again changes nothing");
    await f.reboot();
    await held("after a restart");
    f.live.rust.child.kill("SIGKILL");
    await once(f.live.rust.child, "exit");
    f.live.rust.lines.close();
    f.live.rust = await f.startRust(f.live.rust.dir);
    await held("after a kill");
    await f.cross();
    await held("each on the other's folder");
    const last = await ask(`${CHATS}/settings`, "POST", body);
    assert.deepEqual(last[1], last[0]);
    assert.equal(last[0].body.changed, 0, `again on the other's folder, after ${changed}`);
  });
}

for (const format of [2, 3]) {
  test(`a send killed while it narrows many rooms leaves each room whole, and the send again finishes it, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: NAMES, arrange });
    const found = mini(f);
    const ask = (side, path, method = "GET", body = undefined) => fetch(side.url + path, { method, headers: { ...f.ownerHeaders(side.url), ...(body ? { "content-type": "application/json" } : {}) }, ...(body ? { body } : {}), signal: AbortSignal.timeout(120_000) });
    const heads = await (await ask(f.live.rust, CHATS)).json();
    const cells = [];
    for (const head of heads.conversations) {
      const page = await (await ask(f.live.rust, `${CHATS}/rows?thread=${head.threadId}&after=0`)).json();
      if (page.rows[0]?.text.startsWith("floor ")) cells.push(head.threadId);
    }
    assert.equal(cells.length, HELD.length * SAID.length);
    const body = JSON.stringify({ v: 1, conversations: cells.map((threadId) => ({ threadId, settings: { audienceFloor: { people: ["killed@x.test"] } } })) });
    const marked = () => readFileSync(join(f.live.rust.dir, "groups.json"), "utf8").includes("killed@x.test");
    const sending = ask(f.live.rust, `${CHATS}/settings`, "POST", body).catch(() => null);
    const deadline = Date.now() + 60_000;
    while (!marked()) {
      assert.ok(Date.now() < deadline, "no room was narrowed");
      await new Promise((resolve) => setImmediate(resolve));
    }
    f.live.rust.child.kill("SIGKILL");
    await once(f.live.rust.child, "exit");
    await sending;
    f.live.rust.lines.close();
    f.live.rust = await f.startRust(f.live.rust.dir);
    const after = await state(found, 1, format);
    const allowed = new Set(HELD.map((one) => JSON.stringify(one ?? null)));
    for (const group of after.bots.groups.filter((one) => one.name.startsWith("Floor "))) {
      const floor = JSON.stringify(group.audienceFloor ?? null);
      assert.ok(allowed.has(floor) || floor === JSON.stringify({ people: ["killed@x.test"] }) || floor === '"admins"', `a room is as it was or as it is to be, not ${floor}`);
    }
    const [node, finished] = await Promise.all([ask(f.live.node, `${CHATS}/settings`, "POST", body), ask(f.live.rust, `${CHATS}/settings`, "POST", body)]);
    assert.deepEqual([node.status, finished.status], [200, 200]);
    const [wanted, got] = [await state(found, 0, format), await state(found, 1, format)];
    for (const part of ["registry", "db", "bots"]) assert.deepEqual(got[part], wanted[part], part);
    const again = await (await ask(f.live.rust, `${CHATS}/settings`, "POST", body)).json();
    assert.equal(again.changed, 0, "sent again adds nothing");
  });
}
