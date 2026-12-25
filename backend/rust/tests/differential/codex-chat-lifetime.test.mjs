// What the Rust server does with a running Codex turn when it is shut down or killed, as it does with a Claude turn.
// Pinned Node resumes a coordinator-held turn after a restart (deliberate deviation in conversation-writes.test.mjs), so
// these are not compared with Node: they pin the Rust outcome and that no app-server process is left behind.
import assert from "node:assert/strict";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { randomUUID } from "node:crypto";
import { test } from "node:test";
import { DatabaseSync, request, startCodexPlace, waitFor } from "./codex-chat-rig.mjs";

const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const rowsOf = (place) => {
  const db = new DatabaseSync(join(place.dir, "messages.db"), { readOnly: true });
  try { return db.prepare("SELECT json FROM messages WHERE thread_id = ? ORDER BY rowid").all(place.thread()).map(({ json }) => JSON.parse(json)); } finally { db.close(); }
};
const NOTICE = { name: "error: turn interrupted — OpenMausBot restarted", nameCode: "chat.notice.restartInterrupted", ok: false };
const gated = () => ({ FAKE_CODEX_COMMAND_GATE: join(tmpdir(), `omb-codex-gate-${randomUUID()}`) });

async function heldTurn(place) {
  const accepted = await place.send("Say hello");
  assert.equal(accepted.status, 202, JSON.stringify(accepted.body));
  let pid;
  await waitFor(async () => {
    pid = (await place.calls()).find((call) => call.method === "turn/start")?.pid;
    return pid !== undefined && (await place.messages()).some((row) => row.kind === "activity");
  }, 30_000);
  return { pid, userId: accepted.body.message.id };
}

test("shutting the server down settles a running Codex turn as interrupted and leaves no app-server process", { timeout: 120_000 }, async () => {
  const place = await startCodexPlace("rust", 3, { fake: gated() });
  try {
    const { pid, userId } = await heldTurn(place);
    assert.ok(alive(pid));
    await place.restartRust("SIGTERM");
    assert.ok(!alive(pid), "the app-server process is gone after shutdown");
    const rows = rowsOf(place);
    assert.deepEqual(rows.filter((row) => row.tool?.nameCode === NOTICE.nameCode).map(({ tool }) => tool), [NOTICE]);
    assert.equal(rows.find((row) => row.id === userId).requestPending, true);
    const reopened = await place.messages();
    assert.deepEqual(reopened.filter((row) => row.tool?.nameCode === NOTICE.nameCode).map(({ tool }) => tool), [NOTICE]);
    const task = (await place.bots()).find((bot) => bot.id === place.bot()).tasks.find((one) => one.threadId === place.thread());
    assert.equal(task.busy, false);
  } finally {
    await place.close();
  }
});

test("a killed server's Codex app-server is ended at the next start", { timeout: 120_000 }, async () => {
  const place = await startCodexPlace("rust", 3, { fake: gated() });
  try {
    const { pid } = await heldTurn(place);
    place.rust.child.kill("SIGKILL");
    await waitFor(async () => place.rust.child.signalCode === "SIGKILL", 10_000);
    assert.ok(alive(pid), "the SIGKILL leaves the app-server behind");
    await place.restartRust("SIGKILL");
    await waitFor(async () => !alive(pid), 30_000);
    const task = (await place.bots()).find((bot) => bot.id === place.bot()).tasks.find((one) => one.threadId === place.thread());
    assert.equal(task.busy, false);
    assert.equal((await request(place.url, `/api/bots/${place.bot()}/messages`, { method: "POST", headers: place.json, body: JSON.stringify({ threadId: place.thread(), text: "Again", sendId: randomUUID() }) })).status, 202);
  } finally {
    place.rust.child.kill("SIGKILL");
    await place.close();
  }
});
