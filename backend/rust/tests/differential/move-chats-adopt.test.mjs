// A conversation's own settings from a send: a setting it lacks takes the sender's, as pinned Node takes it.
import assert from "node:assert/strict";
import { once } from "node:events";
import { DatabaseSync } from "node:sqlite";
import { readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { OWNER, SERVERS, callers, pair, view } from "./cloud-send-callers.mjs";
import { CHATS, answered, frames, post, state } from "./chat-merge-rig.mjs";

const COUNT = 14;
const arrange = `
  store.patchBot(bots.one, { projects: [{ id: "proj-1", name: "Proj" }] });
  for (let i = 0; i < ${COUNT}; i++) { const task = store.createTask(bots.one, "bare " + i); store.appendMessage(task.threadId, { role: "user", kind: "text", text: "bare " + i, at: 100 + i }); store.patchTask(bots.one, task.threadId, { approvalMode: undefined, autoApprove: undefined }); }
  const full = store.createTask(bots.one, "full");
  store.appendMessage(full.threadId, { role: "user", kind: "text", text: "full", at: 50 });
  store.patchTask(bots.one, full.threadId, { approvalMode: "ask", autoApprove: false, snoozedUntil: 5, projectId: "proj-1" });
  const routine = store.createTask(bots.one, "routine");
  store.appendMessage(routine.threadId, { role: "user", kind: "text", text: "routine", at: 60 });
  store.patchTask(bots.one, routine.threadId, { routineRunId: "run-1" });
  const ghost = store.createTask(bots.one, "ghost");
  store.appendMessage(ghost.threadId, { role: "user", kind: "text", text: "ghost", at: 70 });
  store.patchTask(bots.one, ghost.threadId, { modelSelection: { instanceId: "ghost", model: "m" } });
  const other = store.createTask(bots.two, "other");
  store.appendMessage(other.threadId, { role: "user", kind: "text", text: "other", at: 80 });
`;
const NAMES = ["one", "two"];

async function open(t, format, options = {}) {
  const found = await callers(t, format, { names: NAMES, arrange, ...options });
  rmSync(join(found.sides[1].dir, "thread-model-copies-cleared"), { force: true });
  const heads = {};
  for (const head of (await post(found, OWNER, {}, CHATS).then(() => found.ask(found.sides[0], 0, OWNER, "GET", CHATS))).body.conversations) {
    const page = (await found.ask(found.sides[0], 0, OWNER, "GET", `${CHATS}/rows?thread=${head.threadId}&after=0`)).body;
    heads[page.rows[0]?.text] = page.threadId;
  }
  return { found, heads };
}
const set = (found, caller, list) => post(found, caller, { v: 1, conversations: list }, `${CHATS}/settings`);
const wholeState = async (found, format) => {
  const [node, rust] = [await state(found, 0, format), await state(found, 1, format)];
  return { node, rust };
};

for (const format of [2, 3]) {
  test(`settings a conversation lacks are taken as Node takes them, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const { found, heads } = await open(t, format);
    const agree = async (label, list, expected) => {
      let count = 0;
      const { result: [theirs, ours], frames: seen } = await frames(found, () => set(found, OWNER, list), expected ? (frame) => frame.kind === "bot" && ++count >= expected : null)
        .catch((cause) => { throw new Error(`${label}: ${cause.message} ${JSON.stringify(found.live.live.streams.map((stream) => stream.frames.map((frame) => frame.kind)))}`); });
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), `${label}: the answer`);
      assert.equal(theirs.status, 200, label);
      assert.equal(answered(theirs).body.changed, expected, label);
      const { node, rust } = await wholeState(found, format);
      for (const part of ["db", "registry", "bots", "chats"]) assert.deepEqual(rust[part], node[part], `${label}: ${part}`);
      assert.deepEqual(seen[1], seen[0], `${label}: what open apps are told`);
      return node;
    };
    const bare = (i) => heads[`bare ${i}`];

    await agree("a snooze", [{ threadId: bare(0), settings: { snoozedUntil: 7 } }], 1);
    await agree("the same again", [{ threadId: bare(0), settings: { snoozedUntil: 9 } }], 0);
    await agree("a project, a real one and a stranger", [{ threadId: bare(1), settings: { projectId: "proj-1" } }, { threadId: bare(2), settings: { projectId: "nope" } }], 1);
    const auto = await agree("auto sets its flag too", [{ threadId: bare(3), settings: { approvalMode: "auto", autoApprove: false } }], 1);
    assert.ok(auto.registry.bots.length > 0);
    await agree("full and ask", [{ threadId: bare(4), settings: { approvalMode: "full" } }, { threadId: bare(5), settings: { approvalMode: "ask", autoApprove: true } }], 2);
    await agree("edits where the engine has them", [{ threadId: bare(6), settings: { approvalMode: "edits" } }], 1);
    await agree("edits where the engine is not configured", [{ threadId: heads.ghost, settings: { approvalMode: "edits" } }], 0);
    await agree("everything at once, in keys of any order", [{ threadId: bare(7), settings: { snoozedUntil: 0, approvalMode: "auto", projectId: "proj-1" } }], 1);
    await agree("a model nobody configures", [{ threadId: bare(8), settings: { modelSelection: { instanceId: "nobody", model: "m" }, snoozedUntil: 3 } }], 1);
    await agree("a conversation that has settings, a routine's, one of another bot and one nobody has", [
      { threadId: heads.full, settings: { approvalMode: "auto", snoozedUntil: 1, projectId: "proj-1" } },
      { threadId: heads.routine, settings: { snoozedUntil: 4 } },
      { threadId: heads.other, settings: { projectId: "proj-1", snoozedUntil: 2 } },
      { threadId: "nothing-here", settings: { snoozedUntil: 2 } },
    ], 2);
    await agree("two entries for one conversation", [{ threadId: bare(9), settings: { snoozedUntil: 1 } }, { threadId: bare(9), settings: { projectId: "proj-1" } }], 2);
  });
}

for (const format of [2, 3]) {
  test(`a model the server configures is refused in words, and nothing is written, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const { found, heads } = await open(t, format);
    const before = await wholeState(found, format);
    const [theirs, ours] = await set(found, OWNER, [{ threadId: heads["bare 0"], settings: { snoozedUntil: 7 } }, { threadId: heads["bare 1"], settings: { modelSelection: { instanceId: "claude", model: "claude-sonnet-5" } } }]);
    assert.equal(answered(theirs).body.changed, 2, "Node takes the snooze and the model");
    assert.equal(ours.status, 501);
    assert.match(answered(ours).body.error, /model.*Nothing was changed/s);
    const after = await state(found, 1, format);
    assert.deepEqual(after.db, before.rust.db);
    assert.deepEqual(after.registry, before.rust.registry);
    assert.deepEqual(after.bots, before.rust.bots);
  });
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`only the owner sets a conversation's settings, as Node says, format ${format}, ${server}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const { found, heads } = await open(t, format, { config });
    let set1 = 0;
    for (const [i, caller] of found.who.entries()) {
      const [theirs, ours] = await set(found, caller, [{ threadId: heads[`bare ${i}`], settings: { snoozedUntil: 5 + i, approvalMode: "auto" } }]);
      const [mine, wanted] = [view(found.sides[1], ours), view(found.sides[0], theirs)];
      if (caller === "bot-link sign-in") assert.deepEqual([mine.status, mine.body], [wanted.status, wanted.body], caller);
      else assert.deepEqual(mine, wanted, caller);
      if (theirs.status === 200 && answered(theirs).body.changed > 0) set1++;
    }
    const { node, rust } = await wholeState(found, format);
    for (const part of ["db", "registry", "bots"]) assert.deepEqual(rust[part], node[part], part);
    assert.ok(set1 > 0, "this computer sets");
  });
}

async function reopened(found, how) {
  await how();
  found.sides[0] = found.live.live.node;
  found.sides[1] = found.live.live.rust;
  for (const [i, side] of found.sides.entries()) found.admin[i] = await pair(side, found.live.owner, ["admin", "client"]);
}

for (const format of [2, 3]) {
  test(`adopted settings stay after a restart, a kill -9 and each opening the other's folder, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const { found, heads } = await open(t, format);
    const f = found.live;
    const done = async (label, i, changed) => {
      const [theirs, ours] = await set(found, OWNER, [{ threadId: heads[`bare ${i}`], settings: { snoozedUntil: 3, approvalMode: "full", projectId: "proj-1" } }]);
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), label);
      assert.equal(answered(theirs).body.changed, changed, label);
      const { node, rust } = await wholeState(found, format);
      for (const part of ["db", "registry", "bots", "chats"]) assert.deepEqual(rust[part], node[part], `${label}: ${part}`);
    };
    await done("first", 0, 1);
    await done("again", 0, 0);
    await reopened(found, () => f.reboot());
    await done("after a restart", 0, 0);
    await done("a new one after a restart", 1, 1);
    await reopened(found, async () => {
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
    });
    await done("after a kill", 1, 0);
    await done("a new one after a kill", 2, 1);
    await reopened(found, () => f.cross());
    await done("each on the other's folder", 2, 0);
    await done("a new one on the other's folder", 3, 1);
  });
}

