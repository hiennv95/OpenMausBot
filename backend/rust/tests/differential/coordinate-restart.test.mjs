// A process killed (kill -9) or closed cleanly in the middle of a hand-off: Rust does not run the cut turns again, so
// each row ends with a reason and each of the two conversations says why, while an asker whose results are already in is
// woken. Pinned Node resumes such work, so this checks Rust against the words and rows the pinned coordinator writes.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { test } from "node:test";
import { importUpstream } from "../../../../verification/upstream-source.mjs";
import { ASK, HOLD, hand, prompted, request, scene, script, workThread } from "./coordinate-edge-rig.mjs";

const { RuntimeCoordinator } = await importUpstream("server/runtime-coordinator.ts");
const KEEP = ["runtime.db", "runtime.db-wal", "runtime.db-shm"];
const REASON = "OpenMausBot closed before this work finished, and it does not pick it up again.";
const CLOSED = "turn interrupted — OpenMausBot restarted";
const TERMINAL = ["completed", "failed", "cancelled"];
const flush = async () => { for (let n = 0; n < 5; n += 1) await new Promise((resolve) => setImmediate(resolve)); };

/** The asker's request ended, its teammate answered, and the asker's wake has not started: pinned Node's own coordinator wrote it. */
async function seedUnwoken(root, seeded) {
  const [asker, helper] = [seeded.bots.walk, seeded.bots.cloud];
  const clock = { at: Date.now() - 60_000 };
  const host = { validate: () => undefined, busy: (node) => node.botId === asker, run: (node) => (node.botId === helper ? Promise.resolve({ ok: true, text: "Counted 42 orders." }) : new Promise(() => {})),
    park() {}, report() {}, changed() {}, names: (n, p) => ({ requester: p?.botId ?? "person", assignee: n.botId, person: "person" }), levelOf: () => ({ level: "ask" }), chiefOf: () => false };
  const coordinator = new RuntimeCoordinator({ dataDir: root, host, log: () => {}, now: () => (clock.at += 10) });
  const person = { origin: { kind: "person", source: "chat", ref: "chat-a", quote: "q" }, requester: { kind: "person" } };
  coordinator.beginTurn({ id: "R1", address: { botId: asker, threadId: seeded.threads.walk }, brief: "Ask cloud", level: "ask", origin: { kind: "user", request: "q" }, opener: person });
  coordinator.enqueue({ botId: asker, threadId: seeded.threads.walk }, "R1", undefined, { botId: helper, threadId: seeded.threads.cloud }, "Count.", { mode: "work", reply: "resume", thread: "standing" });
  coordinator.endTurn("R1", { ok: true, text: "" });
  for (let turn = 0; turn < 4; turn += 1) { coordinator.tick(); await flush(); }
  coordinator.close();
}

const rowsOf = (place) => {
  const db = new DatabaseSync(join(place.dir, "runtime.db"), { readOnly: true });
  try { return db.prepare("SELECT id, parent_id, status, json_extract(json, '$.outcome') AS outcome, json_extract(json, '$.outcomeDetail') AS detail FROM assignments ORDER BY json_extract(json, '$.depth'), id").all().map((row) => ({ ...row })); } finally { db.close(); }
};
const reported = (place) => {
  const db = new DatabaseSync(join(place.dir, "runtime.db"), { readOnly: true });
  try { return db.prepare("SELECT count(*) AS n FROM assignments a WHERE NOT EXISTS (SELECT 1 FROM assignment_events e WHERE e.assignment_id = a.id AND e.kind = 'reported')").get().n; } finally { db.close(); }
};
const notices = async (s, thread) => (await s.messages(thread)).filter((row) => row.kind === "activity").map((row) => row.tool.name).filter((name) => name.startsWith("error: "));
const engines = async (place) => (await readFile(join(place.root, "prompts.jsonl"), "utf8").catch(() => "")).split("\n").filter(Boolean).length;

