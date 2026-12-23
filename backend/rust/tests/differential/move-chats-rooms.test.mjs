// Rows a send adds to a room's conversation both sides have: as pinned Node adds them, and the room told as Node tells it.
import assert from "node:assert/strict";
import { once } from "node:events";
import { test } from "node:test";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { OWNER, SERVERS, callers, pair, view } from "./cloud-send-callers.mjs";
import { NAMES, answered, arrange as seeded, bot, conversations, frames, post, rowsOf, send, state, user } from "./chat-merge-rig.mjs";

const arrange = `${seeded}
  const room = store.createGroup("Room", [bots.one, bots.two]);
  store.appendMessage(room.threadId, { role: "user", kind: "text", text: "room 0", at: 1_850_000_000_000 });
  store.appendMessage(room.threadId, { role: "bot", kind: "text", text: "room 1", at: 1_850_000_000_100 });
  const thread = store.createGroupTask(room.id, "second");
  store.appendMessage(thread.threadId, { role: "user", kind: "text", text: "second 0", at: 1_850_000_000_200 });
  store.appendMessage(thread.threadId, { role: "bot", kind: "text", text: "second 1", at: 1_850_000_000_300 });
  store.patchGroup(room.id, {});
`;
const FUTURE = 1_900_000_000_000;
/** The person key each server gives the phone's session differs; the rule that makes it does not. */
const unkeyed = (value) => JSON.parse(JSON.stringify(value).replace(/p_[\w-]{22}/g, "<owner>"));

