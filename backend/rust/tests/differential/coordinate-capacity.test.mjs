// A teammate at its limit of parallel threads. Pinned Node holds a hand-off to it, in its own words, until a thread of the
// teammate ends, and sends a second hand-off to the standing work thread (where it waits behind the running turn) once the
// teammate is full, instead of opening another thread. Played on pinned Node and on Rust on data formats 2 and 3 and compared on
// the record, every conversation, the tasks and the prompts.
import assert from "node:assert/strict";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { HOLD, prompted, quiet, request, workThread } from "./coordinate-edge-rig.mjs";
import { ASK, both, send } from "./coordinate-many-rig.mjs";

const BUSY = "Hold on here.";
const AGAIN = "Recount, via cloud.";
const ONE = { threads: { maxConcurrentPerBot: 1 } };
const json = (place) => ({ "content-type": "application/json", ...place.desk });

const heldWords = (s) => {
  const db = new DatabaseSync(join(s.place.dir, "runtime.db"), { readOnly: true });
  try { return db.prepare("SELECT detail FROM assignment_events WHERE kind = 'held' ORDER BY rowid").all().map((row) => row.detail); } catch { return []; } finally { db.close(); }
};

const events = (s) => {
  const db = new DatabaseSync(join(s.place.dir, "runtime.db"), { readOnly: true });
  try { return db.prepare("SELECT kind, detail FROM assignment_events ORDER BY rowid").all().map((row) => `${row.kind}: ${row.detail}`); } catch { return []; } finally { db.close(); }
};
/** Waits for a hand-off to be held, and says what the record holds if it never is. */
const held = (s) => s.until(() => heldWords(s).length > 0).catch((error) => { throw new Error(`${error.message} (${s.place.kind}): ${JSON.stringify({ rows: s.rows(), events: events(s) })}`); });

async function interject(s, thread) {
  const sent = await request(s.place.url, `/api/bots/${s.place.bot("cloud")}/messages`, { method: "POST", headers: json(s.place), body: JSON.stringify({ threadId: thread, text: BUSY, sendId: crypto.randomUUID() }) });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
}

for (const format of [2, 3]) for (const [whose, limits] of [["the saved limit of threads", { config: ONE }], ["its own limit of threads, over a higher saved one,", { config: { threads: { maxConcurrentPerBot: 5 } }, patches: { cloud: { maxThreads: 1 } } }]]) {
  test(`a hand-off to a teammate at ${whose} waits for a free slot, in Node's words, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node, rust } = await both(t, format, `capacity-slot-${limits.patches ? "own" : "saved"}`, {
      names: ["walk", "cloud"], rows: 2, ...limits,
      calls: (seeded) => ({ [BUSY]: [HOLD], [`).\n\n${ASK}`]: [send("cloud", "First job.")(seeded)] }),
      drive: async (s) => {
        await s.send("cloud", BUSY);
        await prompted(s, BUSY);
        await s.send("walk", ASK);
        await held(s);
        await s.place.releaseCalls();
      },
    }, { inboxAsSet: true });
    for (const one of [node, rust]) assert.deepEqual(heldWords(one.s), ["waiting for a free thread slot: cloud is already running 1 of 1 threads at once"]);
  });
}

for (const format of [2, 3]) {
  test(`a second hand-off to a full teammate waits in the standing work thread instead of opening another, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const { node } = await both(t, format, "capacity-standing", {
      names: ["walk", "cloud"], rows: 4, config: ONE,
      calls: (seeded) => ({
        [BUSY]: [HOLD],
        [`).\n\n${ASK}`]: [send("cloud", "First job.")(seeded)],
        [`).\n\n${AGAIN}`]: [send("cloud", "Second job.")(seeded)],
      }),
      drive: async (s) => {
        await s.send("walk", ASK);
        await quiet(s, 2);
        await interject(s, await workThread(s));
        await prompted(s, BUSY);
        await s.send("walk", AGAIN);
        await held(s);
        await s.place.releaseCalls();
      },
    }, { inboxAsSet: true });
    const threads = new Set(node.seen.runtime.assignments.map((row) => /"assignee_thread_id":"(<id\d+>)"/u.exec(row)?.[1]).filter(Boolean));
    assert.equal(threads.size, 2, "walk's thread and one work thread of the teammate: the second hand-off opened no other");
    assert.deepEqual(heldWords(node.s), ["waiting for an earlier turn in that thread to finish"]);
  });
}
