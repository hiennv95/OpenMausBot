import assert from "node:assert/strict";
import { existsSync, realpathSync, rmSync, writeFileSync, writeSync } from "node:fs";
import { join } from "node:path";
import { DATA_DIR } from "../../../../server/config.ts";
import { stampDataFormat } from "../../../../server/data-format.ts";
import { acquireDataDirLease } from "../../../../server/data-dir-lease.ts";
import { closeMessageDb, insertNotificationLog } from "../../../../server/message-db.ts";
import { roomThreadSummaries } from "../../../../server/message-db-thread-summaries.ts";
import { mainThreadToKeep } from "../../../../server/main-thread.ts";
import { REGISTRY_DB_FILES } from "../../../../server/registry-db.ts";
import { closeThreadRows } from "../../../../server/registry-dual.ts";
import { generationLine, readGenerationFile } from "../../../../server/registry-generation.ts";
import { taskCreationKey } from "../../../../server/send-idempotency.ts";
import { persistedTask } from "../../../../server/registry-store.ts";
import { flushLaterSaves } from "../../../../server/save-batch.ts";
import { Store } from "../../../../server/store.ts";
import { createShareHost } from "../../../../server/share.ts";
import { writeSectionContext } from "../../../../server/section-context.ts";
import { installSkill, setSkillEnabled } from "../../../../server/skills.ts";
import { handFlip, metaOf } from "../../../../server/testing/flipped-folder.ts";

