// A send makes a bot conversation this server lacks, as pinned Node does: its entry at the end of the bot's list, then its rows.
import assert from "node:assert/strict";
import { test } from "node:test";
import { once } from "node:events";
import { DatabaseSync } from "node:sqlite";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { OWNER, SERVERS, callers, view } from "./cloud-send-callers.mjs";
import { fixture, request } from "./bot-move-rest-harness.mjs";
import { CHATS, NAMES, answered, arrange as seeded, bot, conversations, frames, post, rowsOf, send, state, user } from "./chat-merge-rig.mjs";

const arrange = `${seeded}  store.patchBot(bots.one, { projects: [{ id: "proj-1", name: "Proj" }] });\n`;

/** `entry` as a new conversation: other ids, thread and task. */
const renamed = (entry, thread, task = {}, rows = entry.rows) => {
  const id = (value) => (value ? `${thread}-${value}` : value);
  return { ...entry, threadId: thread, task: { ...entry.task, ...task, threadId: thread }, leaf: id(entry.leaf), sent: false,
    rows: rows.map((row) => ({ ...row, id: id(row.id), parentId: id(row.parentId) })) };
};

for (const format of [2, 3]) {
  test(`a conversation a send makes is made as Node makes it, on format ${format}`, { skip: process.platform === "win32", timeout: 1_200_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange });
    const { dataDir, list } = await conversations(found);
    const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
    const other = list.find((entry) => entry.rows.some((row) => row.text === "other 0"));

    const agree = async (label, body, { caller = OWNER, told = true } = {}) => {
      const { result: [theirs, ours], frames: seen } = await frames(found, () => post(found, caller, body), told ? undefined : null);
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${label}: the answer`);
      assert.equal(theirs.status, 200, label);
      const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
      assert.deepEqual(rust.db, node.db, `${label}: rows and leaves`);
      assert.deepEqual(rust.registry, node.registry, `${label}: the bots' records`);
      assert.deepEqual(rust.bots, node.bots, `${label}: bots`);
      assert.deepEqual(rust.chats, node.chats, `${label}: listing`);
      assert.deepEqual(seen[1], seen[0], `${label}: what open apps are told`);
      return { answer: answered(theirs).body, node, rust };
    };

    await t.test("a conversation of a bot this server has", async () => {
      const done = await agree("fresh", send(dataDir, [renamed(side, "fresh-1", { title: "carried", pinned: true })]));
      assert.deepEqual([done.answer.conversations, done.answer.messages], [1, 2]);
      assert.deepEqual(await rowsOf(found, 1, "fresh-1"), await rowsOf(found, 0, "fresh-1"), "as an app reads it");
    });

    await t.test("the same send again adds nothing", async () => {
      const done = await agree("again", send(dataDir, [renamed(side, "fresh-1", { title: "carried", pinned: true })]), { told: false });
      assert.deepEqual([done.answer.conversations, done.answer.messages], [0, 0]);
    });

    await t.test("a conversation of the other bot, two in one send", async () => {
      const done = await agree("two", send(dataDir, [renamed(other, "fresh-2"), renamed(side, "fresh-3", { snoozedUntil: 5 })]));
      assert.equal(done.answer.conversations, 2);
    });

    await t.test("every key of a task that a conversation carries, and none that is this computer's", async () => {
      const keys = { title: "All", titleFromFirstMessage: true, titleMode: "manual", pinned: true, link: "https://example.test/x", linkAuto: true, lastReadMessageId: "r", pinnedMessageId: "r",
        askedAt: 12, snoozedUntil: 4_000_000_000_000, archivedAt: 1700, closedBy: { kind: "person" }, openedBy: { kind: "person" }, outside: true, projectId: "proj-1" };
      const own = { busy: true, activity: "working", turnStartedAt: 1, resumeCursors: { claude: "x" }, unread: true, cwd: "/elsewhere", approvalMode: "auto", note: "kept by nobody" };
      const done = await agree("keys", send(dataDir, [renamed(side, "fresh-keys", { ...keys, ...own, createdAt: 500 })]));
      assert.equal(done.answer.conversations, 1);
    });

    await t.test("a project this bot lacks, a creation time after every row, and null keys", async () => {
      await agree("unknown project", send(dataDir, [renamed(side, "fresh-project", { projectId: "no-such", createdAt: 9_000_000_000_000, title: null, pinned: null })]));
    });

    await t.test("the rows that move a conversation to the top set its order, and none leaves it unset", async () => {
      const finished = bot("done", 9200, "side 1", { turnId: "turn-1", turnTerminal: true, turnCompletedAt: 9300 });
      const working = bot("work", 9400, "done", { turnId: "turn-2" });
      const chain = (rows) => rows.map((row, i) => ({ ...row, parentId: i ? rows[i - 1].id : null }));
      const ordered = chain([user("a", 100, null), finished, working]);
      await agree("ordered", send(dataDir, [{ ...renamed(side, "fresh-order", {}, ordered), leaf: "fresh-order-work" }]));
      const quiet = chain([user("b", 100, null, { peerAsk: true }), bot("c", 200, "b", { turnId: "turn-3" })]);
      await agree("unordered", send(dataDir, [{ ...renamed(side, "fresh-quiet", {}, quiet), leaf: "fresh-quiet-c" }]));
    });

    await t.test("rows keep the order of their keys and arrive under this folder's attachments", async () => {
      const name = "0123456789abcdef.png";
      const files = { attachments: [{ path: `${dataDir}/attachments/${name}`, name, mime: "image/png", kind: "image" }], card: { kind: "x", localPath: `${dataDir}/attachments/${name}`, other: `${dataDir}-other/${name}` } };
      const rows = [{ at: 7000, id: "k-1", ownerRoutineId: "r-1", role: "user", kind: "text", text: "caf\u00e9 \u{1F600} \u2028", parentId: null, cost: 0.5, tokens: { in: 3, out: 4 }, ...files }];
      await agree("keys of rows", send(dataDir, [{ ...renamed(side, "fresh-files", {}, rows), leaf: "fresh-files-k-1" }]));
    });

    await t.test("a conversation whose bot is not here waits, one removed here is not brought back, and one another owns is taken without a change", async () => {
      const entry = renamed(side, "fresh-away");
      const away = await agree("no such bot", send(dataDir, [{ ...entry, bot: "no-such-bot" }]), { told: false });
      assert.deepEqual(away.answer.waiting, ["fresh-away"]);
      const gone = await agree("removed", send(dataDir, [{ ...entry, sent: true }]), { told: false });
      assert.deepEqual(gone.answer.removed, ["fresh-away"]);
      const taken = await agree("another owner's", send(dataDir, [{ ...renamed(side, side.threadId), bot: other.bot }]), { told: false });
      assert.deepEqual(taken.answer.accepted, [side.threadId]);
    });

    await t.test("rows of a thread other than the task's, and no rows at all, make nothing", async () => {
      await agree("another thread", send(dataDir, [{ ...renamed(side, "fresh-x"), task: { ...side.task, threadId: "fresh-y" } }]), { told: false });
      await agree("no rows", send(dataDir, [{ ...renamed(side, "fresh-empty", {}, []), leaf: null }]), { told: false });
    });

    await t.test("rows sent to a conversation that has them keep the sender's mark of outside guests", async () => {
      const row = bot("guest-1", 9800, side.rows.at(-1).id);
      const done = await agree("outside", send(dataDir, [{ ...side, task: { ...side.task, outside: true }, rows: [...side.rows, row], leaf: "guest-1" }]));
      assert.equal(done.answer.messages, 1);
    });
  });
}
for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`every caller is answered as Node answers it when it sends a conversation, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, arrange, config });
    const { dataDir, list } = await conversations(found);
    const side = list.find((entry) => entry.rows.some((row) => row.text === "side 0"));
    const answers = { ...side, rows: side.rows.filter((row) => row.role === "bot").map((row) => ({ ...row, parentId: null })) };
    let made = 0;
    for (const caller of found.who) {
      const [theirs, ours] = await post(found, caller, send(dataDir, [renamed(answers, `fresh-${caller.replace(/\W/g, "-")}`)]));
      const [mine, wanted] = [view(found.sides[1], ours), view(found.sides[0], theirs)];
      if (caller === "bot-link sign-in") assert.deepEqual([mine.status, mine.body], [wanted.status, wanted.body], caller);
      else assert.deepEqual(mine, wanted, caller);
      if (theirs.status !== 200) continue;
      made++;
      const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
      assert.deepEqual(rust.db, node.db, `${caller}: rows`);
      assert.deepEqual(rust.registry, node.registry, `${caller}: records`);
      assert.deepEqual(rust.bots, node.bots, `${caller}: bots`);
    }
    assert.ok(made > 0, "someone may send");
  });
}

const mini = (f) => ({ get sides() { return [f.live.node, f.live.rust]; }, live: f,
  ask: (side, _i, _caller, method, path) => request(side.url, path, { method, headers: f.ownerHeaders(side.url) }) });

for (const format of [2, 3]) {
  test(`a conversation a send made is whole after a restart, a kill -9 and each opening the other's folder, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: NAMES, arrange });
    const found = mini(f);
    const ask = (path, method = "GET", body = undefined) => Promise.all([f.live.node, f.live.rust].map((side) => fetch(side.url + path, { method, headers: { ...f.ownerHeaders(side.url), ...(body ? { "content-type": "application/json" } : {}) }, ...(body ? { body } : {}), signal: AbortSignal.timeout(20_000) }).then(async (r) => ({ status: r.status, body: await r.json() }))));
    const [heads] = await ask(CHATS);
    const [page] = await ask(`${CHATS}/rows?thread=${heads.body.conversations.find((head) => head.bot).threadId}&after=0`);
    const entry = renamed({ bot: page.body.bot, threadId: page.body.threadId, task: page.body.task, rows: page.body.rows, leaf: page.body.leaf }, "fresh-keep");
    const body = JSON.stringify(send(heads.body.dataDir, [entry]));
    const held = async (label) => {
      const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
      assert.deepEqual(rust.db, node.db, `${label}: rows`);
      assert.deepEqual(rust.registry, node.registry, `${label}: records`);
      assert.deepEqual(rust.bots, node.bots, `${label}: bots`);
      assert.ok(rust.db.rows.some((row) => row.thread_id === "fresh-keep"), `${label}: the conversation is there`);
      assert.ok(rust.bots.bots.some((one) => one.tasks.some((task) => task.threadId === "fresh-keep")), `${label}: and listed`);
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
  test(`a send killed while it makes a conversation leaves it whole or not at all, and the send again finishes it, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const f = await fixture(t, format, { names: NAMES, arrange });
    const found = mini(f);
    const ask = (side, path, method = "GET", body = undefined) => fetch(side.url + path, { method, headers: { ...f.ownerHeaders(side.url), ...(body ? { "content-type": "application/json" } : {}) }, ...(body ? { body } : {}), signal: AbortSignal.timeout(60_000) });
    const heads = await (await ask(f.live.rust, CHATS)).json();
    const [source] = heads.conversations.filter((head) => head.bot);
    const page = await (await ask(f.live.rust, `${CHATS}/rows?thread=${source.threadId}&after=0`)).json();
    const rows = Array.from({ length: 1200 }, (_, i) => ({ id: `big-${i}`, at: 10_000 + i, role: i % 2 ? "bot" : "user", kind: "text", text: `${i} ${"x".repeat(16_000)}`, parentId: i ? `big-${i - 1}` : null }));
    const body = JSON.stringify(send(heads.dataDir, [{ bot: page.bot, threadId: "fresh-big", task: { ...page.task, threadId: "fresh-big" }, rows, leaf: "big-1199", sent: false }]));
    const listed = () => format === 3
      ? (() => { const db = new DatabaseSync(join(f.live.rust.dir, "registry.db"), { readOnly: true }); try { return db.prepare("SELECT 1 FROM threads WHERE thread_id = 'fresh-big'").get() !== undefined; } finally { db.close(); } })()
      : readFileSync(join(f.live.rust.dir, "bots.json"), "utf8").includes("fresh-big");
    const sending = ask(f.live.rust, CHATS, "POST", body).catch(() => null);
    while (!listed()) await new Promise((resolve) => setImmediate(resolve));
    f.live.rust.child.kill("SIGKILL");
    await once(f.live.rust.child, "exit");
    await sending;
    f.live.rust.lines.close();
    f.live.rust = await f.startRust(f.live.rust.dir);
    const count = () => { const db = new DatabaseSync(join(f.live.rust.dir, "messages.db"), { readOnly: true }); try { return db.prepare("SELECT COUNT(*) AS n FROM messages WHERE thread_id = 'fresh-big'").get().n; } finally { db.close(); } };
    assert.ok([0, 1200].includes(count()), `the rows came whole or not at all, not ${count()}`);
    const [node, again] = await Promise.all([ask(f.live.node, CHATS, "POST", body), ask(f.live.rust, CHATS, "POST", body)]);
    assert.deepEqual([node.status, again.status], [200, 200]);
    const [wanted, got] = [await state(found, 0, format), await state(found, 1, format)];
    assert.equal(count(), 1200);
    assert.deepEqual(got.db, wanted.db, "rows");
    assert.deepEqual(got.registry, wanted.registry, "records");
    const finished = await again.json();
    assert.deepEqual([finished.messages, finished.accepted], [1200, ["fresh-big"]]);
    assert.ok([0, 1].includes(finished.conversations), "a conversation whose entry survived the kill is finished as rows added to one both have");
    await f.reboot();
    const [after, expected] = [await state(found, 1, format), await state(found, 0, format)];
    assert.deepEqual(after.bots, expected.bots, "bots after both start again");
  });
}
