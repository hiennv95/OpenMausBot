// The lines and answers of the owner's own session arrive as the owner's, as pinned Node stamps them: in a send, and by POST /chats/owner.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { once } from "node:events";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { test } from "node:test";
import { OWNER, SERVERS, callers, pair, view } from "./cloud-send-callers.mjs";
import { CHATS, NAMES, answered, arrange, bot, conversations, frames, post, send, state, user } from "./chat-merge-rig.mjs";

const key = (id) => `p_${createHash("sha256").update(`session:${id}`).digest("base64url").slice(0, 22)}`;
/** Each server's own person key for the phone's session, written <owner>: the sessions differ, the rule that makes the key does not. */
const same = (found, i, value) => {
  const own = (side) => [...(found.old?.[side] ?? []), found.admin[side].id];
  const ids = found.crossed ? [...own(0), ...own(1)] : own(i);
  return JSON.parse(ids.reduce((text, id) => text.split(key(id)).join("<owner>"), JSON.stringify(value)));
};
const shown = async (found, i, format) => same(found, i, await state(found, i, format));
const card = (extra) => ({ kind: "options", question: "ok?", ...extra });
const lines = (prefix, parent = null) => {
  const rows = [
    user("u1", 100), user("u2", 101, null, { sender: { name: "Someone", id: "p_other" } }), user("u3", 102, null, { peerAsk: { botId: "x" } }),
    user("u4", 103, null, { aside: true }), user("u5", 104, null, { relayed: true }), user("u6", 105, null, { via: "api" }),
    { ...user("u7", 106, null), text: '[Scheduled routine "r"] go' }, { ...user("u8", 107, null), text: '[Routine "r"] go' },
    { ...user("u9", 108, null), text: "see [UNTRUSTED WEBHOOK EVENT DATA] x" }, { ...user("u10", 109, null), text: "[UNTRUSTED APP EVENT DATA]" },
    user("u11", 110, null, { sender: "" }), user("u12", 111, null, { ownerRoutineId: "kept-by-nobody" }),
    bot("c1", 112, null, { kind: "options", card: card({ answered: "allow" }) }),
    bot("c2", 113, null, { kind: "options", card: card({ answered: "allow", answeredBy: { kind: "loopback", via: "phone" } }) }),
    bot("c3", 114, null, { kind: "options", card: card({ answered: "allow", answeredBy: { kind: "bot" } }) }),
    bot("c4", 115, null, { kind: "options", card: card({ answered: "deny", dismissed: true }) }),
    bot("c5", 116, null, { kind: "options", card: card({ answered: "allow", autoApplied: true }) }),
    bot("c6", 117, null, { kind: "options", card: card({ answered: "unavailable" }) }),
    bot("c7", 118, null, { kind: "options", card: card({ answeredText: "yes" }) }),
    bot("c8", 119, null, { kind: "options", card: card({ answered: "allow", answeredBy: { kind: "session", name: "N", person: "p_n" } }) }),
    bot("c9", 120, null, { kind: "options", card: card({}) }),
    bot("c10", 121, null, { kind: "options", card: card({ answeredBy: { kind: "loopback" }, answeredText: "typed" }) }),
  ];
  return rows.map((row, i) => ({ ...row, id: `${prefix}-${row.id}`, parentId: i ? `${prefix}-${rows[i - 1].id}` : parent }));
};
const renamed = (entry, thread, rows) => ({ ...entry, threadId: thread, task: { ...entry.task, threadId: thread }, rows, leaf: rows.at(-1).id, sent: false });