async function restart(s, how) {
  s.heard.close();
  const child = s.place.rust.child;
  const gone = new Promise((resolve) => child.once("exit", resolve));
  child.kill(how);
  await gone;
  s.place.rust.lines.close();
  const before = await engines(s.place);
  await s.place.startRust();
  return before;
}

const staged = {
  queued: {
    calls: script({ asker: [hand("cloud"), HOLD], helper: [HOLD] }),
    reach: (s) => s.until(() => s.rows().length === 2 && s.rows()[1].status === "queued"),
    live: [["running", null], ["queued", null]],
  },
  running: {
    calls: script({ asker: [hand("cloud")], helper: [HOLD] }),
    reach: async (s) => { await s.until(() => s.rows().length === 2 && s.rows()[1].status === "running"); await prompted(s, "Brief from @walk"); },
    live: [["waiting", null], ["running", null]],
  },
};

for (const format of [2, 3]) {
  for (const how of ["SIGKILL", "SIGTERM"]) {
    for (const [stage, spec] of Object.entries(staged)) {
      test(`${how} while the hand-off is ${stage}: both rows end with the reason, both conversations say it, nothing is run again, on format ${format}`, { timeout: 300_000 }, async (t) => {
        const s = await scene(t, "rust", format, { names: ["walk", "cloud"], calls: spec.calls });
        await s.send("walk", ASK);
        await spec.reach(s);
        assert.deepEqual(s.rows().map((row) => [row.status, row.outcome]), spec.live);
        await s.until(async () => Boolean(await workThread(s)));
        const work = await workThread(s);
        const before = await restart(s, how);
        await s.until(() => rowsOf(s.place).length === 2 && rowsOf(s.place).every((row) => TERMINAL.includes(row.status)) && reported(s.place) === 0);
        assert.deepEqual(rowsOf(s.place).map((row) => [row.status, row.outcome, row.detail]), [["failed", "interrupted", REASON], ["failed", "interrupted", REASON]]);
        const heard = stage === "queued" && how === "SIGTERM" ? `error: ${CLOSED}` : `error: ${REASON}`;
        await s.until(async () => (await notices(s, s.thread("walk"))).length > 0 && (await notices(s, work)).length > 0);
        assert.deepEqual(await notices(s, s.thread("walk")), [heard], "the asker's conversation says why once");
        assert.deepEqual(await notices(s, work), [stage === "running" && how === "SIGTERM" ? `error: ${CLOSED}` : `error: ${REASON}`]);
        assert.equal(await engines(s.place), before, "no turn was started again");
        const named = (await request(s.place.url, "/api/bots?messages=0", { headers: s.place.desk })).body.bots.flatMap((bot) => bot.tasks).filter((task) => task.busy);
        assert.deepEqual(named, [], "no conversation is left working");
        assert.equal(Buffer.concat(s.place.rust.err).toString(), "", "the restarted server reported a problem");
      });
    }
  }

  test(`a process that starts on results already in wakes the asker once, and a later kill -9 does not wake it again, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const s = await scene(t, "rust", format, { names: ["walk", "cloud"], prepare: seedUnwoken, keep: KEEP });
    const digests = async () => (await s.messages(s.thread("walk"))).filter((row) => row.kind === "digest");
    await s.until(async () => rowsOf(s.place).length === 2 && rowsOf(s.place).every((row) => row.status === "completed") && reported(s.place) === 0 && (await digests()).length === 1);
    assert.deepEqual(rowsOf(s.place).map((row) => [row.status, row.outcome, row.detail]), [["completed", "done", null], ["completed", "done", null]]);
    assert.deepEqual(await notices(s, s.thread("walk")), []);
    assert.deepEqual(await notices(s, s.thread("cloud")), []);
    const before = await restart(s, "SIGKILL");
    await s.until(async () => (await s.messages(s.thread("walk"))).length > 0);
    assert.equal((await digests()).length, 1, "the asker was not woken a second time");
    assert.equal(await engines(s.place), before);
    assert.equal(Buffer.concat(s.place.rust.err).toString(), "");
  });
}
