import assert from "node:assert/strict";
import { once } from "node:events";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { test } from "node:test";
import { OWNER, SERVERS, callers, dirless, fetchBoth, same, view } from "./cloud-send-callers.mjs";
import { fixture } from "./bot-move-rest-harness.mjs";

const arrange = `
  const main = store.bot(bots.one).threadId;
  store.appendMessage(main, { role: "user", kind: "text", text: "main 0", at: 1000 });
  store.appendMessage(main, { role: "bot", kind: "text", text: "main 1", at: 2000 });
  store.appendMessage(main, { role: "user", kind: "text", text: "main 2", at: 3000 });
  const side = store.createTask(bots.one, "side");
  store.appendMessage(side.threadId, { role: "user", kind: "text", text: "side 0", at: 1500 });
  store.appendMessage(side.threadId, { role: "bot", kind: "text", text: "side 1", at: 2500 });
  const other = store.createTask(bots.two, "other");
  store.appendMessage(other.threadId, { role: "user", kind: "text", text: "other 0", at: 1700 });
`;
const NAMES = ["one", "two"];
const CHATS = "/api/cloud-send/chats";
const send = (dataDir, list) => ({ v: 1, dataDir, conversations: list });
const post = (found, caller, body) => fetchBoth(found, caller, "POST", CHATS, typeof body === "string" ? body : JSON.stringify(body));
const answered = (one) => ({ status: one.status, body: JSON.parse(one.bytes.toString()) });

const dump = (side) => {
  const db = new DatabaseSync(join(side.dir, "messages.db"), { readOnly: true });
  try {
    return {
      rows: db.prepare("SELECT rowid, thread_id, id, at, role, kind, text, json, search_text FROM messages ORDER BY rowid").all().map((row) => ({ ...row })),
      leaves: db.prepare("SELECT * FROM thread_state ORDER BY thread_id").all().map((row) => ({ ...row })),
    };
  } finally { db.close(); }
};
const state = async (found, i) => {
  const { cursor: _cursor, ...bots } = (await found.ask(found.sides[i], i, OWNER, "GET", "/api/bots?messages=0")).body;
  return dirless(found.sides[i], { db: dump(found.sides[i]), bots, chats: (await found.ask(found.sides[i], i, OWNER, "GET", CHATS)).body });
};
const rowsOf = async (found, i, thread) => dirless(found.sides[i], (await found.ask(found.sides[i], i, OWNER, "GET", `/api/threads/${thread}/messages`)).body);

async function conversations(found) {
  const listed = (await same(found, OWNER, "GET", CHATS)).body;
  const out = [];
  for (const head of listed.conversations) {
    const page = (await same(found, OWNER, "GET", `${CHATS}/rows?thread=${head.threadId}&after=0`)).body;
    out.push({ ...(page.bot ? { bot: page.bot } : { room: page.room, roomInfo: page.roomInfo }), threadId: page.threadId, task: page.task, rows: page.rows, leaf: page.leaf, sent: true });
  }
  return { dataDir: listed.dataDir, list: out };
}

const quiet = (frame) => !["hello", "ping"].includes(frame.kind);
async function frames(found, run) {
  const streams = found.live.live.streams;
  for (const stream of streams) stream.frames.length = 0;
  const result = await run();
  const bot = (frame) => frame.kind === "bot";
  await Promise.all(streams.map((stream) => stream.until(bot, 10_000)));
  return { result, frames: streams.map((stream, i) => dirless(found.sides[i], stream.frames.filter(quiet).map(({ seq: _seq, ...frame }) => frame))) };
}

const user = (id, at, parentId, extra = {}) => ({ id, at, role: "user", kind: "text", text: `line ${id}`, parentId, ...extra });
const bot = (id, at, parentId, extra = {}) => ({ id, at, role: "bot", kind: "text", text: `answer ${id}`, parentId, ...extra });