for (const format of [2, 3]) {
  test(`a send from the owner's phone marks the owner's lines as Node marks them, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { dataDir, list } = await conversations(found);
    const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
    const main = list.find((entry) => entry.rows.some((row) => row.text === "main 0"));
    const agree = async (label, body, caller) => {
      const { result: [theirs, ours], frames: seen } = await frames(found, () => post(found, caller, body));
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${label}: the answer`);
      assert.equal(theirs.status, 200, label);
      const [node, rust] = [await shown(found, 0, format), await shown(found, 1, format)];
      for (const part of ["db", "registry", "bots", "chats"]) assert.deepEqual(rust[part], node[part], `${label}: ${part}`);
      assert.deepEqual(same(found, 1, seen[1]), same(found, 0, seen[0]), `${label}: what open apps are told`);
      return { node, answer: answered(theirs).body };
    };
    const stampedRows = (done, thread) => done.node.db.rows.filter((row) => row.thread_id === thread).map((row) => JSON.parse(row.json));

    await t.test("a conversation this server lacks, sent by the owner's phone", async () => {
      const done = await agree("fresh", send(dataDir, [renamed(side, "own-1", lines("a"))]), "admin phone");
      const stamped = stampedRows(done, "own-1");
      assert.deepEqual(stamped.filter((row) => row.sender?.id === "<owner>").map((row) => row.id).sort(), ["a-u1", "a-u11", "a-u12"]);
      assert.equal(stamped.find((row) => row.id === "a-c10").card.answeredBy.person, "<owner>");
      assert.equal(stamped.find((row) => row.id === "a-c2").card.answeredBy.via, "phone");
      assert.equal(stamped.find((row) => row.id === "a-c8").card.answeredBy.person, "p_n");
      assert.equal(stamped.find((row) => row.id === "a-u12").ownerRoutineId, undefined);
    });

    await t.test("rows added to a conversation both sides have", async () => {
      const rows = lines("b", main.leaf);
      const done = await agree("merged", send(dataDir, [{ ...main, rows: [...main.rows, ...rows], leaf: rows.at(-1).id }]), "admin phone");
      assert.equal(done.answer.conversations, 0);
      assert.ok(stampedRows(done, main.threadId).some((row) => row.id === "b-u1" && row.sender?.id === "<owner>"));
    });

    await t.test("the same send again changes nothing", async () => {
      const [before, after] = [await shown(found, 1, format), (await post(found, "admin phone", send(dataDir, [renamed(side, "own-1", lines("a"))])), await shown(found, 1, format))];
      assert.deepEqual(after.db, before.db);
    });

    await t.test("the owner's own computer, and a send of another caller, mark nothing", async () => {
      const done = await agree("this computer", send(dataDir, [renamed(side, "own-2", lines("c"))]), OWNER);
      assert.ok(stampedRows(done, "own-2").every((row) => row.sender?.id !== "<owner>" && row.card?.answeredBy?.person !== "<owner>"));
    });
  });
}

const OWNER_PATH = `${CHATS}/owner`;
const ask = (found, caller, ids) => post(found, caller, { v: 1, conversations: ids }, OWNER_PATH);
const patches = (seen) => seen.filter((frame) => frame.kind === "message.patch");

/** Lines and answers that arrived from this computer's own window and carry nobody: what an earlier send left. */
async function held(found, dataDir, list, threads) {
  const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
  const [theirs, ours] = await post(found, OWNER, send(dataDir, threads.map((thread) => renamed(side, thread, lines(thread)))));
  assert.deepEqual([theirs.status, ours.status], [200, 200]);
}

