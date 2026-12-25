// Seeds one bot whose conversations cover what the Bot API door reads back: replies, a pending card, an owner thread,
// a platform thread and an ordinary conversation. Run by bot-api-door.test.mjs inside the pinned Node tree.
import assert from "node:assert/strict";
import { existsSync, mkdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DATA_DIR } from "../../../../server/config.ts";
import { stampDataFormat } from "../../../../server/data-format.ts";
import { acquireDataDirLease } from "../../../../server/data-dir-lease.ts";
import { closeMessageDb } from "../../../../server/message-db.ts";
import { REGISTRY_DB_FILES } from "../../../../server/registry-db.ts";
import { closeThreadRows } from "../../../../server/registry-dual.ts";
import { flushLaterSaves } from "../../../../server/save-batch.ts";
import { Store } from "../../../../server/store.ts";
import { handFlip } from "../../../../server/testing/flipped-folder.ts";

const [directory] = process.argv.slice(2);
assert.equal(realpathSync(DATA_DIR), realpathSync(directory));
const lease = acquireDataDirLease(DATA_DIR);
const threads = {};
try {
  const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
  const bot = store.createBot({ name: "Door bot" }, { seedMessages: false });
  assert.ok(bot);
  store.patchBot(bot.id, { defaultBot: {}, approvalMode: "ask", autoApprove: false });
  const open = (name, patch) => {
    const task = store.createTask(bot.id, name, false, undefined, undefined, "ask");
    store.patchTask(bot.id, task.threadId, patch);
    threads[name] = task.threadId;
    return task.threadId;
  };
  const say = (thread, role, text, extra = {}) => store.appendMessage(thread, { role, kind: "text", text, ...extra });
  mkdirSync(join(directory, "attachments"), { recursive: true });
  writeFileSync(join(directory, "attachments", "stored.txt"), "stored words");
  const replies = open("replies", { botApi: true, outside: true });
  say(replies, "user", "first call", { via: "api" });
  say(replies, "bot", "answer one");
  say(replies, "user", "second call", { via: "api" });
  say(replies, "bot", "  answer two  ");
  say(replies, "bot", "   ");
  say(replies, "bot", "answer three", { attachments: [
    { kind: "image", path: "/nowhere/picture.png", mime: "image/png" },
    { kind: "image", path: "/nowhere/made.png", mime: "image/png", fromTool: true },
    { kind: "file", path: "/nowhere/notes.txt", mime: "text/plain", name: "notes.txt" },
    { kind: "file", path: join(directory, "attachments", "stored.txt"), mime: "text/plain", name: "stored.txt" },
  ] });
  say(replies, "user", "a person types here", {});
  say(replies, "bot", "an answer that stays in the app");
  const asked = open("asked", { botApi: true, outside: true });
  say(asked, "user", "do the thing", { via: "api" });
  say(asked, "bot", "I need approval");
  store.appendMessage(asked, { role: "bot", kind: "options", text: "Allow?", card: { requestId: "req-1", tool: "Bash" } });
  const answered = open("answered", { botApi: true, outside: true });
  say(answered, "user", "do another thing", { via: "api" });
  store.appendMessage(answered, { role: "bot", kind: "options", text: "Allow?", card: { requestId: "req-2", tool: "Bash", answered: true } });
  say(answered, "bot", "done after approval");
  const owner = open("owner", { botApi: true, botApiAsOwner: true, approvalMode: "full" });
  say(owner, "user", "owner words", { via: "api", apiAsOwner: true });
  say(owner, "bot", "owner answer");
  const platform = open("platform", { botApi: true, outside: true, botApiPlatform: true });
  say(platform, "user", "platform words", { via: "api" });
  const plain = open("plain", {});
  say(plain, "user", "a person's own question");
  const empty = open("empty", { botApi: true, outside: true });
  assert.ok(empty);
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  for (const name of REGISTRY_DB_FILES) rmSync(join(directory, name), { force: true });
  const groups = join(directory, "groups.json");
  if (!existsSync(groups)) writeFileSync(groups, "[]");
  handFlip(directory, {});
  stampDataFormat(directory, "fixture", { reads: 3, writes: 3 });
  threads.bot = bot.id;
  threads.main = store.bot(bot.id).threadId;
} finally {
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  lease.release();
}
console.log(JSON.stringify(threads));
