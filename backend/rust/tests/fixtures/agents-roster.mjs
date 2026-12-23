import assert from "node:assert/strict";
import { existsSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DATA_DIR } from "../../../../server/config.ts";
import { stampDataFormat } from "../../../../server/data-format.ts";
import { acquireDataDirLease } from "../../../../server/data-dir-lease.ts";
import { closeMessageDb } from "../../../../server/message-db.ts";
import { REGISTRY_DB_FILES } from "../../../../server/registry-db.ts";
import { closeThreadRows } from "../../../../server/registry-dual.ts";
import { flushLaterSaves } from "../../../../server/save-batch.ts";
import { Store } from "../../../../server/store.ts";
import { writeDepartmentCoordination } from "../../../../server/section-context.ts";
import { handFlip } from "../../../../server/testing/flipped-folder.ts";

// A workspace of the person's MausBot, which every workspace has, and the bots in `spec.bots` (the first is the asker) and the department rule in `spec.coordination`.
const [directory, encoded] = process.argv.slice(2);
assert.equal(realpathSync(DATA_DIR), realpathSync(directory));
assert.equal(process.env.HOME, directory);
const spec = JSON.parse(encoded);
const lease = acquireDataDirLease(DATA_DIR);
const ids = {};
try {
  const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
  for (const { key, patch = {}, task, ...fields } of [{ key: "maus", name: "Fixture MausBot", patch: { defaultBot: {} } }, ...spec.bots]) {
    const bot = store.createBot(fields, { seedMessages: false });
    assert.ok(bot);
    store.patchBot(bot.id, { approvalMode: "ask", autoApprove: false, ...patch });
    ids[key] = { bot: bot.id, thread: store.bot(bot.id).threadId };
    if (task) store.patchTask(bot.id, ids[key].thread, task);
  }
  for (const { key, bot, title, patch = {}, raw } of spec.tasks ?? []) {
    const task = store.createTask(ids[bot].bot, title, false);
    assert.ok(task);
    if (Object.keys(patch).length) store.patchTask(ids[bot].bot, task.threadId, patch);
    if (raw) {
      Object.assign(store.bot(ids[bot].bot).tasks.find((one) => one.threadId === task.threadId), raw);
      store.patchTask(ids[bot].bot, task.threadId, { pinned: false });
    }
    ids[key] = { bot: ids[bot].bot, thread: task.threadId };
  }
  for (const { key, name, members, patch = {}, dm = false, setup } of spec.rooms ?? []) {
    const room = store.createGroup(name, members.map((member) => ids[member].bot), dm, undefined, setup);
    if (Object.keys(patch).length) store.patchGroup(room.id, patch);
    ids[key] = { room: room.id, thread: room.threadId };
  }
  for (const { thread, ...message } of spec.messages ?? []) {
    store.appendMessage(ids[thread].thread, { role: "user", kind: "text", ...message });
  }
  if (spec.places) writeFileSync(join(directory, "places-elsewhere.json"), JSON.stringify(spec.places));
  for (const key of spec.deleted ?? []) store.deleteTasks(ids[key].bot, [ids[key].thread]);
  if (spec.coordination) writeDepartmentCoordination(spec.coordination);
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  for (const name of REGISTRY_DB_FILES) rmSync(join(directory, name), { force: true });
  if (!existsSync(join(directory, "groups.json"))) writeFileSync(join(directory, "groups.json"), "[]");
  handFlip(directory, {});
  stampDataFormat(directory, "fixture", { reads: 3, writes: 3 });
} finally {
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  lease.release();
}
console.log(JSON.stringify(ids));
