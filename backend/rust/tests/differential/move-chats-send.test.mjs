import assert from "node:assert/strict";
import { once } from "node:events";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { test } from "node:test";
import { OWNER, SERVERS, callers, fetchBoth, same, view } from "./cloud-send-callers.mjs";
import { fixture } from "./bot-move-rest-harness.mjs";

const arrange = `
  const main = store.bot(bots.one).threadId;
  for (let i = 0; i < 3; i++) store.appendMessage(main, { role: i % 2 ? "bot" : "user", kind: "text", text: "main " + i });
  const side = store.createTask(bots.one, "side");
  store.appendMessage(side.threadId, { role: "user", kind: "text", text: "side one" });
  const room = store.createGroup("Room", [bots.one, bots.two]);
  store.appendMessage(room.threadId, { role: "user", kind: "text", text: "room one" });
  const thread = store.createGroupTask(room.id, "room thread");
  store.appendMessage(thread.threadId, { role: "user", kind: "text", text: "in the room thread" });
  store.createGroup("Direct", [bots.one, bots.two], true);
`;
const NAMES = ["one", "two"];
const CHATS = "/api/cloud-send/chats";
const post = (found, caller, body) => fetchBoth(found, caller, "POST", CHATS, typeof body === "string" ? body : JSON.stringify(body));

const dump = (side) => {
  const db = new DatabaseSync(join(side.dir, "messages.db"), { readOnly: true });
  try {
    return { rows: db.prepare("SELECT thread_id, id, json FROM messages ORDER BY rowid").all().map((row) => ({ ...row })), leaves: db.prepare("SELECT * FROM thread_state ORDER BY thread_id").all().map((row) => ({ ...row })) };
  } finally { db.close(); }
};
const state = async (found, i) => ({
  db: dump(found.sides[i]),
  bots: (await found.ask(found.sides[i], i, OWNER, "GET", "/api/bots?messages=0")).body,
  chats: (await found.ask(found.sides[i], i, OWNER, "GET", CHATS)).body,
});

/** Every conversation listed, with its rows as stored: what a send of it would carry. */
async function conversations(found) {
  const listed = (await same(found, OWNER, "GET", CHATS)).body;
  const out = [];
  for (const head of listed.conversations) {
    const page = (await same(found, OWNER, "GET", `${CHATS}/rows?thread=${head.threadId}&after=0`)).body;
    out.push({ ...(page.bot ? { bot: page.bot } : { room: page.room, roomInfo: page.roomInfo }), threadId: page.threadId, task: page.task, rows: page.rows, leaf: page.leaf, sent: true });
  }
  return { dataDir: listed.dataDir, list: out };
}

const send = (dataDir, list) => ({ v: 1, dataDir, conversations: list });
const answered = (rows) => ({ status: rows.status, body: JSON.parse(rows.bytes.toString()) });

