// A send makes a room this server lacks, as pinned Node does: the room, the sent conversation as its first task, its department, then the rows.
import assert from "node:assert/strict";
import { once } from "node:events";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { OWNER, SERVERS, callers, view } from "./cloud-send-callers.mjs";
import { fixture, request } from "./bot-move-rest-harness.mjs";
import { CHATS, NAMES, answered, arrange, bot, conversations, frames, post, rowsOf, send, state, user } from "./chat-merge-rig.mjs";

const FUTURE = 1_950_000_000_000;
const room = (n) => `room-made-${n}`;
const thread = (n) => `thread-made-${n}`;

/** Rows as a sender sends a conversation: a line and its answer, all after the present. */
const lines = (n, extra = {}) => [user(`${n}-1`, FUTURE + 1, null), bot(`${n}-2`, FUTURE + 2, `${n}-1`, extra)];

/** A conversation of a room, as the sender sends it. */
const entry = (ids, n, over = {}) => {
  const rows = over.rows ?? lines(n);
  return { room: room(n), roomInfo: { name: `Made ${n}`, memberIds: [...ids, "ghost"], bulletin: "Be kind", defaultResponder: { kind: "member", botId: ids[1] }, section: "Ops", setupCompletedAt: 3, ...over.info },
    threadId: thread(n), task: { threadId: thread(n), title: `First ${n}`, createdAt: 1000, ...over.task }, rows, leaf: rows.at(-1)?.id ?? null, sent: false, ...over.entry };
};

/** The person key each server gives the phone's session differs; the rule that makes it does not. */
const unkeyed = (value) => JSON.parse(JSON.stringify(value).replace(/p_[\w-]{22}/g, "<owner>"));

/** Each side's own clock reading, which pinned Node takes with Date.now() when it makes a room: the room's `createdAt`, `setupCompletedAt`
 * when it is marked set up, and the `createdAt` and `updatedAt` of its first task while they are still that reading (a sent task brings
 * its own `createdAt`, and rows after the present move `updatedAt`). Each is checked to be a time since the test began and replaced;
 * every other field is compared as it is. `clocks` holds each made room's reading, so its tasks' rows are masked by it. */
function unclock(value, start, clocks, clock = null) {
  if (Array.isArray(value)) return value.map((one) => unclock(one, start, clocks, clock));
  if (!value || typeof value !== "object") return value;
  const made = Array.isArray(value.memberIds) && value.defaultResponder !== undefined && "createdAt" in value && value.id?.startsWith("room-made-");
  if (made) {
    assert.ok(value.createdAt >= start && value.createdAt <= Date.now(), `a room's createdAt is the time it was made: ${value.createdAt}`);
    if (value.setupCompletedAt !== null && value.setupCompletedAt !== undefined) assert.equal(value.setupCompletedAt, value.createdAt, "set up when made");
    clocks.set(value.id, value.createdAt);
  }
  const reading = made ? value.createdAt : value.owner_kind === "group" && clocks.has(value.owner_id) ? clocks.get(value.owner_id) : clock;
  return Object.fromEntries(Object.entries(value).map(([key, inner]) => {
    if (made && (key === "createdAt" || (key === "setupCompletedAt" && inner !== null))) return [key, "<now>"];
    if (!made && reading !== null && ["createdAt", "updatedAt"].includes(key) && inner === reading) return [key, "<now>"];
    return [key, unclock(inner, start, clocks, reading)];
  }));
}