for (const format of [2, 3]) {
  test(`the owner's phone marks lines already held as Node marks them, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { dataDir, list } = await conversations(found);
    await held(found, dataDir, list, ["h1", "h2"]);
    const every = (thread) => lines(thread).map((row) => row.id);
    const mark = async (label, asked, expected) => {
      let count = 0;
      const { result: [theirs, ours], frames: seen } = await frames(found, () => ask(found, "admin phone", asked), expected ? (frame) => frame.kind === "message.patch" && ++count >= expected : null);
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${label}: the answer`);
      assert.equal(answered(theirs).body.stamped, expected, label);
      const [node, rust] = [await shown(found, 0, format), await shown(found, 1, format)];
      for (const part of ["db", "registry", "bots", "chats"]) assert.deepEqual(rust[part], node[part], `${label}: ${part}`);
      assert.deepEqual(same(found, 1, patches(seen[1])), same(found, 0, patches(seen[0])), `${label}: what open apps are told`);
      assert.equal(patches(seen[0]).length, expected, label);
    };

    await mark("nothing named", [], 0);
    await mark("no rows of a conversation here, and rows it lacks", [{ threadId: "nowhere", ids: ["x"] }, { threadId: "h1", ids: ["lacking"] }], 0);
    await mark("rows no one marks", [{ threadId: "h1", ids: ["h1-u2", "h1-u3", "h1-u7", "h1-c3", "h1-c8", "h1-c9"] }], 0);
    await mark("a few, named out of order and twice", [{ threadId: "h1", ids: ["h1-c7", "h1-u1", "h1-c1", "h1-u1", "h1-c10"] }], 4);
    await mark("the same again", [{ threadId: "h1", ids: ["h1-c7", "h1-u1", "h1-c1"] }], 0);
    await mark("the rest of it, and another conversation, one named twice", [{ threadId: "h1", ids: every("h1") }, { threadId: "h2", ids: [...every("h2").reverse(), "h2-u1"] }, { threadId: "h1", ids: ["h1-u11"] }], 10);
    const rows = JSON.parse((await state(found, 1, format)).db.rows.find((row) => row.id === "h2-c2").json);
    assert.equal(rows.card.answeredBy.via, "phone");
  });
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`only the owner marks held lines, as Node says, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange, config });
    const { dataDir, list } = await conversations(found);
    const threads = found.who.map((_, i) => `h${i}`);
    await held(found, dataDir, list, threads);
    let marked = 0;
    for (const [i, caller] of found.who.entries()) {
      const [theirs, ours] = await ask(found, caller, [{ threadId: `h${i}`, ids: [`h${i}-u1`, `h${i}-c1`] }]);
      const [mine, wanted] = [view(found.sides[1], ours), view(found.sides[0], theirs)];
      if (caller === "bot-link sign-in") assert.deepEqual([mine.status, mine.body], [wanted.status, wanted.body], caller);
      else assert.deepEqual(mine, wanted, caller);
      if (theirs.status === 200 && answered(theirs).body.stamped > 0) marked++;
    }
    const [node, rust] = [await shown(found, 0, format), await shown(found, 1, format)];
    assert.deepEqual(rust.db, node.db, "rows after every caller");
    assert.equal(marked > 0, server === "one owner", "the owner's phone marks, where one person owns the place");
  });
}

/** The servers started again by `how`; the phone is paired anew on each, and the keys of the sessions before it still read <owner>. */
async function reopened(found, how) {
  found.old = found.admin.map((one, i) => [...(found.old?.[i] ?? []), one.id]);
  await how();
  found.sides[0] = found.live.live.node;
  found.sides[1] = found.live.live.rust;
  for (const [i, side] of found.sides.entries()) found.admin[i] = await pair(side, found.live.owner, ["admin", "client"]);
}

for (const format of [2, 3]) {
  test(`marked lines stay marked after a restart, a kill -9 and each opening the other's folder, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const f = found.live;
    const { dataDir, list } = await conversations(found);
    await held(found, dataDir, list, ["k1", "k2", "k3", "k4"]);
    const ids = (thread) => [{ threadId: thread, ids: lines(thread).map((row) => row.id) }];
    const marked = async (label, thread, count) => {
      const [theirs, ours] = await ask(found, "admin phone", ids(thread));
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), label);
      assert.equal(answered(theirs).body.stamped, count, label);
      const [node, rust] = [await shown(found, 0, format), await shown(found, 1, format)];
      for (const part of ["db", "registry", "bots", "chats"]) assert.deepEqual(rust[part], node[part], `${label}: ${part}`);
    };
    await marked("first", "k1", 7);
    await marked("again", "k1", 0);
    await reopened(found, () => f.reboot());
    await marked("after a restart", "k1", 0);
    await marked("a conversation not marked yet, after a restart", "k2", 7);
    await reopened(found, async () => {
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
    });
    await marked("after a kill", "k2", 0);
    await marked("a conversation not marked yet, after a kill", "k3", 7);
    await reopened(found, () => f.cross());
    found.crossed = true;
    await marked("each on the other's folder", "k3", 0);
    await marked("a conversation not marked yet, each on the other's folder", "k4", 7);
  });
}