for (const format of [2, 3]) {
  test(`a send that adds nothing is answered as Node answers it, and one that adds is left alone, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { dataDir, list } = await conversations(found);
    assert.ok(list.length >= 4, "the main, task, room and room thread conversations are listed");
    const [one, two] = [found.live.ids.one, found.live.ids.two];
    const main = list.find((entry) => entry.bot === one && entry.rows.some((row) => row.text === "main 0"));
    const task = list.find((entry) => entry.bot === one && entry.rows.some((row) => row.text === "side one"));
    const room = list.find((entry) => entry.room && entry.rows.some((row) => row.text === "room one"));
    const before = [await state(found, 0), await state(found, 1)];

    const unchanged = async (label) => {
      const after = [await state(found, 0), await state(found, 1)];
      assert.deepEqual(after[1].db, before[1].db, `Rust's rows after ${label}`);
      assert.deepEqual(after[1].bots, before[1].bots, `Rust's bots after ${label}`);
      assert.deepEqual(after[0].db, before[0].db, `Node's rows after ${label}`);
    };
    const nothing = async (label, body) => {
      const [theirs, ours] = await post(found, OWNER, body);
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), label);
      assert.equal(theirs.status, 200, label);
      await unchanged(label);
      return answered(theirs).body;
    };

    await t.test("what is sent again is taken and changes nothing", async () => {
      const all = await nothing("all of it again", send(dataDir, list));
      assert.deepEqual(all, { conversations: 0, messages: 0, accepted: list.map((entry) => entry.threadId), waiting: [], removed: [] });
      await nothing("one at a time", send(dataDir, [main]));
      await nothing("a task", send(dataDir, [task]));
      await nothing("a room", send(dataDir, [room]));
      await nothing("none", send(dataDir, []));
      await nothing("no rows", send(dataDir, [{ ...main, rows: [] }]));
      await nothing("fewer rows than held", send(dataDir, [{ ...main, rows: main.rows.slice(0, 1), leaf: main.rows[0].id }]));
      await nothing("rows named by another owner's thread", send(dataDir, [{ ...main, bot: two, sent: false }]));
    });

    await t.test("a bot or room that is not here, or a thread removed here, waits or is removed", async () => {
      assert.deepEqual(await nothing("a bot not here", send(dataDir, [{ ...main, bot: "nobody" }])), { conversations: 0, messages: 0, accepted: [], waiting: [main.threadId], removed: [] });
      assert.deepEqual(await nothing("a room not here, never sent", send(dataDir, [{ ...room, room: "nowhere", roomInfo: undefined, sent: false }])), { conversations: 0, messages: 0, accepted: [], waiting: [room.threadId], removed: [] });
      assert.equal((await nothing("a room not here, sent before", send(dataDir, [{ ...room, room: "nowhere", sent: true }]))).removed[0], room.threadId);
      assert.equal((await nothing("a thread of a bot that is not listed, sent before", send(dataDir, [{ ...main, threadId: "gone-thread", task: null, sent: true }]))).removed[0], "gone-thread");
      assert.equal((await nothing("a thread not listed, never sent", send(dataDir, [{ ...main, threadId: "gone-thread", task: null, sent: false }]))).accepted[0], "gone-thread");
    });

    await t.test("what the schema refuses is refused as Node refuses it", async () => {
      const good = send(dataDir, [main]);
      const row = main.rows[0];
      const conversation = (change) => ({ ...main, ...change });
      const bodies = [
        {}, [], null, "x", { ...good, v: 2 }, { ...good, dataDir: "" }, { ...good, dataDir: "x".repeat(4097) }, { ...good, conversations: "x" },
        { ...good, conversations: Array(201).fill(main) }, send(dataDir, [conversation({ bot: undefined })]), send(dataDir, [conversation({ room: "r" })]),
        send(dataDir, [conversation({ bot: "a b" })]), send(dataDir, [conversation({ bot: "x".repeat(129) })]), send(dataDir, [conversation({ threadId: "a b" })]),
        send(dataDir, [conversation({ threadId: "" })]), send(dataDir, [conversation({ task: undefined })]), send(dataDir, [conversation({ task: {} })]),
        send(dataDir, [conversation({ task: { threadId: "t" } })]), send(dataDir, [conversation({ task: "t" })]), send(dataDir, [conversation({ rows: "x" })]),
        send(dataDir, [conversation({ rows: [{ id: "", at: 1 }] })]), send(dataDir, [conversation({ rows: [{ id: "x".repeat(201), at: 1 }] })]),
        send(dataDir, [conversation({ rows: [{ id: "a" }] })]), send(dataDir, [conversation({ rows: [{ id: "a", at: "1" }] })]), send(dataDir, [conversation({ rows: [null] })]),
        send(dataDir, [conversation({ rows: Array(1201).fill(row) })]), send(dataDir, [conversation({ leaf: undefined })]), send(dataDir, [conversation({ leaf: 5 })]),
        send(dataDir, [conversation({ leaf: "x".repeat(201) })]), send(dataDir, [conversation({ sent: undefined })]), send(dataDir, [conversation({ sent: "yes" })]),
        send(dataDir, [{ ...room, roomInfo: { name: "", memberIds: [], bulletin: "" } }]), send(dataDir, [{ ...room, roomInfo: { name: "x".repeat(101), memberIds: [], bulletin: "" } }]),
        send(dataDir, [{ ...room, roomInfo: { name: "r", memberIds: Array(201).fill("a"), bulletin: "" } }]), send(dataDir, [{ ...room, roomInfo: { name: "r", memberIds: [1], bulletin: "" } }]),
        send(dataDir, [{ ...room, roomInfo: { name: "r", memberIds: [], bulletin: "x".repeat(12_001) } }]), send(dataDir, [{ ...room, roomInfo: { name: "r", memberIds: [] } }]),
        send(dataDir, [{ ...room, bot: one }]), send(dataDir, [conversation({ extra: 1 })]), send(dataDir, [conversation({ bot: null })]),
      ];
      for (const body of bodies) {
        const [theirs, ours] = await post(found, OWNER, body);
        assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), JSON.stringify(body)?.slice(0, 100));
      }
      for (const raw of ["{", "", "[1", "nul"]) {
        const [theirs, ours] = await post(found, OWNER, raw);
        assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `raw ${raw}`);
      }
      await unchanged("refused bodies");
    });

    await t.test("what would add a row, a conversation or a room is refused whole, and nothing is written", async () => {
      const refuse = async (label, body) => {
        const [theirs, ours] = await post(found, OWNER, body);
        assert.equal(theirs.status, 200, `${label}: Node takes it`);
        assert.ok(answered(theirs).body.conversations + answered(theirs).body.messages > 0, `${label}: Node adds`);
        assert.equal(ours.status, 501, label);
        assert.match(answered(ours).body.error, /Nothing was changed/);
        const after = await state(found, 1);
        assert.deepEqual(after.db, before[1].db, label);
        assert.deepEqual(after.bots, before[1].bots, label);
        return answered(theirs).body;
      };
      const added = { ...main, rows: [...main.rows, { id: "new-row-1", at: main.rows.at(-1).at + 1, role: "user", kind: "text", text: "new", parentId: main.rows.at(-1).id }], leaf: "new-row-1" };
      const fresh = { ...task, threadId: "fresh-thread", task: { ...task.task, threadId: "fresh-thread" }, rows: [{ id: "fresh-row-1", at: 1, role: "user", kind: "text", text: "x", parentId: null }], leaf: "fresh-row-1", sent: false };
      const newRoom = { room: "made-room", roomInfo: { name: "Made", memberIds: [one], bulletin: "" }, threadId: "made-thread", task: null, rows: [{ id: "made-row-1", at: 1, role: "user", kind: "text", text: "x" }], leaf: "made-row-1", sent: false };
      const theirs = await refuse("a row added to a conversation both have", send(dataDir, [added]));
      assert.equal(theirs.messages, 1);
      assert.equal((await refuse("a conversation this server lacks", send(dataDir, [fresh]))).conversations, 1);
      assert.equal((await refuse("a room this server lacks", send(dataDir, [newRoom]))).messages, 1);
    });
  });
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`every caller is answered as Node answers it, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange, config });
    const { dataDir, list } = await conversations(found);
    const before = await state(found, 1);
    let served = 0;
    const agree = (ours, theirs, label, caller) => {
      const [mine, node] = [view(found.sides[1], ours), view(found.sides[0], theirs)];
      if (caller === "bot-link sign-in") assert.deepEqual([mine.status, mine.body], [node.status, node.body], label);
      else assert.deepEqual(mine, node, label);
    };
    for (const caller of found.who) {
      const again = await post(found, caller, send(dataDir, list));
      agree(again[1], again[0], `${caller} sends it again`, caller);
      const fresh = send(dataDir, [{ ...list[0], threadId: `fresh-${caller.replace(/\W/g, "-")}`, task: { ...(list[0].task ?? { createdAt: 1 }), threadId: `fresh-${caller.replace(/\W/g, "-")}` }, rows: [{ id: `r-${caller.replace(/\W/g, "-")}`, at: 1, role: "user", kind: "text", text: "x", parentId: null }], leaf: null, sent: false }]);
      const [theirs, ours] = await post(found, caller, fresh);
      if (theirs.status === 200) {
        served++;
        assert.equal(ours.status, 501, `${caller}: Node adds, Rust says so in words and writes nothing`);
        assert.match(JSON.parse(ours.bytes.toString()).error, /Nothing was changed/);
      } else agree(ours, theirs, `${caller} sends something new`, caller);
    }
    assert.ok(served > 0, "someone may send");
    assert.deepEqual((await state(found, 1)).db, before.db, "Rust holds what it held");
  });
}

for (const format of [2, 3]) {
  test(`a repeated send is answered the same after a restart and a kill -9, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: NAMES, arrange });
    const ask = async (path = CHATS, method = "GET", body = undefined) => Promise.all([f.live.node, f.live.rust].map((side) => fetch(side.url + path, { method, headers: { ...f.ownerHeaders(side.url), ...(body ? { "content-type": "application/json" } : {}) }, ...(body ? { body } : {}), signal: AbortSignal.timeout(20_000) }).then(async (r) => ({ status: r.status, body: await r.json() }))));
    const [heads] = await ask();
    const list = [];
    for (const head of heads.body.conversations) {
      const [page] = await ask(`${CHATS}/rows?thread=${head.threadId}&after=0`);
      const p = page.body;
      list.push({ ...(p.bot ? { bot: p.bot } : { room: p.room, roomInfo: p.roomInfo }), threadId: p.threadId, task: p.task, rows: p.rows, leaf: p.leaf, sent: true });
    }
    const body = JSON.stringify(send(heads.body.dataDir, list));
    const same = async (label) => {
      const [theirs, ours] = await ask(CHATS, "POST", body);
      assert.deepEqual(ours, theirs, label);
      assert.equal(theirs.status, 200, label);
      assert.deepEqual(theirs.body.accepted.sort(), list.map((entry) => entry.threadId).sort(), label);
    };
    await same("first");
    await same("repeated");
    await f.reboot();
    await same("after a restart");
    f.live.rust.child.kill("SIGKILL");
    await once(f.live.rust.child, "exit");
    f.live.rust.lines.close();
    f.live.rust = await f.startRust(f.live.rust.dir);
    await same("after a kill");
    await f.cross();
    await same("each on the other's folder");
  });
}
