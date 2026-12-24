// A bot sends a teammate the same request again with rework=true after the first one ended (done, failed, or stopped by the
// person; a failed one is a teammate held by a move, as that fails with words both servers share). Played on pinned Node and on Rust on data formats 2 and 3 and compared on the record, every conversation, the
// tasks and the prompts.
import assert from "node:assert/strict";
import { HOLD, prompted, quiet, workThread } from "./coordinate-edge-rig.mjs";
import { ASK, both, request, send } from "./coordinate-many-rig.mjs";
import { test } from "node:test";

const AGAIN = "Do it again, via cloud.";
const JOB = "Count this week's orders.";

const rows = (s) => s.rows().map((row) => [row.status, row.outcome]);
const calls = (extra) => (seeded) => ({
  [`).\n\n${ASK}`]: [send("cloud", JOB)(seeded)],
  [`).\n\n${AGAIN}`]: [send("cloud", JOB, { rework: true })(seeded)],
  ...extra,
});

const NEXT = "Now count the refunds, via cloud.";
const next = (seeded) => ({ ...calls({})(seeded), [`).\n\n${NEXT}`]: [send("cloud", "Count the refunds.")(seeded)] });

for (const format of [2, 3]) {
  test(`a new request goes to the work thread that closed itself on its result, and opens it again, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "reopen-on-result", {
      names: ["walk", "cloud"], rows: 4, calls: next,
      drive: async (s) => {
        await s.send("walk", ASK);
        await quiet(s, 2);
        await s.send("walk", NEXT);
      },
    });
    const threads = new Set(node.seen.runtime.assignments.map((row) => /"assignee_thread_id":"(<id\d+>)"/u.exec(row)?.[1]));
    assert.equal(threads.size, 2, "the second request ran in the same work thread (the asker's thread and one work thread)");
  });

  test(`a new request does not go to a work thread the person archived, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "archived-by-person", {
      names: ["walk", "cloud"], rows: 4, calls: next,
      drive: async (s) => {
        await s.send("walk", ASK);
        await quiet(s, 2);
        const first = await workThread(s);
        await s.until(async () => (await request(s.place.url, "/api/bots?messages=0", { headers: s.place.desk })).body.bots.find((bot) => bot.id === s.place.bot("cloud")).tasks.find((task) => task.threadId === first).closedBy);
        const headers = { "content-type": "application/json", ...s.place.desk };
        const archived = await request(s.place.url, `/api/bots/${s.place.bot("cloud")}/tasks/${first}`, { method: "PATCH", headers, body: JSON.stringify({ archivedAt: Date.now() }) });
        assert.equal(archived.status, 200, JSON.stringify(archived.body));
        await s.send("walk", NEXT);
      },
    });
    const threads = new Set(node.seen.runtime.assignments.map((row) => /"assignee_thread_id":"(<id\d+>)"/u.exec(row)?.[1]));
    assert.equal(threads.size, 3, "the second request ran in a new work thread");
  });

  test(`rework after a finished request runs it again, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "rework-done", {
      names: ["walk", "cloud"], rows: 4, calls: (seeded) => calls({})(seeded),
      drive: async (s) => {
        await s.send("walk", ASK);
        await quiet(s, 2);
        await s.send("walk", AGAIN);
      },
    });
    assert.deepEqual(rows(node.s), [["completed", "done"], ["completed", "done"], ["completed", "done"], ["completed", "done"]]);
  });

  test(`rework after a failed request retries it, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "rework-failed", {
      names: ["walk", "cloud"], rows: 4, calls: (seeded) => calls({})(seeded),
      drive: async (s) => {
        const door = `/api/bot-moves/${s.place.bot("cloud")}`;
        const headers = { "content-type": "application/json", ...s.place.desk };
        assert.equal((await request(s.place.url, door, { method: "POST", headers, body: JSON.stringify({ v: 1, state: "moving", team: { id: "team-acme", name: "Acme" } }) })).status, 200);
        await s.send("walk", ASK);
        await quiet(s, 2);
        assert.equal((await request(s.place.url, door, { method: "DELETE", headers })).status, 200);
        await s.send("walk", AGAIN);
      },
    }, { wakesMasked: true, replayMasked: true });
    assert.deepEqual(rows(node.s).map(([status]) => status), ["completed", "failed", "completed", "completed"]);
  });

  test(`rework after the person stopped the teammate runs it again, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "rework-stopped", {
      names: ["walk", "cloud"], rows: 4, calls: (seeded) => calls({ "Brief from @walk": [HOLD] })(seeded),
      drive: async (s) => {
        await s.send("walk", ASK);
        await s.until(() => s.rows().length === 2 && s.rows()[1].status === "running");
        await prompted(s, "Brief from @walk");
        // Stopped sooner, pinned Node may not have saved yet what it handed the engine, and then replays the whole conversation.
        const work = await workThread(s);
        await s.until(async () => (await s.messages(work)).some((row) => row.tool?.itemId));
        assert.equal((await s.stop("cloud", work)).status, 200);
        await quiet(s, 2);
        await s.place.releaseCalls();
        await s.send("walk", AGAIN);
      },
    }, { wakesMasked: true });
    assert.deepEqual(rows(node.s).map(([status]) => status), ["completed", "cancelled", "completed", "completed"]);
  });
}