for (const format of [2, 3]) {
  test(`a room a send makes is made as Node makes it, on format ${format}`, { skip: process.platform === "win32", timeout: 1_200_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { dataDir } = await conversations(found);
    const ids = (await state(found, 0, format)).bots.bots.filter((one) => NAMES.includes(one.name)).map((one) => one.id);
    assert.equal(ids.length, 2);

    const began = Date.now();
    const agree = async (label, body, { caller = OWNER, groups = 3, rooms = 1 } = {}) => {
      let count = 0;
      const { result: [theirs, ours], frames: seen } = await frames(found, () => post(found, caller, body), groups === 0 ? null : (frame) => frame.kind === "group" && ++count >= groups);
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${label}: the answer`);
      assert.equal(theirs.status, 200, label);
      const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
      const clocks = [new Map(), new Map()];
      const read = (which, side) => unclock(side, began, clocks[which]);
      assert.deepEqual(read(1, rust.registry), read(0, node.registry), `${label}: the records`);
      assert.deepEqual(read(1, rust.db), read(0, node.db), `${label}: rows and leaves`);
      assert.deepEqual(read(1, rust.bots), read(0, node.bots), `${label}: bots and rooms`);
      assert.deepEqual(read(1, rust.chats), read(0, node.chats), `${label}: listing`);
      assert.deepEqual(read(1, seen[1]), read(0, seen[0]), `${label}: what open apps are told`);
      assert.ok(clocks[0].size >= rooms && clocks[1].size >= rooms, `${label}: the rooms were seen on each side`);
      return { answer: answered(theirs).body, node, rust };
    };

    await t.test("a room with its department, a task, two rows and a member this server lacks", async () => {
      const done = await agree("made", send(dataDir, [entry(ids, 1, { task: { pinned: true, titleMode: "manual", turnTimeoutMinutes: 30, openedByBotId: ids[0], note: "not carried" } })]), { groups: 3 });
      assert.deepEqual([done.answer.conversations, done.answer.messages, done.answer.accepted], [0, 2, [thread(1)]]);
      assert.deepEqual(await rowsOf(found, 1, thread(1)), await rowsOf(found, 0, thread(1)), "as an app reads it");
    });

    await t.test("the same send again adds nothing", async () => {
      const done = await agree("again", send(dataDir, [entry(ids, 1)]), { groups: 0 });
      assert.deepEqual([done.answer.conversations, done.answer.messages], [0, 0]);
    });

    await t.test("each way the default responder is said, and the department's name as Node keeps it", async () => {
      const cases = [
        [2, { defaultResponder: { kind: "everyone" } }], [3, { defaultResponder: { kind: "mentions" } }], [4, { defaultResponder: { kind: "auto", fallbackBotId: ids[0] } }],
        [5, { defaultResponder: { kind: "auto", fallbackBotId: "ghost" } }], [6, { defaultResponder: { kind: "member", botId: "ghost" } }], [7, { defaultResponder: "everyone" }],
        [8, { defaultResponder: undefined }], [9, { section: "  Padded  " }], [10, { section: "" }], [11, { section: 5 }], [12, { section: undefined }],
        [13, { section: "x".repeat(70) }], [14, { section: "Ops" }], [15, { setupCompletedAt: null }], [16, { setupCompletedAt: 0 }], [17, { setupCompletedAt: undefined, bulletin: "" }],
        [18, { name: "r".repeat(100), memberIds: [ids[1]] }], [19, { name: "caf\u00e9 \u{1F600}", bulletin: "<b> & \u2028" }],
      ];
      for (const [n, info] of cases) await agree(`room ${n}`, send(dataDir, [entry(ids, n, { info })]), { groups: 3 });
    });

    await t.test("the sender's own task keys, and the room's first task when the sender sends none", async () => {
      await agree("none", send(dataDir, [entry(ids, 20, { entry: { task: null } })]), { groups: 3 });
    });

    await t.test("a room with no rows is made, and rows that move a conversation to the top set its order", async () => {
      await agree("empty", send(dataDir, [entry(ids, 21, { rows: [] })]), { groups: 2 });
      const later = await agree("rows for the room made empty", send(dataDir, [entry(ids, 21)]), { groups: 1 });
      assert.deepEqual([later.answer.conversations, later.answer.messages], [0, 2]);
      const finished = bot("22-2", FUTURE + 5, "22-1", { turnId: "t-1", turnTerminal: true, turnCompletedAt: FUTURE + 9 });
      await agree("ordered", send(dataDir, [entry(ids, 22, { rows: [user("22-1", FUTURE + 1, null), finished] })]), { groups: 3 });
    });

    await t.test("rows from before the present, and rows whose first line has a parent this server does not hold", async () => {
      await agree("past", send(dataDir, [entry(ids, 23, { rows: [user("23-1", 2000, null), bot("23-2", 2001, "23-1")] })]));
      const dangling = [user("24-1", FUTURE + 1, "not-held"), bot("24-2", FUTURE + 2, "24-1")];
      await agree("dangling", send(dataDir, [entry(ids, 24, { rows: dangling })]));
    });

    await t.test("a room whose bots are not here, one already listed, a thread that is live and one removed here wait or go", async () => {
      const waiting = [entry(ids, 30, { info: { memberIds: ["ghost"] } }), entry(ids, 31, { info: { memberIds: [] } }), { ...entry(ids, 32), threadId: thread(1), task: { threadId: thread(1), createdAt: 1 } }];
      const done = await agree("waiting", send(dataDir, waiting), { groups: 0, rooms: 0 });
      assert.deepEqual(done.answer.waiting, [thread(30), thread(31), thread(1)]);
      const gone = await agree("removed", send(dataDir, [entry(ids, 33, { entry: { sent: true } })]), { groups: 0, rooms: 0 });
      assert.deepEqual(gone.answer.removed, [thread(33)]);
    });

    await t.test("a second conversation of the room the same send makes", async () => {
      const first = entry(ids, 40);
      await agree("two in one send", send(dataDir, [first, { ...first, threadId: thread(41), task: { threadId: thread(41), createdAt: 1 }, rows: lines(41) }]), { groups: 4 });
    });

    await t.test("what this server cannot make is refused whole with nothing written", async () => {
      const before = await state(found, 1, format);
      const refused = async (label, entries, why) => {
        const [theirs, ours] = await post(found, OWNER, send(dataDir, entries));
        assert.equal(ours.status, 501, label);
        assert.match(answered(ours).body.error, why, label);
        assert.equal(theirs.status, 200, `${label}: Node makes it`);
        return { theirs, ours };
      };
      await refused("a narrower audience floor", [entry(ids, 51, { info: { audienceFloor: { people: ["a@example.test"] } } })], /audience/);
      await refused("a task that names another thread", [entry(ids, 52, { task: { threadId: "other-thread-id" } })], /another thread/);
      await refused("a thread whose ID is short", [{ ...entry(ids, 53), threadId: "short", task: { threadId: "short", createdAt: 1 } }], /fewer than 8/);
      assert.deepEqual(await state(found, 1, format), before, "nothing written by any refusal");
    });
  });
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`every caller is answered as Node answers it when it sends a room, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange, config });
    const { dataDir } = await conversations(found);
    const ids = (await state(found, 0, format)).bots.bots.filter((one) => NAMES.includes(one.name)).map((one) => one.id);
    let made = 0;
    for (const [i, caller] of found.who.entries()) {
      const [theirs, ours] = await post(found, caller, send(dataDir, [entry(ids, 50 + i)]));
      const [mine, wanted] = [view(found.sides[1], ours), view(found.sides[0], theirs)];
      if (caller === "bot-link sign-in") assert.deepEqual([mine.status, mine.body], [wanted.status, wanted.body], caller);
      else assert.deepEqual(mine, wanted, caller);
      if (theirs.status === 200) made++;
    }
    assert.ok(made > 0, "someone may send");
    const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
    for (const part of ["db", "registry", "bots", "chats"]) assert.deepEqual(unkeyed(unclock(rust[part], 0, new Map())), unkeyed(unclock(node[part], 0, new Map())), part);
  });
}

