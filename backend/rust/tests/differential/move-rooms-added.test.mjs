// A send adds a conversation to a room both sides have, as pinned Node does: its entry at the end of the room's list, then its rows.
import assert from "node:assert/strict";
import { once } from "node:events";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { DatabaseSync } from "node:sqlite";
import { OWNER, SERVERS, callers, view } from "./cloud-send-callers.mjs";
import { fixture, request } from "./bot-move-rest-harness.mjs";
import { CHATS, NAMES, answered, arrange as seeded, bot, conversations, frames, post, rowsOf, send, state, user } from "./chat-merge-rig.mjs";

const arrange = `${seeded}
  const room = store.createGroup("Room", [bots.one, bots.two]);
  store.appendMessage(room.threadId, { role: "user", kind: "text", text: "room 0", at: 1_850_000_000_000 });
  store.appendMessage(room.threadId, { role: "bot", kind: "text", text: "room 1", at: 1_850_000_000_100 });
  const thread = store.createGroupTask(room.id, "second");
  store.appendMessage(thread.threadId, { role: "user", kind: "text", text: "second 0", at: 1_850_000_000_200 });
  store.appendMessage(thread.threadId, { role: "bot", kind: "text", text: "second 1", at: 1_850_000_000_300 });
  store.patchGroup(room.id, {});
`;
const FUTURE = 1_950_000_000_000;
const unkeyed = (value) => JSON.parse(JSON.stringify(value).replace(/p_[\w-]{22}/g, "<owner>"));

/** `entry` as a new conversation of its room: other thread, task and row ids. */
const renamed = (entry, thread, task = {}, rows = entry.rows) => {
  const id = (value) => (value ? `${thread}-${value}` : value);
  return { ...entry, threadId: thread, task: { ...entry.task, ...task, threadId: thread }, leaf: id(entry.leaf), sent: false,
    rows: rows.map((row) => ({ ...row, id: id(row.id), parentId: id(row.parentId) })) };
};