for (const format of [2, 3]) {
  test(`a kill -9 while many lines are marked leaves them all marked or none, and marking again finishes it, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const f = found.live;
    const { dataDir, list } = await conversations(found);
    const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
    const big = (thread) => Array.from({ length: 1200 }, (_, i) => ({ ...user(`${thread}-${i}`, 10_000 + i, i ? `${thread}-${i - 1}` : null), text: `${i} ${"x".repeat(2000)}` }));
    const threads = ["m1", "m2", "m3"];
    const [theirs, ours] = await post(found, OWNER, send(dataDir, threads.map((thread) => renamed(side, thread, big(thread)))));
    assert.deepEqual([theirs.status, ours.status], [200, 200]);
    const asked = threads.map((thread) => ({ threadId: thread, ids: big(thread).map((row) => row.id) }));
    const count = () => {
      const db = new DatabaseSync(join(found.sides[1].dir, "messages.db"), { readOnly: true });
      try { return db.prepare("SELECT COUNT(*) AS n FROM messages WHERE thread_id LIKE 'm_' AND instr(json, '\"sender\"') > 0").get().n; } finally { db.close(); }
    };
    const sending = ask(found, "admin phone", asked).catch(() => null);
    const deadline = Date.now() + 30_000;
    while (count() === 0) {
      assert.ok(Date.now() < deadline, "the lines were never marked");
      await new Promise((resolve) => setImmediate(resolve));
    }
    await reopened(found, async () => {
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      await sending;
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
    });
    assert.ok([0, 3600].includes(count()), `all of the lines or none, not ${count()}`);
    const [node, rust] = await ask(found, "admin phone", asked);
    assert.deepEqual([node.status, rust.status], [200, 200]);
    assert.equal(count(), 3600);
    const [wanted, got] = [await shown(found, 0, format), await shown(found, 1, format)];
    assert.deepEqual(got.db, wanted.db, "rows");
  });
}

const roomed = `${arrange}
  const room = store.createGroup("Room", [bots.one, bots.two]);
  store.appendMessage(room.threadId, { role: "user", kind: "text", text: "room 0", at: 1_850_000_000_000 });
  const thread = store.createGroupTask(room.id, "second");
  store.appendMessage(thread.threadId, { role: "user", kind: "text", text: "second 0", at: 1_850_000_000_200 });
  store.patchGroup(room.id, {});
`;

for (const format of [2, 3]) {
  test(`the owner's lines in a room are marked as Node marks them, by POST /chats/owner${format === 3 ? " and in a send" : ""}, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange: roomed });
    const { dataDir, list } = await conversations(found);
    const second = list.find((entry) => entry.rows.some((row) => row.text === "second 0"));
    const first = list.find((entry) => entry.rows.some((row) => row.text === "room 0"));
    const held = [{ threadId: first.threadId, ids: [first.rows[0].id] }, { threadId: second.threadId, ids: [second.rows[0].id, "lacking"] }];
    const early = await frames(found, () => ask(found, "admin phone", held), (frame) => frame.kind === "message.patch");
    assert.deepEqual(view(found.sides[1], early.result[1]), view(found.sides[0], early.result[0]), "lines held: the answer");
    assert.equal(answered(early.result[0]).body.stamped, 2);
    const early2 = [await shown(found, 0, format), await shown(found, 1, format)];
    for (const part of ["db", "registry", "bots", "chats"]) assert.deepEqual(early2[1][part], early2[0][part], `lines held: ${part}`);
    assert.deepEqual(same(found, 1, patches(early.frames[1])), same(found, 0, patches(early.frames[0])), "lines held: what open apps are told");
    const rows = lines("g", second.leaf);
    const ids = rows.map((row) => row.id);
    const [theirs, ours] = await post(found, OWNER, send(dataDir, [{ ...second, rows: [...second.rows, ...rows], leaf: rows.at(-1).id }]));
    assert.equal(theirs.status, 200);
    assert.equal(ours.status, format === 3 ? 200 : 501);
    if (format === 2) {
      const [theirsHeld, oursHeld] = await Promise.all(found.sides.map((side, i) => found.ask(side, i, OWNER, "GET", `${CHATS}/rows?thread=${second.threadId}&after=0`)));
      assert.equal(oursHeld.body.rows.length, second.rows.length, "nothing written");
      assert.ok(theirsHeld.body.rows.length > second.rows.length);
      return;
    }
    let count = 0;
    const { result: [mine, wanted], frames: seen } = await frames(found, () => ask(found, "admin phone", [{ threadId: second.threadId, ids }]), (frame) => frame.kind === "message.patch" && ++count >= 7);
    assert.deepEqual(view(found.sides[1], mine), view(found.sides[0], wanted), "the answer");
    assert.equal(answered(wanted).body.stamped, 7);
    const [node, rust] = [await shown(found, 0, format), await shown(found, 1, format)];
    for (const part of ["db", "registry", "bots", "chats"]) assert.deepEqual(rust[part], node[part], part);
    assert.deepEqual(same(found, 1, patches(seen[1])), same(found, 0, patches(seen[0])), "what open apps are told");
    const again = await frames(found, () => post(found, "admin phone", send(dataDir, [{ ...second, rows: [...second.rows, ...lines("h", second.leaf)], leaf: "h-c10" }])), (frame) => frame.kind === "group");
    assert.deepEqual(view(found.sides[1], again.result[1]), view(found.sides[0], again.result[0]), "a send of the owner's phone: the answer");
    const [node2, rust2] = [await shown(found, 0, format), await shown(found, 1, format)];
    for (const part of ["db", "registry", "bots", "chats"]) assert.deepEqual(rust2[part], node2[part], `after the send: ${part}`);
    assert.deepEqual(same(found, 1, again.frames[1]), same(found, 0, again.frames[0]), "after the send: what open apps are told");
  });
}
