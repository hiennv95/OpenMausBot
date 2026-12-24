// A bot reads the status of a hand-off it made in an earlier turn and waits for it (assignment_status with wait_ms): the
// teammate finishes while the call waits (done), is stopped by the person (stopped), has failed already (failed), or is
// still working when the wait runs out (timed out). The call is made from another conversation of the asker's (a hand-off
// can be read from any conversation of the bot that sent it) through the engine's own tool server, as the engine would, on pinned
// Node and on Rust on data formats 2 and 3. The answer is compared word for word with ids and times masked, and the record,
// the conversations, the tasks and the prompts as in the other scenes. The call is made before the teammate ends, but that it is
// waiting then cannot be seen from outside; "timed out" proves the wait itself, because the teammate cannot have ended when
// its answer arrives.
import assert from "node:assert/strict";
import { test } from "node:test";
import { HOLD, engineOf, prompted, quiet, workThread } from "./coordinate-edge-rig.mjs";
import { ASK, both, request, send } from "./coordinate-many-rig.mjs";
import { TIME, UUID, toolAnswer } from "./coordinate-rig.mjs";

const CHECK = "Report your progress, please.";
const ACME = { id: "team-acme", name: "Acme" };

const json = (place) => ({ "content-type": "application/json", ...place.desk });
const calls = (seeded) => ({
  "Brief from @walk": [HOLD],
  [CHECK]: [HOLD],
  [`).\n\n${ASK}`]: [send("cloud", "Count this week's orders.")(seeded)],
});

/** What the engine's tool answer holds, with the ids and times of this run masked. */
const masked = (answer) => JSON.stringify(answer).replace(UUID, "<id>").replace(TIME, "<time>").replace(/\d{13}/gu, "<ms>");

async function scene(t, format, name, { before, during, wait, ended = false }) {
  const answers = {};
  await both(t, format, name, {
    names: ["walk", "cloud"], rows: 2, apart: (seeded) => seeded.bots.cloud, calls,
    drive: async (s) => {
      await before?.(s);
      await s.send("walk", ASK);
      if (ended) await quiet(s, 2);
      else await s.until(async () => s.rows().length === 2 && s.rows()[1].status === "running" && (await s.messages(s.thread("walk"))).some((row) => row.kind === "digest"));
      const side = await request(s.place.url, `/api/bots/${s.place.bot("walk")}/tasks`, { method: "POST", headers: json(s.place), body: JSON.stringify({ title: "Side", select: false }) });
      assert.equal(side.status, 201, JSON.stringify(side.body));
      const thread = side.body.threadId ?? side.body.task?.threadId;
      assert.ok(thread, JSON.stringify(side.body));
      const sent = await request(s.place.url, `/api/bots/${s.place.bot("walk")}/messages`, { method: "POST", headers: json(s.place), body: JSON.stringify({ threadId: thread, text: CHECK, sendId: crypto.randomUUID() }) });
      assert.equal(sent.status, 202, JSON.stringify(sent.body));
      await prompted(s, CHECK);
      const engine = await engineOf(s.place, s.place.bot("walk"), { newest: true });
      const asked = Date.now();
      const pending = toolAnswer(engine, "assignment_status", { id: s.rows()[1].id, wait_ms: wait });
      await during?.(s);
      answers[s.place.kind] = { text: masked(await pending), waited: Date.now() - asked };
      await s.place.releaseCalls();
      await s.place.releaseApart();
    },
  }, { inboxAsSet: true, wakesMasked: true });
  assert.equal(answers.rust.text, answers.node.text, "the tool's answer");
  return answers;
}

for (const format of [2, 3]) {
  test(`assignment_status waits for a teammate that finishes and answers with its result, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const answers = await scene(t, format, "status-done", { wait: 30_000, during: (s) => s.place.releaseApart() });
    assert.match(answers.node.text, /completed/u);
  });

  test(`assignment_status answers when the person stops the teammate while it waits, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const answers = await scene(t, format, "status-stopped", { wait: 30_000, during: async (s) => s.stop("cloud", await workThread(s)) });
    assert.match(answers.node.text, /cancelled/u);
  });

  test(`assignment_status answers at once for a teammate that failed, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const answers = await scene(t, format, "status-failed", {
      wait: 30_000, ended: true,
      before: async (s) => {
        const held = await request(s.place.url, `/api/bot-moves/${s.place.bot("cloud")}`, { method: "POST", headers: json(s.place), body: JSON.stringify({ v: 1, state: "moving", team: ACME }) });
        assert.equal(held.status, 200, JSON.stringify(held.body));
      },
    });
    assert.match(answers.node.text, /failed/u);
  });

  test(`assignment_status gives up when the wait runs out and says the teammate still works, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const answers = await scene(t, format, "status-timeout", { wait: 3_000 });
    assert.match(answers.node.text, /running/u);
    assert.ok(answers.node.waited >= 3_000 && answers.rust.waited >= 3_000, JSON.stringify([answers.node.waited, answers.rust.waited]));
  });
}