for (const format of [2, 3]) {
  test(`a conversation a send adds to a room is added as Node adds it, on format ${format}`, { skip: process.platform === "win32", timeout: 1_200_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { dataDir, list } = await conversations(found);
    const second = list.find((entry) => entry.rows.some((row) => row.text === "second 0"));
    const first = list.find((entry) => entry.rows.some((row) => row.text === "room 0"));
    assert.ok(first.room && second.room);

    const agree = async (label, body, { caller = OWNER, groups = 1 } = {}) => {
      let count = 0;
      const { result: [theirs, ours], frames: seen } = await frames(found, () => post(found, caller, body), groups === 0 ? null : (frame) => frame.kind === "group" && ++count >= groups);
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${label}: the answer`);
      assert.equal(theirs.status, 200, label);
      const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
      assert.deepEqual(rust.registry, node.registry, `${label}: the records`);
      assert.deepEqual(rust.db, node.db, `${label}: rows and leaves`);
      assert.deepEqual(rust.bots, node.bots, `${label}: bots and rooms`);
      assert.deepEqual(rust.chats, node.chats, `${label}: listing`);
      assert.deepEqual(seen[1], seen[0], `${label}: what open apps are told`);
      return { answer: answered(theirs).body, node, rust };
    };

    await t.test("a conversation of a room, with every key a room's task carries and none that is not", async () => {
      const keys = { title: "Carried", titleFromFirstMessage: true, titleMode: "manual", pinned: true, pinnedMessageId: "x", turnTimeoutMinutes: 45, openedByBotId: "someone", createdAt: 500 };
      const own = { busy: true, updatedAt: 3, lastThreadOrderAt: 4, unread: true, resumeCursors: { a: 1 }, pinnedCwd: "/elsewhere", note: "kept by nobody" };
      const done = await agree("keys", send(dataDir, [renamed(second, "added-room-1", { ...keys, ...own })]));
      assert.deepEqual([done.answer.conversations, done.answer.messages], [1, 2]);
      assert.deepEqual(await rowsOf(found, 1, "added-room-1"), await rowsOf(found, 0, "added-room-1"), "as an app reads it");
    });

    await t.test("the same send again adds nothing", async () => {
      const done = await agree("again", send(dataDir, [renamed(second, "added-room-1", { title: "Carried" })]), { groups: 0 });
      assert.deepEqual([done.answer.conversations, done.answer.messages], [0, 0]);
    });

    await t.test("null and false keys, a creation time after every row, two conversations of two rooms' lists in one send", async () => {
      await agree("nulls", send(dataDir, [renamed(second, "added-room-2", { title: null, pinned: false, pinnedMessageId: null, titleMode: null, createdAt: 9_000_000_000_000 })]));
      await agree("two", send(dataDir, [renamed(first, "added-room-3"), renamed(second, "added-room-4", { title: "Four" })]), { groups: 2 });
    });

    await t.test("the rows that move a conversation to the top set its order, and none leaves it unset", async () => {
      const chain = (rows) => rows.map((row, i) => ({ ...row, parentId: i ? rows[i - 1].id : null }));
      const finished = bot("done", FUTURE + 5, "x", { turnId: "turn-1", turnTerminal: true, turnCompletedAt: FUTURE + 9 });
      await agree("ordered", send(dataDir, [{ ...renamed(second, "added-room-5", {}, chain([user("a", 100, null), finished])), leaf: "added-room-5-done" }]));
      const quiet = chain([user("b", 100, null, { peerAsk: true }), bot("c", 200, "b", { turnId: "turn-3" })]);
      await agree("unordered", send(dataDir, [{ ...renamed(second, "added-room-6", {}, quiet), leaf: "added-room-6-c" }]));
    });

    await t.test("rows keep the order of their keys, and a routine's owner tag is dropped", async () => {
      const rows = [{ at: FUTURE + 1, id: "k-1", ownerRoutineId: "r-1", role: "user", kind: "text", text: "caf\u00e9 \u{1F600} \u2028", parentId: null, cost: 0.5, tokens: { in: 3, out: 4 } }];
      await agree("keys of rows", send(dataDir, [{ ...renamed(second, "added-room-7", {}, rows), leaf: "added-room-7-k-1" }]));
    });

    await t.test("a conversation removed here is not brought back, one without rows or with another thread's task makes nothing", async () => {
      const entry = renamed(second, "added-room-8");
      const gone = await agree("removed", send(dataDir, [{ ...entry, sent: true }]), { groups: 0 });
      assert.deepEqual(gone.answer.removed, ["added-room-8"]);
      await agree("no rows", send(dataDir, [{ ...renamed(second, "added-room-9", {}, []), leaf: null }]), { groups: 0 });
      await agree("another thread", send(dataDir, [{ ...renamed(second, "added-room-10"), task: { ...second.task, threadId: "added-room-11" } }]), { groups: 0 });
    });

    await t.test("what this server cannot add stays refused whole, nothing written", async () => {
      const before = await state(found, 1, format);
      const [theirs, ours] = await post(found, OWNER, send(dataDir, [renamed(second, "added-room-12"), { ...renamed(second, "added-room-13", { createdAt: 1.5 }) }]));
      assert.equal(theirs.status, 200);
      assert.equal(ours.status, 501);
      assert.match(answered(ours).body.error, /whole numbers.*Nothing was changed/);
      assert.deepEqual(await state(found, 1, format), before, "nothing written");
    });
  });
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`every caller is answered as Node answers it when it sends a conversation to a room, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange, config });
    const { dataDir, list } = await conversations(found);
    const second = list.find((entry) => entry.rows.some((row) => row.text === "second 0"));
    const answers = { ...second, rows: second.rows.filter((row) => row.role === "bot").map((row) => ({ ...row, parentId: null })) };
    let made = 0;
    for (const caller of found.who) {
      const [theirs, ours] = await post(found, caller, send(dataDir, [renamed(answers, `added-${caller.replace(/\W/g, "-")}`)]));
      const [mine, wanted] = [view(found.sides[1], ours), view(found.sides[0], theirs)];
      if (caller === "bot-link sign-in") assert.deepEqual([mine.status, mine.body], [wanted.status, wanted.body], caller);
      else assert.deepEqual(mine, wanted, caller);
      if (theirs.status === 200) made++;
    }
    assert.ok(made > 0, "someone may send");
    const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
    for (const part of ["registry", "db", "bots", "chats"]) assert.deepEqual(unkeyed(rust[part]), unkeyed(node[part]), part);
  });
}

const mini = (f) => ({ get sides() { return [f.live.node, f.live.rust]; }, live: f,
  ask: (side, _i, _caller, method, path) => request(side.url, path, { method, headers: f.ownerHeaders(side.url) }) });

