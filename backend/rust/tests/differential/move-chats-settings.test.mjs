import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { rmSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { OWNER, SERVERS, callers, fetchBoth, same, view } from "./cloud-send-callers.mjs";

const arrange = `
  const main = store.bot(bots.one).threadId;
  store.appendMessage(main, { role: "user", kind: "text", text: "main 0" });
  store.appendMessage(main, { role: "bot", kind: "text", text: "main 1" });
  store.appendMessage(main, { role: "user", kind: "text", text: "main 2" });
  store.patchTask(bots.one, main, { modelSelection: { instanceId: "claude", model: "claude-sonnet-5" }, approvalMode: "ask", snoozedUntil: 5 });
  const held = store.createTask(bots.one, "held");
  store.appendMessage(held.threadId, { role: "user", kind: "text", text: "held one" });
  store.patchTask(bots.one, held.threadId, { modelSelection: { instanceId: "claude", model: "claude-haiku-5" }, approvalMode: "ask", snoozedUntil: 5 });
  const side = store.createTask(bots.one, "side");
  store.appendMessage(side.threadId, { role: "user", kind: "text", text: "side one" });
  const room = store.createGroup("Room", [bots.one, bots.two]);
  store.appendMessage(room.threadId, { role: "user", kind: "text", text: "room one" });
  const set = store.createGroupTask(room.id, "with a limit");
  store.patchGroupTask(room.id, set.threadId, { turnTimeoutMinutes: 30 });
  store.appendMessage(set.threadId, { role: "user", kind: "text", text: "limited" });
  const open = store.createGroupTask(room.id, "without a limit");
  store.appendMessage(open.threadId, { role: "user", kind: "text", text: "open" });
`;
const NAMES = ["one", "two"];
async function unmarked(t, format, options) {
  const found = await callers(t, format, options);
  // The pinned copy of the seeded folder does not carry Node's boot markers, so Node clears a task's copy of its bot's model at boot, as it does in a folder without the marker.
  rmSync(join(found.sides[1].dir, "thread-model-copies-cleared"), { force: true });
  return found;
}
const CHATS = "/api/cloud-send/chats";
const post = (found, caller, path, body) => fetchBoth(found, caller, "POST", `${CHATS}/${path}`, typeof body === "string" ? body : JSON.stringify(body));
const answered = (one) => ({ status: one.status, body: JSON.parse(one.bytes.toString()) });

const dump = (side) => {
  const db = new DatabaseSync(join(side.dir, "messages.db"), { readOnly: true });
  try { return db.prepare("SELECT thread_id, id, json FROM messages ORDER BY rowid").all().map((row) => ({ ...row })); } finally { db.close(); }
};
const state = async (found, i) => ({ db: dump(found.sides[i]), bots: (await found.ask(found.sides[i], i, OWNER, "GET", "/api/bots?messages=0")).body });

async function heads(found) {
  const out = {};
  for (const head of (await same(found, OWNER, "GET", CHATS)).body.conversations) {
    const page = (await same(found, OWNER, "GET", `${CHATS}/rows?thread=${head.threadId}&after=0`)).body;
    for (const row of page.rows) out[row.text] = { thread: head.threadId, id: row.id, role: row.role, task: page.task };
  }
  return out;
}

for (const format of [2, 3]) {
  test(`conversation settings are taken as Node takes them, or refused in words, on format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await unmarked(t, format, { names: NAMES, arrange });
    const by = await heads(found);
    const before = [await state(found, 0), await state(found, 1)];
    const unchanged = async (label) => {
      const after = await state(found, 1);
      assert.deepEqual(after.db, before[1].db, `rows after ${label}`);
      assert.deepEqual(after.bots, before[1].bots, `bots after ${label}`);
    };
    const nothing = async (label, conversations) => {
      const [theirs, ours] = await post(found, OWNER, "settings", { v: 1, conversations });
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), label);
      assert.deepEqual(answered(theirs), { status: 200, body: { v: 1, changed: 0 } }, label);
      assert.deepEqual((await state(found, 0)).bots, before[0].bots, `Node's bots after ${label}`);
      await unchanged(label);
    };

    await t.test("settings the conversation has, or that nothing here could take, change nothing", async () => {
      await nothing("none", []);
      await nothing("empty settings", Object.values(by).map((one) => ({ threadId: one.thread, settings: {} })));
      await nothing("what the conversation has", [{ threadId: by["held one"].thread, settings: { modelSelection: { instanceId: "other", model: "m" }, approvalMode: "full", autoApprove: true, snoozedUntil: 9 } }]);
      await nothing("a limit the room thread has", [{ threadId: by.limited.thread, settings: { turnTimeoutMinutes: 10 } }]);
      await nothing("a thread nobody has", [{ threadId: "nothing-here", settings: { snoozedUntil: 9, approvalMode: "auto" } }]);
      await nothing("a project this bot lacks", [{ threadId: by["side one"].thread, settings: { projectId: "nope" } }]);
      await nothing("an empty project", [{ threadId: by["side one"].thread, settings: { projectId: "" } }]);
      await nothing("an approval the conversation has", [{ threadId: by["side one"].thread, settings: { approvalMode: "auto", autoApprove: true } }]);
    });

    await t.test("what the schema refuses is refused as Node refuses it", async () => {
      const one = (settings, extra = {}) => ({ v: 1, conversations: [{ threadId: by["side one"].thread, settings, ...extra }] });
      const bodies = [
        {}, [], null, "x", { v: 2, conversations: [] }, { v: 1 }, { v: 1, conversations: "x" }, { v: 1, conversations: Array(501).fill({ threadId: "a", settings: {} }) },
        one({ approvalMode: "other" }), one({ approvalMode: 5 }), one({ autoApprove: "yes" }), one({ snoozedUntil: -1 }), one({ snoozedUntil: "5" }), one({ projectId: 5 }), one({ projectId: "x".repeat(129) }),
        one({ turnTimeoutMinutes: 0 }), one({ turnTimeoutMinutes: 1441 }), one({ turnTimeoutMinutes: 1.5 }), one({ modelSelection: {} }), one({ modelSelection: { instanceId: "x" } }),
        one({ modelSelection: { instanceId: "x".repeat(129), model: "m" } }), one({ modelSelection: { instanceId: "x", model: "m".repeat(501) } }), one({ modelSelection: null }),
        { v: 1, conversations: [{ settings: {} }] }, { v: 1, conversations: [{ threadId: "a b", settings: {} }] }, { v: 1, conversations: [{ threadId: "a" }] }, { v: 1, conversations: [{ threadId: "a", settings: null }] },
        { v: 1, conversations: [null] }, one({}, { extra: 1 }),
      ];
      for (const body of bodies) {
        const [theirs, ours] = await post(found, OWNER, "settings", body);
        assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), JSON.stringify(body)?.slice(0, 100));
      }
      for (const raw of ["{", "", "[1", "nul"]) {
        const [theirs, ours] = await post(found, OWNER, "settings", raw);
        assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `raw ${raw}`);
      }
      await unchanged("refused bodies");
    });

    await t.test("what would set a model is refused whole in words, and nothing is written", async () => {
      const cases = {
        "a model it lacks": { threadId: by["side one"].thread, settings: { modelSelection: { instanceId: "claude", model: "claude-sonnet-5" } } },
      };
      for (const [label, entry] of Object.entries(cases)) {
        const [theirs, ours] = await post(found, OWNER, "settings", { v: 1, conversations: [entry] });
        const theirsAnswer = answered(theirs);
        assert.equal(ours.status, 501, label);
        assert.match(answered(ours).body.error, /Nothing was changed/, label);
        assert.equal(theirsAnswer.status, 200, label);
        await unchanged(label);
      }
      const [theirs, ours] = await post(found, OWNER, "settings", { v: 1, conversations: [{ threadId: by["main 0"].thread, settings: {} }, cases["a model it lacks"]] });
      assert.equal(ours.status, 501);
      assert.equal(answered(theirs).body.changed >= 0, true);
      await unchanged("a mix");
    });
  });
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`only the owner sets settings and marks lines, as Node says, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await unmarked(t, format, { names: NAMES, arrange, config });
    const by = await heads(found);
    const agree = (ours, theirs, label) => {
      const [mine, node] = [view(found.sides[1], ours), view(found.sides[0], theirs)];
      assert.deepEqual(mine, node, label);
    };
    const botLine = [{ threadId: by["main 1"].thread, ids: [by["main 1"].id] }];
    let owners = 0;
    for (const caller of found.who) {
      const settings = { v: 1, conversations: [{ threadId: by["main 0"].thread, settings: { snoozedUntil: 9 } }] };
      const [s0, s1] = await post(found, caller, "settings", settings);
      agree(s1, s0, `${caller} settings`);
      const [o0, o1] = await post(found, caller, "owner", { v: 1, conversations: botLine });
      agree(o1, o0, `${caller} owner, a bot's line`);
      if (o0.status === 200) owners++;
    }
    assert.ok(owners > 0, "someone is the owner");
  });
}