for (const format of [3]) {
  test(`rows a send adds to a room's conversation are added as Node adds them, on format ${format}`, { skip: process.platform === "win32", timeout: 1_200_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { dataDir, list } = await conversations(found);
    const first = list.find((entry) => entry.rows.some((row) => row.text === "room 0"));
    const second = list.find((entry) => entry.rows.some((row) => row.text === "second 0"));
    assert.ok(first.room && second.room);

    const agree = async (label, body, { caller = OWNER, told = true } = {}) => {
      const { result: [theirs, ours], frames: seen } = await frames(found, () => post(found, caller, body), told ? (frame) => frame.kind === "group" : null);
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${label}: the answer`);
      assert.equal(theirs.status, 200, label);
      const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
      assert.deepEqual(rust.db, node.db, `${label}: rows and leaves`);
      assert.deepEqual(rust.registry, node.registry, `${label}: the records`);
      assert.deepEqual(rust.bots, node.bots, `${label}: bots and rooms`);
      assert.deepEqual(rust.chats, node.chats, `${label}: listing`);
      if (told) assert.deepEqual(seen[1], seen[0], `${label}: what open apps are told`);
      return { answer: answered(theirs).body, node, rust };
    };
    const tail = (entry) => entry.rows.at(-1);

    await t.test("a line and its answer after the newest row join the end of the thread a room shows", async () => {
      const added = [user("add-1", FUTURE, tail(second).id), bot("add-2", FUTURE + 1, "add-1")];
      const done = await agree("shown", send(dataDir, [{ ...second, rows: [...second.rows, ...added], leaf: "add-2" }]));
      assert.equal(done.answer.messages, 2);
      assert.deepEqual(await rowsOf(found, 1, second.threadId), await rowsOf(found, 0, second.threadId), "as an app reads it");
    });

    await t.test("the same send again adds nothing", async () => {
      const before = await state(found, 1, format);
      const added = [user("add-1", FUTURE, tail(second).id), bot("add-2", FUTURE + 1, "add-1")];
      const [theirs, ours] = await post(found, OWNER, send(dataDir, [{ ...second, rows: [...second.rows, ...added], leaf: "add-2" }]));
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs));
      assert.deepEqual(answered(theirs).body.messages, 0);
      assert.deepEqual(await state(found, 1, format), before);
    });

    await t.test("a thread the room does not show, and rows older than its newest", async () => {
      await agree("other thread", send(dataDir, [{ ...first, rows: [...first.rows, user("old-1", 5, tail(first).id)], leaf: "old-1" }]));
      await agree("newer", send(dataDir, [{ ...first, rows: [...first.rows, bot("new-1", FUTURE + 5, "old-1", { turnId: "t-1", turnTerminal: true, turnCompletedAt: FUTURE + 6 })], leaf: "new-1" }]));
    });

    await t.test("a line written between two held ones is placed among them and the rows after it are relinked", async () => {
      const head = second.rows[0];
      await agree("between", send(dataDir, [{ ...second, rows: [head, user("mid-1", second.rows[1].at, head.id), bot("mid-2", second.rows[1].at, "mid-1")], leaf: "mid-2" }]));
    });

    await t.test("a row keeps the order of its keys, and drops the tag of a routine's owner", async () => {
      const row = { at: FUTURE + 9, id: "keys-1", ownerRoutineId: "r-1", role: "bot", kind: "text", text: "keys", parentId: "mid-2", cost: 0.5, note: "caf\u00e9 <b>" };
      await agree("keys", send(dataDir, [{ ...second, rows: [...second.rows, row], leaf: "keys-1" }]));
    });

    await t.test("two conversations of one room in one send", async () => {
      await agree("both", send(dataDir, [{ ...first, rows: [...first.rows, user("b-1", FUTURE + 20, tail(first).id)], leaf: "b-1" }, { ...second, rows: [...second.rows, user("b-2", FUTURE + 21, tail(second).id)], leaf: "b-2" }]));
    });
  });
}

for (const format of [2]) {
  test(`rows for a room's conversation are refused in words and nothing is written where the folder keeps no thread rows, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { dataDir, list } = await conversations(found);
    const second = list.find((entry) => entry.rows.some((row) => row.text === "second 0"));
    const before = await state(found, 1, format);
    const [theirs, ours] = await post(found, OWNER, send(dataDir, [{ ...second, rows: [...second.rows, user("n-1", FUTURE, second.leaf)], leaf: "n-1" }]));
    assert.equal(theirs.status, 200);
    assert.equal(ours.status, 501);
    assert.match(answered(ours).body.error, /room.*Nothing was changed/);
    assert.deepEqual(await state(found, 1, format), before);
  });
}

for (const [server, config] of Object.entries(SERVERS)) {
  test(`every caller sends rows into a room as Node says, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, 3, { names: NAMES, arrange, config });
    const { dataDir, list } = await conversations(found);
    const second = list.find((entry) => entry.rows.some((row) => row.text === "second 0"));
    let parent = second.leaf;
    for (const [i, caller] of found.who.entries()) {
      const row = user(`c-${i}`, FUTURE + i, parent);
      const [theirs, ours] = await post(found, caller, send(dataDir, [{ ...second, rows: [...second.rows, row], leaf: row.id }]));
      const [mine, wanted] = [view(found.sides[1], ours), view(found.sides[0], theirs)];
      if (caller === "bot-link sign-in") assert.deepEqual([mine.status, mine.body], [wanted.status, wanted.body], caller);
      else assert.deepEqual(mine, wanted, caller);
      if (theirs.status === 200) parent = row.id;
    }
    const [node, rust] = [await state(found, 0, 3), await state(found, 1, 3)];
    for (const part of ["db", "registry", "bots", "chats"]) assert.deepEqual(unkeyed(rust[part]), unkeyed(node[part]), part);
  });
}

async function reopened(found, how) {
  await how();
  found.sides[0] = found.live.live.node;
  found.sides[1] = found.live.live.rust;
  for (const [i, side] of found.sides.entries()) found.admin[i] = await pair(side, found.live.owner, ["admin", "client"]);
}

test("a room's rows stay after a restart, a kill -9 and each opening the other's folder", { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
  const found = await callers(t, 3, { names: NAMES, arrange });
  const f = found.live;
  const { dataDir, list } = await conversations(found);
  const second = list.find((entry) => entry.rows.some((row) => row.text === "second 0"));
  let rows = [...second.rows], parent = second.leaf, n = 0;
  const added = async (label, count) => {
    const fresh = Array.from({ length: count }, () => { const row = user(`r-${n}`, FUTURE + 100 + n, parent); n += 1; parent = row.id; return row; });
    rows = [...rows, ...fresh];
    const [theirs, ours] = await post(found, OWNER, send(dataDir, [{ ...second, rows, leaf: parent }]));
    assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), label);
    assert.equal(answered(theirs).body.messages, count, label);
    const [node, rust] = [await state(found, 0, 3), await state(found, 1, 3)];
    for (const part of ["db", "registry", "bots", "chats"]) assert.deepEqual(rust[part], node[part], `${label}: ${part}`);
  };
  await added("first", 2);
  await added("again", 0);
  await reopened(found, () => f.reboot());
  await added("after a restart", 1);
  await reopened(found, async () => {
    f.live.rust.child.kill("SIGKILL");
    await once(f.live.rust.child, "exit");
    f.live.rust.lines.close();
    f.live.rust = await f.startRust(f.live.rust.dir);
  });
  await added("after a kill", 1);
  await reopened(found, () => f.cross());
  await added("each on the other's folder", 1);
});

test("a kill -9 while a send's conversations are added leaves each whole, and sending again finishes it", { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
  const found = await callers(t, 3, { names: NAMES, arrange });
  const f = found.live;
  const { dataDir, list } = await conversations(found);
  const rooms = list.filter((entry) => entry.room);
  const many = (entry, i) => {
    let parent = entry.leaf;
    const rows = Array.from({ length: 40 }, (_, k) => { const row = user(`k-${i}-${k}`, FUTURE + 1000 * i + k, parent); parent = row.id; return row; });
    return { ...entry, rows: [...entry.rows, ...rows], leaf: parent };
  };
  const body = send(dataDir, [...rooms, ...list.filter((entry) => !entry.room)].map(many));
  const held = () => {
    const db = new DatabaseSync(join(found.sides[1].dir, "messages.db"), { readOnly: true });
    try { return db.prepare("SELECT count(*) AS n FROM messages WHERE id LIKE 'k-%'").get().n; } finally { db.close(); }
  };
  const sending = post(found, OWNER, body).catch(() => null);
  const deadline = Date.now() + 30_000;
  while (held() === 0) {
    assert.ok(Date.now() < deadline, "no row was added");
    await new Promise((resolve) => setImmediate(resolve));
  }
  await reopened(found, async () => {
    f.live.rust.child.kill("SIGKILL");
    await once(f.live.rust.child, "exit");
    await sending;
    f.live.rust.lines.close();
    f.live.rust = await f.startRust(f.live.rust.dir);
  });
  const [theirs, ours] = await post(found, OWNER, body);
  assert.deepEqual([theirs.status, ours.status], [200, 200]);
  const [node, rust] = [await state(found, 0, 3), await state(found, 1, 3)];
  assert.deepEqual(rust.db.rows.map((row) => row.id).sort(), node.db.rows.map((row) => row.id).sort(), "the same rows");
  assert.deepEqual(rust.registry, node.registry);
  assert.deepEqual(rust.bots, node.bots);
});