for (const format of [2, 3]) {
  test(`a conversation added to a room is whole after a restart, a kill -9 and each opening the other's folder, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: NAMES, arrange });
    const found = mini(f);
    const ask = (path, method = "GET", body = undefined) => Promise.all([f.live.node, f.live.rust].map((side) => fetch(side.url + path, { method, headers: { ...f.ownerHeaders(side.url), ...(body ? { "content-type": "application/json" } : {}) }, ...(body ? { body } : {}), signal: AbortSignal.timeout(20_000) }).then(async (r) => ({ status: r.status, body: await r.json() }))));
    const [heads] = await ask(CHATS);
    const head = heads.body.conversations.find((one) => one.room);
    const [page] = await ask(`${CHATS}/rows?thread=${head.threadId}&after=0`);
    const entry = renamed({ room: page.body.room, roomInfo: page.body.roomInfo, threadId: page.body.threadId, task: page.body.task, rows: page.body.rows, leaf: page.body.leaf }, "added-keep");
    const body = JSON.stringify(send(heads.body.dataDir, [entry]));
    const held = async (label) => {
      const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
      for (const part of ["registry", "db", "bots"]) assert.deepEqual(rust[part], node[part], `${label}: ${part}`);
      assert.ok(rust.db.rows.some((row) => row.thread_id === "added-keep"), `${label}: the rows are there`);
      assert.ok(rust.bots.groups.some((one) => one.tasks.some((task) => task.threadId === "added-keep")), `${label}: and the room lists it`);
    };
    const [theirs, ours] = await ask(CHATS, "POST", body);
    assert.deepEqual(ours, theirs);
    assert.deepEqual([theirs.status, theirs.body.conversations], [200, 1]);
    await held("after the send");
    const again = await ask(CHATS, "POST", body);
    assert.deepEqual(again[1], again[0], "again");
    assert.equal(again[0].body.conversations, 0);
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
    assert.equal(last[0].body.conversations, 0);
  });
}

for (const format of [2, 3]) {
  test(`a send killed while it adds a conversation to a room leaves it whole or not at all, and the send again finishes it, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: NAMES, arrange });
    const found = mini(f);
    const ask = (side, path, method = "GET", body = undefined) => fetch(side.url + path, { method, headers: { ...f.ownerHeaders(side.url), ...(body ? { "content-type": "application/json" } : {}) }, ...(body ? { body } : {}), signal: AbortSignal.timeout(60_000) });
    const heads = await (await ask(f.live.rust, CHATS)).json();
    const source = heads.conversations.find((head) => head.room);
    const page = await (await ask(f.live.rust, `${CHATS}/rows?thread=${source.threadId}&after=0`)).json();
    const rows = Array.from({ length: 1200 }, (_, i) => ({ id: `big-${i}`, at: FUTURE + i, role: i % 2 ? "bot" : "user", kind: "text", text: `${i} ${"x".repeat(3000)}`, parentId: i ? `big-${i - 1}` : null }));
    const body = JSON.stringify(send(heads.dataDir, [{ room: page.room, roomInfo: page.roomInfo, threadId: "added-big", task: { ...page.task, threadId: "added-big" }, rows, leaf: "big-1199", sent: false }]));
    const listed = () => format === 3
      ? (() => { const db = new DatabaseSync(join(f.live.rust.dir, "registry.db"), { readOnly: true }); try { return db.prepare("SELECT 1 FROM threads WHERE thread_id = 'added-big'").get() !== undefined; } finally { db.close(); } })()
      : readFileSync(join(f.live.rust.dir, "groups.json"), "utf8").includes("added-big");
    const sending = ask(f.live.rust, CHATS, "POST", body).catch(() => null);
    const deadline = Date.now() + 60_000;
    while (!listed()) {
      assert.ok(Date.now() < deadline, "the conversation was never listed");
      await new Promise((resolve) => setImmediate(resolve));
    }
    f.live.rust.child.kill("SIGKILL");
    await once(f.live.rust.child, "exit");
    await sending;
    f.live.rust.lines.close();
    f.live.rust = await f.startRust(f.live.rust.dir);
    const count = async () => (await state(found, 1, format)).db.rows.filter((row) => row.thread_id === "added-big").length;
    assert.ok([0, 1200].includes(await count()), `the rows came whole or not at all, not ${await count()}`);
    const [node, again] = await Promise.all([ask(f.live.node, CHATS, "POST", body), ask(f.live.rust, CHATS, "POST", body)]);
    assert.deepEqual([node.status, again.status], [200, 200]);
    const [wanted, got] = [await state(found, 0, format), await state(found, 1, format)];
    assert.equal(await count(), 1200);
    assert.deepEqual(got.db, wanted.db, "rows");
    assert.deepEqual(got.registry, wanted.registry, "records");
    const finished = await again.json();
    assert.deepEqual([finished.messages, finished.accepted], [1200, ["added-big"]]);
    assert.ok([0, 1].includes(finished.conversations), "a conversation whose entry survived the kill is finished as rows added to one both have");
    await f.reboot();
    const [after, expected] = [await state(found, 1, format), await state(found, 0, format)];
    assert.deepEqual(after.bots, expected.bots, "bots and rooms after both start again");
  });
}