for (const format of [2, 3]) for (const who of ["owner", "admin phone"]) {
  test(`lines of the owner's are counted as Node counts them, format ${format}, ${who}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const found = await unmarked(t, format, { names: NAMES, arrange });
    const by = await heads(found);
    const lines = [{ threadId: by["main 0"].thread, ids: [by["main 0"].id, by["main 2"].id, by["main 1"].id] }, { threadId: "nothing-here", ids: ["x"] }];
    const [theirs, ours] = await post(found, who, "owner", { v: 1, conversations: lines });
    assert.equal(answered(theirs).body.stamped, who === "owner" ? 0 : 2, "this computer's own session marks nothing; a phone's marks the two lines");
    assert.equal(answered(ours).body.stamped, answered(theirs).body.stamped);
  });
}

for (const format of [2, 3]) {
  test(`a model on an engine with no settings of its own is set as Node sets it, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const config = () => ({ instances: { claude: { driver: "claudeAgent" } } });
    const found = await unmarked(t, format, { names: NAMES, arrange, config });
    const by = await heads(found);
    const conversations = [{ threadId: by["side one"].thread, settings: { modelSelection: { instanceId: "claude", model: "claude-haiku-5", effort: "low" }, approvalMode: "edits" } }];
    for (const label of ["first", "again"]) {
      const [theirs, ours] = await post(found, OWNER, "settings", { v: 1, conversations });
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), label);
    }
    const bots = await Promise.all([0, 1].map(async (i) => (await state(found, i)).bots));
    const task = (body) => body.bots.flatMap((bot) => bot.tasks ?? []).find((one) => one.threadId === by["side one"].thread);
    assert.deepEqual(task(bots[1]), task(bots[0]));
  });
}
