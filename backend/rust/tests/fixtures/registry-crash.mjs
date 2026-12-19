import assert from "node:assert/strict";
import { existsSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { importUpstream } from "../../../../verification/upstream-source.mjs";

const [
  { DATA_DIR }, { stampDataFormat }, { acquireDataDirLease }, { closeMessageDb }, { REGISTRY_DB_FILES },
  { activeFlippedRegistry, closeThreadRows }, { flippedFaults }, { flushLaterSaves }, { Store }, { handFlip },
] = await Promise.all([
  importUpstream("server/config.ts"), importUpstream("server/data-format.ts"), importUpstream("server/data-dir-lease.ts"),
  importUpstream("server/message-db.ts"), importUpstream("server/registry-db.ts"), importUpstream("server/registry-dual.ts"),
  importUpstream("server/registry-flipped-io.ts"), importUpstream("server/save-batch.ts"), importUpstream("server/store.ts"),
  importUpstream("server/testing/flipped-folder.ts"),
]);
const [directory, mode] = process.argv.slice(2);
assert.equal(realpathSync(DATA_DIR), realpathSync(directory));
const lease = acquireDataDirLease(DATA_DIR);
const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
const die = () => {
  process.kill(process.pid, "SIGKILL");
  for (;;) {}
};

if (mode === "seed" || mode === "seed-inline") {
  const nova = store.createBot({ name: "Nova" }, { seedMessages: false });
  store.patchBot(nova.id, { defaultBot: {} });
  const sol = store.createBot({ name: "Sol" }, { seedMessages: false });
  const first = store.createTask(nova.id, "First Node task", false, undefined, undefined, "ask");
  store.appendMessage(nova.threadId, { role: "user", kind: "text", text: "Persisted request" });
  store.appendMessage(nova.threadId, { role: "bot", kind: "text", text: "Persisted reply" });
  store.appendMessage(first.threadId, { role: "user", kind: "text", text: "In the second conversation" });
  store.appendMessage(sol.threadId, { role: "user", kind: "text", text: "Sol keeps this" });
  const room = store.createGroup("Crash room", [nova.id, sol.id], false, undefined, { completed: true });
  store.appendMessage(room.threadId, { role: "user", kind: "text", text: "Said in the room" });
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  for (const name of REGISTRY_DB_FILES) rmSync(join(directory, name), { force: true });
  const groups = join(directory, "groups.json");
  if (!existsSync(groups)) writeFileSync(groups, "[]");
  if (mode === "seed") {
    handFlip(directory);
    stampDataFormat(directory, "fixture", { reads: 3, writes: 3 });
  } else stampDataFormat(directory, "fixture");
  lease.release();
  console.log(JSON.stringify({ nova: nova.id, sol: sol.id, room: room.id, first: first.threadId }));
  process.exit(0);
}

const nova = store.bots.find((bot) => bot.name === "Nova");
const sol = store.bots.find((bot) => bot.name === "Sol");
const [room] = store.groups.filter((group) => !group.dm);
assert.ok(nova && sol && room);
if (mode === "after-row-commit") {
  flippedFaults.afterCommit = die;
  store.patchTask(nova.id, nova.tasks.at(-1).threadId, { title: "Retitled just before the crash" });
} else if (mode === "record-before-rename" || mode === "record-after-rename") {
  if (mode === "record-before-rename") flippedFaults.afterCommit = die;
  else flippedFaults.afterRename = die;
  store.patchBot(nova.id, { name: "Renamed in the crashed save" });
} else if (mode === "task-before-rename") {
  flippedFaults.afterCommit = die;
  store.createTask(nova.id, "Made in the crashed save", true, undefined, undefined, "ask");
} else if (mode === "delete-bot-before-rename") {
  flippedFaults.afterCommit = die;
  store.deleteBot(sol.id);
} else if (mode === "delete-room-before-rename") {
  flippedFaults.afterCommit = die;
  store.deleteGroup(room.id);
} else if (mode === "between-two-renames") {
  const registry = activeFlippedRegistry();
  assert.ok(registry);
  const bots = registry.loadBots(), groups = registry.loadGroups();
  flippedFaults.afterRename = (file) => { if (file === "bots") die(); };
  registry.batch(() => {
    bots[0].name = "Half";
    registry.upsertThreads({ kind: "bot", id: bots[0].id }, [], "pass", () => registry.writeBots(bots, true));
    const shared = groups.find((group) => !group.dm);
    shared.name = "Half";
    registry.upsertThreads({ kind: "group", id: shared.id }, [], "pass", () => registry.writeGroups(groups));
  });
} else {
  throw new Error(`unknown mode ${mode}`);
}
console.log("not killed");
