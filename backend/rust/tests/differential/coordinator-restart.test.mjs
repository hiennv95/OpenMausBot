// Work a killed process left running is not run again: the rows of bot-to-bot work end with a reason the person reads in
// the conversation, work handed in from another place keeps its own handling, and a row waiting to be woken is woken.
// Pinned Node resumes such work, so this compares Rust with the rows the pinned coordinator wrote, not with a run of Node.
import assert from "node:assert/strict";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import { test } from "node:test";
import { importUpstream } from "../../../../verification/upstream-source.mjs";
import { startPlace, request, waitFor } from "./handoff-run-rig.mjs";

const { RuntimeCoordinator } = await importUpstream("server/runtime-coordinator.ts");
const KEEP = ["runtime.db", "runtime.db-wal", "runtime.db-shm"];
const REASON = "OpenMausBot closed before this work finished, and it does not pick it up again.";
const flush = async () => { for (let n = 0; n < 5; n += 1) await new Promise((resolve) => setImmediate(resolve)); };

async function seedKilled(root, seeded) {
  const [asker, helper] = [seeded.bots.walk, seeded.bots.cloud];
  const clock = { at: Date.now() - 60_000 };
  const host = { validate: () => undefined, busy: () => false, run: () => new Promise(() => {}), park() {}, report() {}, changed() {},
    names: (n, p) => ({ requester: p?.botId ?? "person", assignee: n.botId, person: "person" }), levelOf: () => ({ level: "ask" }), chiefOf: () => false };
  const coordinator = new RuntimeCoordinator({ dataDir: root, host, log: () => {}, now: () => (clock.at += 10) });
  const person = { origin: { kind: "person", source: "chat", ref: "chat-a", quote: "q" }, requester: { kind: "person" } };
  coordinator.beginTurn({ id: "R1", address: { botId: asker, threadId: seeded.threads.walk }, brief: "Ask cloud", level: "ask", origin: { kind: "user", request: "q" }, opener: person });
  coordinator.enqueue({ botId: asker, threadId: seeded.threads.walk }, "R1", undefined, { botId: helper, threadId: seeded.threads.cloud }, "Count.", { mode: "work", reply: "resume", thread: "standing" });
  coordinator.endTurn("R1", { ok: true, text: "" });
  coordinator.beginTurn({ id: "L1", address: { botId: helper, threadId: seeded.threads.cloud }, brief: "From the laptop", level: "ask", origin: { kind: "outside", source: "peer", ref: "t" },
    opener: { origin: { kind: "outside", source: "peer", ref: "t" }, requester: { kind: "external_runtime", runId: "L1", botId: helper, threadId: seeded.threads.cloud } } });
  for (let turn = 0; turn < 3; turn += 1) { coordinator.tick(); await flush(); }
  coordinator.close();
}

const rows = (place) => {
  const db = new DatabaseSync(join(place.dir, "runtime.db"), { readOnly: true });
  try { return db.prepare("SELECT id, parent_id, status, json_extract(json, '$.outcome') AS outcome FROM assignments ORDER BY json_extract(json, '$.depth'), id").all().map((row) => ({ ...row })); } finally { db.close(); }
};

for (const format of [2, 3]) {
  test(`work a killed process left running ends with a reason in the conversation, and outside work is left alone, on format ${format}`, { timeout: 300_000 }, async (t) => {
    const place = await startPlace("rust", format, { names: ["walk", "cloud"], prepare: seedKilled, keep: KEEP });
    t.after(() => place.close());
    const before = rows({ dir: place.dir });
    await waitFor(() => rows(place).filter((row) => row.status === "failed").length === 2, 30_000);
    const after = rows(place);
    const child = after.find((row) => row.parent_id === "R1");
    assert.deepEqual(after.map(({ id, status, outcome }) => [id === child.id ? "child" : id, status, outcome]), [["L1", "running", null], ["R1", "failed", "interrupted"], ["child", "failed", "interrupted"]]);
    assert.ok(before.length === 3);
    const lines = async (thread) => (await request(place.url, `/api/threads/${thread}/messages?limit=50`, { headers: place.desk })).body.messages
      .filter((row) => row.kind === "activity").map((row) => row.tool.name);
    await waitFor(async () => (await lines(place.seeded.threads.walk)).includes(`error: ${REASON}`) && (await lines(place.seeded.threads.cloud)).includes(`error: ${REASON}`), 30_000);
    assert.equal((await lines(place.seeded.threads.walk)).filter((line) => line === `error: ${REASON}`).length, 1);
    assert.equal((await lines(place.seeded.threads.cloud)).filter((line) => line === `error: ${REASON}`).length, 1);
  });
}
