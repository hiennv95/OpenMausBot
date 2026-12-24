// A hand-off to a teammate whose standing work thread is busy: pinned Node sends it to another work thread of the asker's
// that holds no work, or opens a new one, instead of queueing behind the running turn. Played on pinned Node and on Rust on
// data formats 2 and 3 and compared on the record, every conversation, the tasks and the prompts.
import assert from "node:assert/strict";
import { test } from "node:test";
import { HOLD, prompted, quiet, request, workThread } from "./coordinate-edge-rig.mjs";
import { ASK, both, send } from "./coordinate-many-rig.mjs";

const AGAIN = "Recount, via cloud.";
const BUSY = "Hold on here.";

const json = (place) => ({ "content-type": "application/json", ...place.desk });
/** The person writes into the teammate's work thread, which makes a turn run there. */
async function interject(s, thread) {
  const sent = await request(s.place.url, `/api/bots/${s.place.bot("cloud")}/messages`, { method: "POST", headers: json(s.place), body: JSON.stringify({ threadId: thread, text: BUSY, sendId: crypto.randomUUID() }) });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
}

const TWICE = "Recount twice, via cloud.";

/** Plays the scene's first half: a hand-off that finished, then a person's message that keeps its thread busy. */
async function busyStanding(s) {
  await s.send("walk", ASK);
  await quiet(s, 2);
  const first = await workThread(s);
  await interject(s, first);
  await prompted(s, BUSY);
  return first;
}

for (const format of [2, 3]) {
  test(`a teammate busy in its standing work thread gets the next hand-off in a new thread, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "beside-busy", {
      names: ["walk", "cloud"], rows: 5,
      calls: (seeded) => ({
        [BUSY]: [HOLD],
        [`).\n\n${ASK}`]: [send("cloud", "First job.")(seeded)],
        [`).\n\n${AGAIN}`]: [send("cloud", "Second job.")(seeded)],
      }),
      drive: async (s) => {
        await busyStanding(s);
        await s.send("walk", AGAIN);
        await s.until(() => s.rows().length === 5 && s.rows().slice(3).every((row) => row.status === "completed")).catch((error) => { throw new Error(`${error.message}: ${JSON.stringify(s.rows())}`); });
        await s.place.releaseCalls();
      },
    }, { inboxAsSet: true });
    const threads = new Set(node.seen.runtime.assignments.map((row) => /"assignee_thread_id":"(<id\d+>)"/u.exec(row)?.[1]));
    assert.ok(threads.size >= 3, "the second hand-off ran in a thread of its own");
  });

  test(`two sends in one turn to a teammate busy in its standing thread share the new thread, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "beside-busy-twice", {
      names: ["walk", "cloud"], rows: 6,
      calls: (seeded) => ({
        [BUSY]: [HOLD], "Second job.": [HOLD],
        [`).\n\n${ASK}`]: [send("cloud", "First job.")(seeded)],
        [`).\n\n${TWICE}`]: [send("cloud", "Second job.")(seeded), send("cloud", "Third job.")(seeded)],
      }),
      drive: async (s) => {
        await busyStanding(s);
        await s.send("walk", TWICE);
        await s.until(() => s.rows().length === 6 && s.rows().slice(3, 5).every((row) => row.status !== "queued")).catch((error) => { throw new Error(`${error.message}: ${JSON.stringify(s.rows().map((row) => [row.status, row.outcome, row.detail]))}`); });
        await s.place.releaseCalls();
      },
    }, { inboxAsSet: true });
    const threads = node.seen.runtime.assignments.map((row) => /"assignee_thread_id":"(<id\d+>)"/u.exec(row)?.[1]);
    assert.equal(new Set(threads.slice(4)).size, 1, "both sends went to one new thread");
  });
}