for (const format of [2, 3]) {
  test(`rows a send adds to a conversation both have are added as Node adds them, on format ${format}`, { skip: process.platform === "win32", timeout: 1_200_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { dataDir, list } = await conversations(found);
    const main = list.find((entry) => entry.rows.some((row) => row.text === "main 0"));
    const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
    const last = main.rows.at(-1);

    const agree = async (label, body, caller = OWNER, { frameKind = true } = {}) => {
      const { result: [theirs, ours], frames: seen } = await frames(found, () => post(found, caller, body));
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${label}: the answer`);
      assert.equal(theirs.status, 200, label);
      const [node, rust] = [await state(found, 0), await state(found, 1)];
      assert.deepEqual(rust.db, node.db, `${label}: rows and leaves`);
      assert.deepEqual(rust.bots, node.bots, `${label}: bots`);
      assert.deepEqual(rust.chats, node.chats, `${label}: listing`);
      if (frameKind) assert.deepEqual(seen[1], seen[0], `${label}: what open apps are told`);
      return { answer: answered(theirs).body, node, rust };
    };

    await t.test("a line and its answer after the newest row join the end", async () => {
      const added = [user("add-1", last.at + 100, last.id), bot("add-2", last.at + 200, "add-1")];
      const done = await agree("continue", send(dataDir, [{ ...main, rows: [...main.rows, ...added], leaf: "add-2" }]));
      assert.equal(done.answer.messages, 2);
      assert.equal(done.rust.db.rows.filter((row) => row.id.startsWith("add-")).length, 2);
      const [theirs, ours] = [await rowsOf(found, 0, main.threadId), await rowsOf(found, 1, main.threadId)];
      assert.deepEqual(ours, theirs, "the conversation as an app reads it");
    });

    await t.test("the same send again adds nothing", async () => {
      const before = await state(found, 1);
      const added = [user("add-1", last.at + 100, last.id), bot("add-2", last.at + 200, "add-1")];
      const [theirs, ours] = await post(found, OWNER, send(dataDir, [{ ...main, rows: [...main.rows, ...added], leaf: "add-2" }]));
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs));
      assert.deepEqual(answered(theirs).body, { conversations: 0, messages: 0, accepted: [main.threadId], waiting: [], removed: [] });
      assert.deepEqual(await state(found, 1), before);
    });

    await t.test("a line written between two held ones is placed among them and the rows after it are relinked", async () => {
      const first = main.rows[0];
      const inserted = [user("mid-1", main.rows[1].at, first.id), bot("mid-2", main.rows[1].at, "mid-1")];
      await agree("between", send(dataDir, [{ ...side, rows: side.rows, leaf: side.leaf }, { ...main, rows: [first, ...inserted], leaf: "mid-2" }]));
    });

    await t.test("a line that continues a branch this server is not showing is kept but not shown", async () => {
      const done = await agree("unshown branch", send(dataDir, [{ ...side, rows: [...side.rows, user("lost-1", 9000, "no-such-row")], leaf: "lost-1" }]));
      assert.equal(done.answer.messages, 1);
    });

    await t.test("a row keeps the order of its keys, and drops the tag of a routine's owner", async () => {
      const row = { at: 9100, id: "keys-1", ownerRoutineId: "r-1", role: "bot", kind: "text", text: "keys", parentId: side.rows.at(-1).id, cost: 0.5, tokens: { in: 3, out: 4 }, note: "caf\u00e9 \u{1F600} \u2028 <b>" };
      await agree("keys", send(dataDir, [{ ...side, rows: [...side.rows, row], leaf: "keys-1" }]));
    });

    await t.test("a bot's turn that completes moves its conversation to the top, as a line does", async () => {
      const finished = bot("top-1", 9200, "keys-1", { turnId: "turn-1", turnTerminal: true, turnCompletedAt: 9300 });
      const working = bot("top-2", 9400, "top-1", { turnId: "turn-2" });
      await agree("order", send(dataDir, [{ ...side, rows: [...side.rows, finished, working], leaf: "top-2" }]));
    });

    await t.test("an attachment a row names in its fields comes under this server's own folder", async () => {
      const name = "0123456789abcdef.png";
      const files = { attachments: [{ path: `${dataDir}/attachments/${name}`, name, mime: "image/png", kind: "image" }], card: { kind: "x", localPath: `${dataDir}/attachments/${name}`, other: `${dataDir}-other/${name}` } };
      await agree("attachments", send(dataDir, [{ ...side, rows: [...side.rows, user("att-1", 9500, "top-2", files)], leaf: "att-1" }]));
    });
  });
}

for (const format of [2, 3]) {
  test(`what this server cannot add as Node does is refused in words and nothing is written, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { dataDir, list } = await conversations(found);
    const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
    const last = side.rows.at(-1);
    const refused = async (label, caller, row, why, task = side.task) => {
      const before = await state(found, 1);
      const [theirs, ours] = await post(found, caller, send(dataDir, [{ ...side, task, rows: [...side.rows, row], leaf: row.id }]));
      assert.equal(theirs.status, 200, `${label}: Node adds`);
      assert.equal(ours.status, 501, label);
      assert.match(answered(ours).body.error, why, label);
      assert.deepEqual(await state(found, 1), before, `${label}: nothing written`);
    };
    await t.test("what is not the owner's line is added whoever sends it", async () => {
      const { result: [theirs, ours] } = await frames(found, () => post(found, "admin phone", send(dataDir, [{ ...side, rows: [...side.rows, bot("answer-1", 9004, last.id)], leaf: "answer-1" }])));
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs));
      assert.equal(theirs.status, 200);
      const [node, rust] = [await state(found, 0), await state(found, 1)];
      assert.deepEqual(rust.db, node.db);
      assert.deepEqual(rust.bots, node.bots);
    });
    await t.test("rows Node adds that this server cannot yet", async () => {
      await refused("a time that is not whole", OWNER, user("odd-1", 9000.5, last.id), /not whole numbers/);
      await refused("tags in the text", OWNER, user("tag-1", 9001, last.id, { text: `<attached-image path="${dataDir}/attachments/abc.png">` }), /Markdown/);
      await refused("a task with outside guests", OWNER, user("out-1", 9002, last.id), /outside guests/, { ...side.task, outside: true });
      await refused("the owner's own line, sent by the owner's phone", "admin phone", user("own-1", 9003, last.id), /owner wrote/);
    });
  });
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`every caller is answered as Node answers it when it sends a bot's line, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange, config });
    const { dataDir, list } = await conversations(found);
    const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
    let parent = side.rows.at(-1);
    let added = 0;
    for (const caller of found.who) {
      const id = `caller-${caller.replace(/\W/g, "-")}`;
      const row = bot(id, parent.at + 10, parent.id);
      const [theirs, ours] = await post(found, caller, send(dataDir, [{ ...side, rows: [...side.rows, row], leaf: id }]));
      const [mine, wanted] = [view(found.sides[1], ours), view(found.sides[0], theirs)];
      if (caller === "bot-link sign-in") assert.deepEqual([mine.status, mine.body], [wanted.status, wanted.body], caller);
      else assert.deepEqual(mine, wanted, caller);
      if (theirs.status !== 200) continue;
      added++;
      parent = row;
      const [node, rust] = [await state(found, 0), await state(found, 1)];
      assert.deepEqual(rust.db, node.db, `${caller}: rows`);
      assert.deepEqual(rust.bots, node.bots, `${caller}: bots`);
    }
    assert.ok(added > 0, "someone may send");
  });
}

for (const format of [2, 3]) {
  test(`a send that added rows is whole after a restart, a kill -9 and each opening the other's folder, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: NAMES, arrange });
    const ask = async (path, method = "GET", body = undefined) => Promise.all([f.live.node, f.live.rust].map((side) => fetch(side.url + path, { method, headers: { ...f.ownerHeaders(side.url), ...(body ? { "content-type": "application/json" } : {}) }, ...(body ? { body } : {}), signal: AbortSignal.timeout(20_000) }).then(async (r) => ({ status: r.status, body: await r.json() }))));
    const [heads] = await ask(CHATS);
    const list = [];
    for (const head of heads.body.conversations) {
      const [page] = await ask(`${CHATS}/rows?thread=${head.threadId}&after=0`);
      const p = page.body;
      list.push({ ...(p.bot ? { bot: p.bot } : { room: p.room, roomInfo: p.roomInfo }), threadId: p.threadId, task: p.task, rows: p.rows, leaf: p.leaf, sent: true });
    }
    const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
    const last = side.rows.at(-1);
    const body = JSON.stringify(send(heads.body.dataDir, [{ ...side, rows: [...side.rows, user("keep-1", last.at + 5, last.id), bot("keep-2", last.at + 6, "keep-1")], leaf: "keep-2" }]));
    const held = async (label) => {
      const [theirs, ours] = await ask(`/api/threads/${side.threadId}/messages`);
      assert.deepEqual(dirless(f.live.rust, ours.body), dirless(f.live.node, theirs.body), label);
      assert.ok(ours.body.messages?.some?.((row) => row.id === "keep-2") ?? JSON.stringify(ours.body).includes("keep-2"), `${label}: the rows are there`);
    };
    const [theirs, ours] = await ask(CHATS, "POST", body);
    assert.deepEqual(ours.body, theirs.body);
    assert.equal(theirs.status, 200);
    assert.equal(theirs.body.messages, 2);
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
    const last2 = await ask(CHATS, "POST", body);
    assert.deepEqual(last2[1], last2[0], "again on the other's folder");
  });
}