const mini = (f) => ({ get sides() { return [f.live.node, f.live.rust]; }, live: f,
  ask: (side, _i, _caller, method, path) => request(side.url, path, { method, headers: f.ownerHeaders(side.url) }) });

for (const format of [2, 3]) {
  test(`a room a send made is whole after a restart, a kill -9 and each opening the other's folder, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: NAMES, arrange });
    const found = mini(f);
    const ask = (path, method = "GET", body = undefined) => Promise.all([f.live.node, f.live.rust].map((side) => fetch(side.url + path, { method, headers: { ...f.ownerHeaders(side.url), ...(body ? { "content-type": "application/json" } : {}) }, ...(body ? { body } : {}), signal: AbortSignal.timeout(20_000) }).then(async (r) => ({ status: r.status, body: await r.json() }))));
    const [heads] = await ask(CHATS);
    const ids = (await state(found, 0, format)).bots.bots.filter((one) => NAMES.includes(one.name)).map((one) => one.id);
    const body = JSON.stringify(send(heads.body.dataDir, [entry(ids, 60)]));
    const held = async (label) => {
      const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
      for (const part of ["db", "registry", "bots"]) assert.deepEqual(unclock(rust[part], 0, new Map()), unclock(node[part], 0, new Map()), `${label}: ${part}`);
      assert.ok(rust.db.rows.some((row) => row.thread_id === thread(60)), `${label}: the rows are there`);
      assert.ok(rust.bots.groups.some((one) => one.id === room(60) && one.tasks.some((task) => task.threadId === thread(60))), `${label}: and the room lists it`);
      const sections = JSON.parse(readFileSync(join(f.live.rust.dir, "section-contexts.json"), "utf8")).sections;
      assert.ok(sections.includes("Ops"), `${label}: the department is registered`);
    };
    const [theirs, ours] = await ask(CHATS, "POST", body);
    assert.deepEqual(ours, theirs);
    assert.deepEqual([theirs.status, theirs.body.messages], [200, 2]);
    await held("after the send");
    const again = await ask(CHATS, "POST", body);
    assert.deepEqual(again[1], again[0], "again");
    assert.equal(again[0].body.messages, 0);
    await f.reboot();
    await held("after a restart");
    f.live.rust.child.kill("SIGKILL");
    await once(f.live.rust.child, "exit");
    f.live.rust.lines.close();
    f.live.rust = await f.startRust(f.live.rust.dir);
    await held("after a kill");
    await f.cross();
    await held("each on the other's folder");
    const last = await ask(CHATS, "POST", body);
    assert.deepEqual(last[1], last[0], "again on the other's folder");
    assert.equal(last[0].body.messages, 0);
  });
}

for (const format of [2, 3]) {
  test(`a send killed while it makes a room leaves it whole or not at all, and the send again finishes it, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: NAMES, arrange });
    const found = mini(f);
    const ask = (side, path, method = "GET", body = undefined) => fetch(side.url + path, { method, headers: { ...f.ownerHeaders(side.url), ...(body ? { "content-type": "application/json" } : {}) }, ...(body ? { body } : {}), signal: AbortSignal.timeout(60_000) });
    const heads = await (await ask(f.live.rust, CHATS)).json();
    const ids = (await state(found, 0, format)).bots.bots.filter((one) => NAMES.includes(one.name)).map((one) => one.id);
    const rows = Array.from({ length: 1200 }, (_, i) => ({ id: `big-${i}`, at: FUTURE + i, role: i % 2 ? "bot" : "user", kind: "text", text: `${i} ${"x".repeat(3000)}`, parentId: i ? `big-${i - 1}` : null }));
    const body = JSON.stringify(send(heads.dataDir, [entry(ids, 70, { rows })]));
    const listed = () => readFileSync(join(f.live.rust.dir, "groups.json"), "utf8").includes(room(70));
    const sending = ask(f.live.rust, CHATS, "POST", body).catch(() => null);
    const deadline = Date.now() + 60_000;
    while (!listed()) {
      assert.ok(Date.now() < deadline, "the room was never listed");
      await new Promise((resolve) => setImmediate(resolve));
    }
    f.live.rust.child.kill("SIGKILL");
    await once(f.live.rust.child, "exit");
    await sending;
    f.live.rust.lines.close();
    f.live.rust = await f.startRust(f.live.rust.dir);
    const count = async () => (await state(found, 1, format)).db.rows.filter((row) => row.thread_id === thread(70)).length;
    assert.ok([0, 1200].includes(await count()), `the rows came whole or not at all, not ${await count()}`);
    const [node, again] = await Promise.all([ask(f.live.node, CHATS, "POST", body), ask(f.live.rust, CHATS, "POST", body)]);
    assert.deepEqual([node.status, again.status], [200, 200]);
    const [wanted, got] = [await state(found, 0, format), await state(found, 1, format)];
    assert.equal(await count(), 1200);
    assert.deepEqual(unclock(got.db, 0, new Map()), unclock(wanted.db, 0, new Map()), "rows");
    assert.deepEqual(unclock(got.registry, 0, new Map()), unclock(wanted.registry, 0, new Map()), "records");
    const finished = await again.json();
    assert.equal(finished.messages, 1200);
    assert.deepEqual(finished.accepted, [thread(70)]);
    await f.reboot();
    const [after, expected] = [await state(found, 1, format), await state(found, 0, format)];
    assert.deepEqual(unclock(after.bots, 0, new Map()), unclock(expected.bots, 0, new Map()), "bots and rooms after both start again");
  });
}