const [directory, operation, title, extraTasks] = process.argv.slice(2);
assert.equal(realpathSync(DATA_DIR), realpathSync(directory));
assert.equal(process.env.HOME, directory);
const seed = ["seed", "seed-http", "seed-model", "seed-history", "seed-history-inline", "seed-snapshot", "seed-room-switch", "seed-room-chat", "seed-room-multi-chat", "seed-room-mentions", "seed-room-mention-routing", "seed-switched", "seed-switched-inline", "seed-task-defaults", "seed-task-defaults-inline", "seed-task-defaults-picked", "seed-archived", "seed-message-pin", "seed-message-pin-inline", "seed-automation-retry", "seed-automation-retry-inline", "seed-bot-api-threads", "seed-search", "seed-conversation-writes", "seed-conversation-writes-inline", "seed-prompt-soul", "seed-prompt-department", "seed-prompt-skills"].includes(operation);
const lease = acquireDataDirLease(DATA_DIR);
let result;
try {
  const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
  if (seed) {
    const bot = store.createBot({ name: "Rollback bot" }, { seedMessages: false });
    assert.ok(bot);
    store.patchBot(bot.id, { defaultBot: {} });
    const key = operation !== "seed"
      ? taskCreationKey(title, bot.id, { kind: "loopback", scopes: ["admin"] }, () => assert.fail("expected desktop caller"))
      : undefined;
    const task = store.createTask(bot.id, "First Node task", false, undefined, undefined, "ask", undefined, undefined, undefined, key);
    if (operation !== "seed") {
      store.patchBot(bot.id, { name: "Fixture Starter", approvalMode: "ask", autoApprove: false });
      store.patchTask(bot.id, task.threadId, { resumeCursors: { claude: "fixture-private-provider-cursor" } });
      if (operation !== "seed-room-chat" && operation !== "seed-room-multi-chat") {
        store.appendMessage(bot.threadId, { role: "user", kind: "text", text: "Persisted request" });
        store.appendMessage(bot.threadId, { role: "bot", kind: "text", text: "Persisted reply" });
      }
    }
    if (operation === "seed-prompt-soul") {
      store.patchBot(bot.id, { soul: "Answer in short haiku when asked for a poem.\nSign every report as Fixture Starter. \u00e9t\u00e9 \ud83d\udc2d" });
    }
    if (operation === "seed-prompt-department") {
      writeSectionContext("Research", "The Research department studies engine invocations.\nPrefer primary sources.");
      store.patchBot(bot.id, { section: "Research" });
      assert.ok(store.createBot({ name: "Peer Analyst", title: "Analyst", section: "Research" }, { seedMessages: false }));
    }
    if (operation === "seed-prompt-skills") {
      const content = "---\nname: weekly-recap\ndescription: Use when writing the weekly recap.\n---\n# Weekly recap\n\n1. List shipped work.\n";
      assert.ok(!("error" in installSkill(bot.id, "local:fixture", [{ path: "SKILL.md", content }])));
      assert.ok(!("error" in setSkillEnabled(bot.id, "weekly-recap", true)));
    }
    if (operation.startsWith("seed-task-defaults")) {
      store.patchBot(bot.id, { approvalMode: "custom", alwaysAllow: ["Read"] });
    }
    if (operation === "seed-task-defaults-picked") {
      store.patchBot(bot.id, { newThreadModel: { instanceId: "claude", model: "claude-opus-5" } });
    }
    if (operation === "seed-model") store.patchBot(bot.id, { modelSelection: { instanceId: "claude", model: "claude-opus-5", effort: "high" } });
    if (operation === "seed-http" && extraTasks !== undefined) {
      const count = Number(extraTasks);
      assert.ok(Number.isSafeInteger(count) && count >= 0 && count <= 498);
      for (let i = 0; i < count; i++) {
        store.createTask(bot.id, `Archived desktop conversation ${i + 1}`, false, undefined, undefined, "ask");
      }
    }
    if (operation === "seed-snapshot") {
      for (let i = 0; i < 225; i++) {
        store.appendMessage(bot.threadId, { role: i % 2 ? "bot" : "user", kind: "text", text: `Snapshot message ${i}` });
      }
      store.appendMessage(bot.threadId, { role: "bot", kind: "activity", tool: { name: "Example", output: "x".repeat(1024) } });
      store.appendMessage(bot.threadId, { role: "bot", kind: "screen", png: "c2NyZWVuIGZpeHR1cmU=" });
      const section = "Snapshot department";
      store.patchBot(bot.id, { section });
      const room = store.createGroup("Snapshot room", [bot.id], false, section, { completed: true });
      store.appendMessage(room.threadId, { role: "bot", kind: "activity", text: "A persisted room activity" });
      store.createGroup("Empty snapshot room", [bot.id], false, section, { completed: true });
    }
    let search;
    if (operation === "seed-search") {
      const say = (threadId, text, extra = {}) => store.appendMessage(threadId, { role: "user", kind: "text", text, ...extra });
      for (const text of [
        "The quick brown fox jumps over the lazy dog",
        "QUICK uppercase Quick mixed quick",
        "東京の天気は晴れです。明日も東京に行きます",
        "한국어 텍스트 검색 needle",
        "Ünïcödé ÉCOLE straße İstanbul ΟΔΥΣΣΕΥΣ Kelvin",
        "emoji 🐁 mouse 🐭 trap needle",
        `${"a".repeat(100)} needle in the middle ${"b".repeat(300)}\n\n  spaced   needle\tend`,
        `50% off_now \\ "quoted" (paren) * star AND OR NEAR(x y) term* ) "`,
        "  leading and trailing whitespace needle  ",
      ]) say(bot.threadId, text);
      store.appendMessage(bot.threadId, { role: "bot", kind: "text", text: "Signed needle reply", from: { botId: bot.id, name: "Search Helper" } });
      store.appendMessage(bot.threadId, { role: "bot", kind: "activity", tool: { name: "WebSearch", output: "needle output only" } });
      store.appendMessage(bot.threadId, { role: "bot", kind: "screen", png: "c2NyZWVuIGZpeHR1cmU=", text: "screen needle" });
      const second = store.createTask(bot.id, "Second search task", false, undefined, undefined, "ask");
      const kept = say(second.threadId, "branch needle original");
      say(second.threadId, "branch needle follow-up");
      store.branchMessage(second.threadId, kept.id, "branch needle edited");
      for (let i = 0; i < 110; i++) say(second.threadId, `bulk needle ${i}`);
      const section = "Search department";
      store.patchBot(bot.id, { section });
      const room = store.createGroup("Search room", [bot.id], false, section, { completed: true });
      store.appendMessage(room.threadId, { role: "bot", kind: "text", text: "room needle message", from: { botId: bot.id } });
      const saved = store.createGroupTask(room.id, "Saved room needle thread", false);
      say(saved.threadId, "room thread needle");
      search = { main: bot.threadId, second: second.threadId, room: room.threadId, roomThread: saved.threadId };
    }
    let roomSwitch;
    if (["seed-room-switch", "seed-room-chat", "seed-room-multi-chat", "seed-room-mentions", "seed-room-mention-routing"].includes(operation)) {
      const section = "Fixture department";
      store.patchBot(bot.id, { section });
      const members = [bot.id];
      let responder = bot.id;
      if (operation === "seed-room-multi-chat") {
        const lead = store.createBot({ name: "Fixture Room Lead", section }, { seedMessages: false });
        assert.ok(lead);
        store.patchBot(lead.id, { approvalMode: "ask", autoApprove: false });
        members.push(lead.id);
        responder = lead.id;
      }
      let named;
      if (operation === "seed-room-mention-routing") {
        named = ["Équipe", "Équipe Lead", "Équipe Lead"].map((name) => {
          const member = store.createBot({ name, section }, { seedMessages: false });
          assert.ok(member);
          store.patchBot(member.id, { approvalMode: "ask", autoApprove: false });
          members.push(member.id);
          return member.id;
        });
      }
      const defaultResponder = operation === "seed-room-mentions" ? { kind: "mentions" } : { kind: "member", botId: responder };
      const room = store.createGroup("Fixture room", members, false, section, { completed: true, defaultResponder });
      const saved = store.createGroupTask(room.id, "Saved room thread", false);
      store.appendMessage(saved.threadId, { role: "user", kind: "text", text: "First room prompt" });
      const original = store.appendMessage(saved.threadId, { role: "user", kind: "text", text: "Chosen room branch" });
      const leaf = store.appendMessage(saved.threadId, { role: "bot", kind: "screen", png: "c2NyZWVuIGZpeHR1cmU=" });
      store.branchMessage(saved.threadId, original.id, "Older activity on the discarded branch");
      assert.equal(store.setActiveLeaf(saved.threadId, original.id), leaf.id);
      store.markGroupThreadUnread(room.id, saved.threadId, true);
      store.markGroupThreadUnread(room.id, room.threadId, true);
      const originalThread = room.threadId;
      if (operation === "seed-room-mentions") store.switchGroupTask(room.id, saved.threadId);
      const other = store.createGroup("Other room", [bot.id], false, section, { completed: true });
      roomSwitch = { room: room.id, original: originalThread, saved: saved.threadId, leaf: leaf.id, otherThread: other.threadId, responder, named };
    }
    let archived;
    if (["seed-switched", "seed-switched-inline", "seed-task-defaults", "seed-task-defaults-inline", "seed-task-defaults-picked", "seed-archived"].includes(operation)) {
      const original = bot.threadId;
      assert.equal(store.keepMainThread(bot.id, (chosen) => mainThreadToKeep(store.tasks(bot.id), chosen, bot.threadId)), bot.threadId);
      const selected = store.createTask(bot.id, undefined, false, undefined, undefined, "ask");
      assert.ok(store.switchTask(bot.id, selected.threadId));
      store.appendMessage(selected.threadId, { role: "user", kind: "text", text: "Already selected in Node" });
      if (operation === "seed-archived") {
        store.patchTask(bot.id, original, { archivedAt: 0, unread: true });
        archived = original;
      }
    }
    if (operation === "seed-history" || operation === "seed-history-inline") {
      const messages = Array.from({ length: 225 }, (_, i) => ({
        id: `seed-line-${i}`, at: 1_700_000_000_000 + i, role: i % 2 ? "bot" : "user",
        kind: "text", text: `Line ${i}`,
        ...(i > 0 ? { parentId: `seed-line-${i - 1}` } : {}),
      }));
      messages.push({
        id: "alternate-step", at: 1_700_000_001_000, role: "bot", kind: "activity", parentId: "seed-line-25",
        tool: { name: "Example", output: "a".repeat(999) + "🐁 and more" },
      }, {
        id: "alternate-screen", at: 1_700_000_001_001, role: "bot", kind: "screen", parentId: "alternate-step",
        png: "c2NyZWVuIGZpeHR1cmU=", mime: "image/png",
      });
      store.importTranscript(task.threadId, messages, "seed-line-40");
    }
    let automation;
    if (operation === "seed-automation-retry" || operation === "seed-automation-retry-inline") {
      automation = store.appendMessage(bot.threadId, {
        role: "user", kind: "text", text: "[Wait finished: the build] Tell me how it went.\n",
        automated: true, waitId: "fixture-wait",
      });
      store.appendMessage(bot.threadId, { role: "bot", kind: "text", text: "Original wait result" });
    }
    let apiThreads;
    if (operation === "seed-bot-api-threads") {
      apiThreads = [false, true].map((owner) => {
        const task = store.createTask(bot.id, owner ? "Owner API call" : "Outside API call", false, undefined, undefined, "ask");
        store.patchTask(bot.id, task.threadId, owner ? { botApi: true, botApiAsOwner: true, approvalMode: "full" } : { botApi: true, outside: true });
        const message = store.appendMessage(task.threadId, {
          role: "user", kind: "text", text: "Original caller words", via: "api", ...(owner ? { apiAsOwner: true } : {}),
        });
        return { threadId: task.threadId, message };
      });
    }
    let conversation;
    if (operation === "seed-conversation-writes" || operation === "seed-conversation-writes-inline") {
      const held = store.createTask(bot.id, "Held conversation", false, undefined, undefined, "ask");
      store.appendMessage(held.threadId, { role: "user", kind: "text", text: "Held question" });
      const heldReply = store.appendMessage(held.threadId, { role: "bot", kind: "text", text: "Held reply" });
      store.patchTask(bot.id, held.threadId, { unread: true, heldUnread: heldReply.id });
      const unread = store.createTask(bot.id, "Unread conversation", false, undefined, undefined, "ask");
      store.appendMessage(unread.threadId, { role: "user", kind: "text", text: "Unread question" });
      const unreadReply = store.appendMessage(unread.threadId, { role: "bot", kind: "text", text: "Unread reply" });
      store.patchTask(bot.id, unread.threadId, { unread: true });
      const at = 1_700_000_000_000;
      const notification = (id, offset, threadId, extra = {}) => insertNotificationLog({
        id, at: at + offset, kind: "done", botId: bot.id, botName: "Fixture Starter", threadId,
        title: `Title ${id}`, body: `Body ${id}`, ...extra,
      });
      notification("note-held", 1, held.threadId);
      notification("note-unread-a", 2, unread.threadId);
      notification("note-unread-b", 3, unread.threadId, { avatarUrl: "/api/avatar.png" });
      notification("note-main", 4, bot.threadId);
      notification("note-other", 5, task.threadId);
      notification("note-recent", 9_000, task.threadId);
      conversation = { held: held.threadId, heldReply: heldReply.id, unread: unread.threadId, unreadReply: unreadReply.id };
    }
    if (operation === "seed-message-pin" || operation === "seed-message-pin-inline") {
      const initial = store.messagesFor(bot.threadId).find((message) => message.text === "Persisted request");
      assert.ok(initial);
      store.patchTask(bot.id, bot.threadId, { pinnedMessageId: initial.id });
      store.appendMessage(task.threadId, { role: "user", kind: "text", text: "Pin in another conversation" });
    }
    flushLaterSaves();
    closeThreadRows();
    closeMessageDb();
    for (const name of REGISTRY_DB_FILES) rmSync(join(directory, name), { force: true });
    const groups = join(directory, "groups.json");
    if (!existsSync(groups)) writeFileSync(groups, "[]");
    const inlineHistory = operation === "seed-task-defaults-inline" || operation === "seed-switched-inline" || operation === "seed-history-inline" || operation === "seed-automation-retry-inline" || operation === "seed-message-pin-inline" || operation === "seed-conversation-writes-inline";
    handFlip(directory, inlineHistory ? { layout: "json", stripFiles: false, generationFile: false, userVersion: 2 } : {});
    stampDataFormat(directory, "fixture", { reads: 3, writes: inlineHistory ? 2 : 3 });
    result = { bot: bot.id, active: store.bot(bot.id).threadId, firstTask: task.threadId, archived, automation, apiThreads, roomSwitch, search, conversation };
  } else if (operation === "inspect-template") {
    const host = createShareHost({
      dataDir: directory,
      botFolder: (id) => join(directory, "workspaces", id),
      publisher: { availability: () => "unavailable" },
    });
    const record = host.record(title);
    assert.ok(record && store.bots.some((bot) => bot.id === record.botId));
    result = { ...host.get(title), ...host.files(title) };
    host.shown(title, record.botId, "node-rollback-card");
  } else if (operation === "inspect-bot-roster") {
    const bots = store.bots.map((bot) => ({ ...bot, tasks: bot.tasks.map(persistedTask) }));
    const bot = store.bots.find((record) => record.name === title);
    const resumed = bot && store.createTask(bot.id, "Node after bot append", false, undefined, undefined, "ask");
    result = {
      bots, resumed: resumed && persistedTask(resumed),
      sections: store.sections,
      messages: bot && store.messagesFor(bot.threadId), undo: metaOf(directory, "undo") ?? null,
    };
  } else if (operation === "inspect-room-roster") {
    const room = store.groups.find((group) => group.name === title);
    const resumed = room && store.createGroupTask(room.id, "Node after room import", false);
    if (room) store.appendMessage(room.threadId, { role: "user", kind: "text", text: "Node wrote in the room" });
    const roomMessages = resumed ? ["First room note", "Second room note", "Last room note"].map(
      (text) => store.appendMessage(resumed.threadId, { role: "user", kind: "text", text }),
    ) : [];
    const archived = room && store.createGroupTask(room.id, "Archived discussion", false);
    if (room && archived) {
      const thread = archived.threadId;
      const first = store.appendMessage(thread, { role: "user", kind: "text", text: "z".repeat(399) + "🐭!" });
      store.appendMessage(thread, { role: "user", kind: "text", text: "old question" });
      const edited = store.branchMessage(thread, store.messagesFor(thread).at(-1).id, "edited question",
        undefined, { id: "tester", name: "Tester" });
      const responder = room.memberIds[0];
      store.appendMessage(thread, { role: "user", kind: "text", text: "aside", aside: true });
      store.appendMessage(thread, { role: "bot", kind: "text", text: "draft", turnId: "draft-turn", from: { botId: responder } });
      const answer = store.appendMessage(thread, { role: "bot", kind: "text", text: "a".repeat(199) + "🐭!",
        turnId: "draft-turn", turnTerminal: true, from: { botId: responder } });
      assert.equal(edited.parentId, first.id);
      assert.equal(store.messagesFor(thread).at(-1).id, answer.id);
      store.patchGroupTask(room.id, thread, { archivedAt: Date.now() });
    }
    result = {
      roomMessages, roomSummaries: roomThreadSummaries(room?.tasks.map((task) => task.threadId) ?? []),
      groups: store.groups.map((group) => ({ ...group, tasks: store.groupTasks(group.id).map(persistedTask) })),
      botCount: store.bots.length, sections: store.sections, resumed: resumed && persistedTask(resumed),
      undo: metaOf(directory, "undo") ?? null,
    };
  } else {
    const bot = store.bots[0];
    assert.ok(bot);
    const previous = bot.tasks.map(persistedTask);
    const write = operation === "write" || operation === "write-uncheckpointed";
    const task = write
      ? store.createTask(bot.id, title, false, undefined, undefined, "ask")
      : undefined;
    if (write) assert.ok(task);
    result = { active: bot.threadId, previous, task: task && persistedTask(task) };
    if (operation === "write-uncheckpointed") {
      flushLaterSaves();
      writeSync(1, `${JSON.stringify(result)}\n`);
      process.exit(0);
    }
    if (operation === "inspect-chat") result.messages = store.messagesFor(bot.threadId);
  }
} finally {
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  lease.release();
}
result.marker = readGenerationFile(directory) ?? { database: metaOf(directory, "database_id"), generation: Number(metaOf(directory, "generation")) };
result.databaseGeneration = Number(metaOf(directory, "generation"));
if (seed) {
  result.aheadMarker = generationLine({ database: result.marker.database, generation: result.marker.generation + 4 });
}
console.log(JSON.stringify(result));