for (const format of [2, 3]) {
  test(`a kill -9 while many conversations take settings leaves each whole, and sending again finishes it, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const { found, heads } = await open(t, format);
    const f = found.live;
    const list = Array.from({ length: COUNT }, (_, i) => ({ threadId: heads[`bare ${i}`], settings: { snoozedUntil: 10 + i, approvalMode: "auto", projectId: "proj-1" } }));
    const taken = () => {
      const text = format === 3
        ? (() => { const db = new DatabaseSync(join(found.sides[1].dir, "registry.db"), { readOnly: true }); try { return db.prepare("SELECT record FROM threads WHERE record LIKE '%snoozedUntil%'").all().map((row) => row.record); } finally { db.close(); } })()
        : [readFileSync(join(found.sides[1].dir, "bots.json"), "utf8")];
      return text.join("").split('"snoozedUntil"').length - 1 - 1;
    };
    const base = taken();
    const sending = set(found, OWNER, list).catch(() => null);
    const deadline = Date.now() + 30_000;
    while (taken() <= base) {
      assert.ok(Date.now() < deadline, "no conversation took its settings");
      await new Promise((resolve) => setImmediate(resolve));
    }
    await reopened(found, async () => {
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      await sending;
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
    });
    const [theirs, ours] = await set(found, OWNER, list);
    assert.deepEqual([theirs.status, ours.status], [200, 200]);
    const { node, rust } = await wholeState(found, format);
    for (const part of ["db", "registry", "bots"]) assert.deepEqual(rust[part], node[part], part);
    assert.ok(answered(ours).body.changed <= COUNT);
    assert.equal(answered(theirs).body.changed, 0, "Node finished the first time");
  });
}
