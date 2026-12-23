import assert from "node:assert/strict";
import { mkdir, mkdtemp, rename, rm, symlink, truncate, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { test } from "node:test";
import { callers, dirless, SERVERS, whole } from "./cloud-send-callers.mjs";

const BIG = 1_800_000;
const HUGE = 2_500_000;
const arrange = `
  const main = store.bot(bots.one).threadId;
  for (let i = 0; i < 650; i++) store.appendMessage(main, { role: i % 2 ? "bot" : "user", kind: "text", text: "main " + i });
  const side = store.createTask(bots.one, "side");
  store.appendMessage(side.threadId, { role: "user", kind: "text", text: "side one" });
  store.createTask(bots.one, "huge first row");
  const room = store.createGroup("Room", [bots.one, bots.two]);
  store.appendMessage(room.threadId, { role: "user", kind: "text", text: "room one" });
  store.appendMessage(room.threadId, { role: "bot", kind: "text", text: "room two", from: { botId: bots.one } });
  const thread = store.createGroupTask(room.id, "room thread");
  store.appendMessage(thread.threadId, { role: "user", kind: "text", text: "in the room thread" });
  store.createGroup("Quiet room", [bots.two]);
  store.createGroup("Direct", [bots.one, bots.two], true);
`;
const NAMES = ["one", "two"];
const OWNER = "owner";
const opened = (side) => new DatabaseSync(join(side.dir, "messages.db"));
const sql = (found, text, ...values) => found.sides.map((side) => { const db = opened(side); try { return db.prepare(text).all(...values); } finally { db.close(); } });
const fetchBoth = (found, caller, method, path, body) => Promise.all(found.sides.map((side, i) => whole(side, found.headers(caller, i), method, path, body)));

/** Rows stored after the servers started: Rust's start refuses a workspace holding a row this large, and a move reads them as stored. */
function insert(found, thread, rows, forSide = () => ({})) {
  const text = "INSERT INTO messages (thread_id, id, at, role, kind, text, json, search_text) VALUES (?, ?, ?, ?, ?, ?, ?, ?)";
  for (const [index, side] of found.sides.entries()) {
    const db = opened(side);
    try {
      for (const row of rows.map((one) => ({ ...one, ...forSide(index, one) }))) {
        const message = { id: row.id, at: row.at, role: row.role ?? "bot", kind: "text", text: row.text, ...(row.parentId === undefined ? {} : { parentId: row.parentId }), ...row.extra };
        db.prepare(text).run(thread, row.id, row.at, message.role, "text", row.text, JSON.stringify(message), "");
      }
    } finally { db.close(); }
  }
}

async function threads(found) {
  const bots = await found.ask(found.sides[0], 0, OWNER, "GET", "/api/bots?messages=0");
  const tasks = bots.body.bots.find((entry) => entry.id === found.live.ids.one).tasks;
  return { side: tasks.find((task) => task.title === "side").threadId, huge: tasks.find((task) => task.title === "huge first row").threadId };
}

/** An answer as the parts that must agree: status, the headers a client acts on, and the body. */
function view(side, answer) {
  const json = answer.headers["content-type"]?.includes("json");
  const headers = json ? { ...answer.headers, "content-length": null } : answer.headers;
  return { status: answer.status, headers, body: dirless(side, json && answer.bytes.length ? JSON.parse(answer.bytes.toString()) : answer.bytes.toString("base64")) };
}

async function same(found, caller, method, path, body) {
  const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
  assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${caller} ${method} ${path}`);
  return { status: theirs.status, body: view(found.sides[0], theirs).body, bytes: theirs.bytes };
}

const start = (t, format, config = () => ({})) => callers(t, format, { names: NAMES, arrange, config });

const AT = 1_700_000_000_000;
const ROWS = "/api/cloud-send/chats/rows";
const mainThread = async (found) => {
  for (const entry of (await same(found, OWNER, "GET", `/api/cloud-send/chats?bot=${found.live.ids.one}`)).body.conversations) {
    if ((await same(found, OWNER, "GET", `/api/cloud-send/chats/ids?thread=${entry.threadId}`)).body.ids.length === 650) return entry;
  }
  throw new Error("the 650-row conversation is not listed");
};

/** Pages of a conversation from its start, each compared; returns them all. */
async function walk(found, caller, thread) {
  const pages = [];
  let query = "";
  for (let guard = 0; guard < 40; guard++) {
    const page = await same(found, caller, "GET", `${ROWS}?thread=${thread}${query}`);
    assert.equal(page.status, 200);
    pages.push(page.body);
    if (!page.body.more) return pages;
    query = `&after=${page.body.last}&id=${page.body.lastId}`;
  }
  throw new Error("a conversation never ended");
}

async function setUp(found) {
  const places = await threads(found);
  insert(found, places.side, [
    { id: "big-x", at: AT + 1, text: "x".repeat(BIG) }, { id: "big-y", at: AT + 2, text: "y".repeat(BIG) }, { id: "side-tail", at: AT + 3, role: "user", text: "tail" },
  ]);
  insert(found, places.huge, [{ id: "huge-first", at: AT + 4, role: "user", text: "z".repeat(HUGE) }, { id: "huge-after", at: AT + 5, text: "after" }]);
  return places;
}

for (const format of [2, 3]) {
  test(`cloud-send chats, format ${format}: every conversation by page, with rows bigger than a page`, { timeout: 600_000 }, async (t) => {
    const found = await start(t, format);
    const places = await setUp(found);
    const heads = await same(found, OWNER, "GET", "/api/cloud-send/chats");
    assert.ok(heads.body.conversations.length >= 5, `${heads.body.conversations.length} conversations`);
    assert.equal(heads.body.rooms.length, 1);
    const pages = [];
    for (const { threadId } of heads.body.conversations) {
      pages.push(...await walk(found, OWNER, threadId));
      assert.equal((await same(found, OWNER, "GET", `/api/cloud-send/chats/ids?thread=${threadId}`)).status, 200);
    }
    assert.ok(pages.some((page) => page.rows.length === 300), "a page held 300 rows");
    const huge = await walk(found, OWNER, places.huge);
    assert.deepEqual(huge.map((page) => page.rows.length), [1, 1], "a first row bigger than a page goes alone");
    const side = await walk(found, OWNER, places.side);
    assert.ok(side.length >= 2 && side.every((page) => page.rows.length <= 2), "rows past 2 MiB go on the next page");
    assert.ok(pages.some((page) => page.room && !page.roomInfo === false), "a room's page was read");
    assert.ok(pages.some((page) => page.roomInfo && page.task), "a room thread's page was read");
    assert.ok(pages.some((page) => page.bot && page.task), "a bot thread's page was read");
    await same(found, OWNER, "GET", `/api/cloud-send/chats?bot=${found.live.ids.one}`);
    await same(found, OWNER, "GET", "/api/cloud-send/chats?bot=no%20such");
    await same(found, OWNER, "GET", "/api/cloud-send/chats?attachments=1");
  });

  test(`cloud-send chats, format ${format}: a page never ends inside the active path`, { timeout: 600_000 }, async (t) => {
    const found = await start(t, format);
    const main = await mainThread(found);
    const { body: { ids } } = await same(found, OWNER, "GET", `/api/cloud-send/chats/ids?thread=${main.threadId}`);
    assert.equal(ids.length, 650);
    const set = "UPDATE messages SET json = json_set(json, '$.parentId', ?) WHERE thread_id = ? AND id = ?";
    sql(found, set, ids[399], main.threadId, ids[1]);
    sql(found, "UPDATE messages SET json = json_set(json, '$.parentId', NULL) WHERE thread_id = ? AND id = ?", main.threadId, ids[399]);
    sql(found, "INSERT INTO thread_state (thread_id, active_leaf_id) VALUES (?, ?) ON CONFLICT(thread_id) DO UPDATE SET active_leaf_id = excluded.active_leaf_id", main.threadId, ids[29]);
    const pages = await walk(found, OWNER, main.threadId);
    assert.equal(pages[0].rows.length, 1, "a page shrinks to the rows before the path reaches ahead");
    assert.ok(pages.some((page) => page.rows.length > 300 - 1 && page.last >= 400), "a page reads through the row the path reaches");
    assert.equal((await same(found, OWNER, "GET", `/api/cloud-send/chats/ids?thread=${main.threadId}`)).body.path.at(0), ids[399]);
  });

  test(`cloud-send chats, format ${format}: a row added between two pages, and a conversation deleted`, { timeout: 600_000 }, async (t) => {
    const found = await start(t, format);
    const main = await mainThread(found);
    const first = await same(found, OWNER, "GET", `${ROWS}?thread=${main.threadId}`);
    assert.equal(first.body.rows.length, 300);
    const cursor = `${ROWS}?thread=${main.threadId}&after=${first.body.last}&id=${first.body.lastId}`;
    insert(found, main.threadId, [{ id: "added-1", at: AT + 10, text: "added", parentId: main.lastId }, { id: "added-2", at: AT + 11, role: "user", text: "added too" }]);
    const second = await same(found, OWNER, "GET", cursor);
    assert.equal(second.body.rows.length, 300);
    await same(found, OWNER, "GET", `${ROWS}?thread=${main.threadId}&after=${first.body.last}&id=wrong`);
    await same(found, OWNER, "GET", `${ROWS}?thread=${main.threadId}&after=${first.body.last}`);
    await same(found, OWNER, "GET", `${ROWS}?thread=${main.threadId}&after=999999&id=${first.body.lastId}`);
    await same(found, OWNER, "GET", `${ROWS}?thread=${main.threadId}&after=-1`);
    await same(found, OWNER, "GET", `${ROWS}?thread=${main.threadId}&after=1.5`);
    await same(found, OWNER, "GET", `${ROWS}?thread=${main.threadId}&after=abc`);
    sql(found, "DELETE FROM messages WHERE thread_id = ? AND id = ?", main.threadId, "added-2");
    insert(found, main.threadId, [{ id: "replaced", at: AT + 12, text: "reuses the number" }]);
    await same(found, OWNER, "GET", `${ROWS}?thread=${main.threadId}&after=${651 + 1}&id=added-2`);
    sql(found, "DELETE FROM messages WHERE thread_id = ?", main.threadId);
    const gone = await same(found, OWNER, "GET", cursor);
    assert.equal(gone.status, 200);
    assert.deepEqual(gone.body.rows, []);
    assert.equal((await same(found, OWNER, "GET", "/api/cloud-send/chats")).body.conversations.some((entry) => entry.threadId === main.threadId), false);
    assert.equal((await same(found, OWNER, "GET", `/api/cloud-send/chats/ids?thread=${main.threadId}`)).status, 200);
    assert.equal((await same(found, OWNER, "GET", `${ROWS}?thread=no-such-thread`)).status, 404);
    await same(found, OWNER, "GET", `${ROWS}`);
  });
}

const SECRET = "SENTINEL-outside-the-workspace";
const LIMIT = 100 * 1024 * 1024;

async function lay(found, outside, arrangement) {
  for (const [index, side] of found.sides.entries()) {
    const folder = join(side.dir, "attachments");
    await mkdir(folder, { recursive: true });
    await arrangement(folder, index, outside);
  }
}

const NAMES_HELD = ["aaaa-1.txt", "bbbb-2.bin", "empty-6.txt", "exact-7.bin"];
const NAMES_REFUSED = ["link-3.txt", "dir-4.txt", "over-8.bin", "missing-9.txt", "aaaa-1.txt.partial", "..%2Fconfig.json", "config.json", ".hidden", "a b.txt", "x".repeat(81) + ".txt", "ok." + "e".repeat(11)];

for (const format of [2, 3]) {
  test(`cloud-send chats, format ${format}: attachments are served from the attachments folder only`, { timeout: 600_000 }, async (t) => {
    const found = await start(t, format);
    const outside = await mkdtemp(join(tmpdir(), "omb-cloud-send-outside-"));
    t.after(() => rm(outside, { recursive: true, force: true }));
    await writeFile(join(outside, "secret.txt"), SECRET);
    await lay(found, outside, async (folder) => {
      await writeFile(join(folder, "aaaa-1.txt"), "hello");
      await writeFile(join(folder, "bbbb-2.bin"), Buffer.from(Array.from({ length: 256 }, (_, i) => i)));
      await symlink(join(outside, "secret.txt"), join(folder, "link-3.txt"));
      await mkdir(join(folder, "dir-4.txt"));
      await writeFile(join(folder, "empty-6.txt"), "");
      await writeFile(join(folder, "exact-7.bin"), "");
      await truncate(join(folder, "exact-7.bin"), LIMIT);
      await writeFile(join(folder, "over-8.bin"), "");
      await truncate(join(folder, "over-8.bin"), LIMIT + 1);
      await writeFile(join(folder, "aaaa-1.txt.partial"), "half");
    });
    const main = await mainThread(found);
    const dirs = await Promise.all(found.sides.map(async (side, i) => (await found.ask(side, i, OWNER, "GET", "/api/cloud-send/chats")).body.dataDir));
    const names = [...NAMES_HELD, "link-3.txt", "dir-4.txt", "over-8.bin", "missing-9.txt"];
    insert(found, main.threadId, [
      { id: "attach-1", at: AT + 20, role: "user", text: names.map((name) => `<attached-file path="__DIR__/attachments/${name}" name="${name}"/>`).join("\n"), extra: { attachments: names.map((name) => ({ path: `__DIR__/attachments/${name}`, name })) } },
    ], (index, row) => ({ text: row.text.replaceAll("__DIR__", dirs[index]), extra: { attachments: row.extra.attachments.map((entry) => ({ ...entry, path: entry.path.replace("__DIR__", dirs[index]) })) } }));
    const listed = await same(found, OWNER, "GET", "/api/cloud-send/chats?attachments=1");
    assert.deepEqual(listed.body.attachments.map((entry) => entry.name).sort(), ["aaaa-1.txt", "bbbb-2.bin", "empty-6.txt", "exact-7.bin", "over-8.bin"]);
    const rows = await walk(found, OWNER, main.threadId);
    assert.ok(rows.some((page) => page.attachments.includes("aaaa-1.txt")));
    for (const name of [...NAMES_HELD, ...NAMES_REFUSED]) {
      const answer = await same(found, OWNER, "GET", `/api/cloud-send/chats/attachment/${name}`);
      assert.equal(answer.bytes.includes(SECRET), false, `${name} leaked a file from outside the workspace`);
      assert.equal(answer.status, NAMES_HELD.includes(name) ? 200 : 404, name);
    }
    for (const method of ["HEAD", "DELETE", "PUT"]) await same(found, OWNER, method, "/api/cloud-send/chats/attachment/aaaa-1.txt");
    const asked = (list) => JSON.stringify({ names: list });
    const missing = await same(found, OWNER, "POST", "/api/cloud-send/chats/attachments", asked([...NAMES_HELD, ...NAMES_REFUSED, "aaaa-1.txt", "zzzz-9.txt"]));
    assert.ok(missing.body.missing.includes("link-3.txt") && missing.body.missing.includes("zzzz-9.txt") && !missing.body.missing.includes("aaaa-1.txt"));
    for (const body of [asked(["a-1.txt".repeat(1)]), "{}", "", "not json", "[]", '{"names":"x"}', '{"names":[1]}', asked(Array.from({ length: 2000 }, (_, i) => `n${i}-1.txt`)), asked(Array.from({ length: 2001 }, (_, i) => `n${i}-1.txt`)), `{"names":["${"x".repeat(300_000)}"]}`]) {
      await same(found, OWNER, "POST", "/api/cloud-send/chats/attachments", body);
    }
    for (const method of ["GET", "PUT"]) await same(found, OWNER, method, "/api/cloud-send/chats/attachments");
  });

  test(`cloud-send chats, format ${format}: a symlinked attachments folder`, { timeout: 600_000 }, async (t) => {
    const found = await start(t, format);
    const outside = await mkdtemp(join(tmpdir(), "omb-cloud-send-outside-"));
    t.after(() => rm(outside, { recursive: true, force: true }));
    await mkdir(join(outside, "real"));
    await writeFile(join(outside, "real", "aaaa-1.txt"), "hello");
    await writeFile(join(outside, "secret.txt"), SECRET);
    await symlink(join(outside, "secret.txt"), join(outside, "real", "link-3.txt"));
    for (const side of found.sides) {
      await rm(join(side.dir, "attachments"), { recursive: true, force: true });
      await symlink(join(outside, "real"), join(side.dir, "attachments"));
    }
    for (const name of ["aaaa-1.txt", "link-3.txt"]) {
      const answer = await same(found, OWNER, "GET", `/api/cloud-send/chats/attachment/${name}`);
      assert.equal(answer.bytes.includes(SECRET), false);
    }
    await same(found, OWNER, "POST", "/api/cloud-send/chats/attachments", JSON.stringify({ names: ["aaaa-1.txt", "link-3.txt"] }));
  });
}

for (const format of [2, 3]) {
  test(`cloud-send chats, format ${format}: a check of ids and paths`, { timeout: 600_000 }, async (t) => {
    const found = await start(t, format);
    const main = await mainThread(found);
    const { body: { ids, path } } = await same(found, OWNER, "GET", `/api/cloud-send/chats/ids?thread=${main.threadId}`);
    const room = (await same(found, OWNER, "GET", "/api/cloud-send/chats")).body.conversations.find((entry) => entry.room);
    const thread = main.threadId;
    const bodies = [
      { v: 1, conversations: [{ threadId: thread, ids: [...ids.slice(0, 40), "nope", ids[0]] }] },
      { v: 1, conversations: [{ threadId: thread, ids: ids.slice(0, 5), path: { after: null, ids: path.slice(0, 5), last: false } }] },
      { v: 1, conversations: [{ threadId: thread, path: { after: path[2], ids: [path[4], path[3]], last: true } }] },
      { v: 1, conversations: [{ threadId: thread, path: { after: "gone", ids: [], last: true } }] },
      { v: 1, conversations: [{ threadId: thread, path: { after: path.at(-3), ids: path.slice(-2), last: true } }] },
      { v: 1, conversations: [{ threadId: room.threadId, ids: ["nope"] }, { threadId: "no-such-thread", ids: ["x"] }, { threadId: thread, ids }] },
      { v: 1, conversations: [] },
      { v: 1, conversations: [{ threadId: thread, ids: Array.from({ length: 5001 }, (_, i) => `i${i}`) }] },
      { v: 1, conversations: [{ threadId: "../x", ids: [] }] },
      { v: 1, conversations: [{ threadId: thread, ids: ["x".repeat(201)] }] },
      { v: 2, conversations: [] },
      { conversations: [] },
      { v: 1, conversations: Array.from({ length: 201 }, () => ({ threadId: thread, ids: [] })) },
      { v: 1, conversations: Array.from({ length: 3 }, () => ({ threadId: thread, ids: ids.slice(0, 4000) })) },
      { v: 1, conversations: [{ threadId: thread, ids: ["x"], extra: 1 }], also: 2 },
    ];
    for (const caller of ["owner", "admin phone"]) {
      for (const body of bodies) await same(found, caller, "POST", "/api/cloud-send/chats/verify", JSON.stringify(body));
    }
    const phone = await same(found, "admin phone", "POST", "/api/cloud-send/chats/verify", JSON.stringify(bodies[0]));
    const desktop = await same(found, OWNER, "POST", "/api/cloud-send/chats/verify", JSON.stringify(bodies[0]));
    assert.ok(phone.body.conversations[0].unstamped > 0 && desktop.body.conversations[0].unstamped === 0, "a phone counts unstamped lines, the computer does not");
    for (const raw of ["", "not json", "[]", "null", "{", `{"v":1,"conversations":[],"pad":"${"x".repeat(2 * 1024 * 1024)}"}`]) {
      await same(found, OWNER, "POST", "/api/cloud-send/chats/verify", raw);
    }
    for (const method of ["GET", "PUT", "DELETE"]) await same(found, OWNER, method, "/api/cloud-send/chats/verify");
  });
}

for (const [server, config] of Object.entries(SERVERS)) {
  test(`cloud-send chats, ${server}: every caller gets what pinned Node gives`, { timeout: 600_000 }, async (t) => {
    const found = await start(t, 3, config);
    const main = await mainThread(found);
    const sampled = [
      ["GET", "/api/cloud-send/chats"], ["GET", `/api/cloud-send/chats?bot=${found.live.ids.one}&attachments=1`], ["GET", `${ROWS}?thread=${main.threadId}`],
      ["GET", `/api/cloud-send/chats/ids?thread=${main.threadId}`], ["GET", "/api/cloud-send/chats/attachment/aaaa-1.txt"],
      ["POST", "/api/cloud-send/chats/verify", JSON.stringify({ v: 1, conversations: [{ threadId: main.threadId, ids: ["x"] }] })],
      ["POST", "/api/cloud-send/chats/attachments", JSON.stringify({ names: ["aaaa-1.txt"] })],
      ["POST", "/api/cloud-send/chats/owner", JSON.stringify({ v: 1, conversations: [] })], ["POST", "/api/cloud-send/chats/settings", JSON.stringify({ v: 1, conversations: [] })],
    ];
    const outcomes = new Set();
    for (const caller of found.who) {
      for (const [method, path, body] of sampled) {
        const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
        if (ours.status === 501) {
          assert.ok(![401, 403, 405, 409].includes(theirs.status), `${caller} ${method} ${path} is refused by Node, not by Rust`);
          outcomes.add("not served");
          continue;
        }
        const seen = view(found.sides[1], ours);
        if (caller === "bot-link sign-in") {
          // The bot link's own guard answers before any route and omits these two headers, on every route of the server.
          assert.deepEqual([seen.headers["cache-control"], seen.headers["x-content-type-options"]], [null, null]);
          Object.assign(seen.headers, { "cache-control": "no-store", "x-content-type-options": "nosniff" });
        }
        assert.deepEqual(seen, view(found.sides[0], theirs), `${caller} ${method} ${path}`);
        outcomes.add(theirs.status);
      }
    }
    assert.ok(outcomes.has(200) && outcomes.has(403) && outcomes.has(401), [...outcomes].join());
  });
}
