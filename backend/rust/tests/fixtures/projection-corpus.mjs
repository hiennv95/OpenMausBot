import assert from "node:assert/strict";
import { existsSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { importUpstream } from "../../../../verification/upstream-source.mjs";

const [directory, scenario] = process.argv.slice(2);
const [
  { DATA_DIR }, { stampDataFormat }, { acquireDataDirLease }, { closeMessageDb }, { REGISTRY_DB_FILES },
  { closeThreadRows }, { flushLaterSaves }, { Store }, { handFlip }, { ensureDefaultBot }, { insertNotificationLog },
] = await Promise.all([
  importUpstream("server/config.ts"), importUpstream("server/data-format.ts"), importUpstream("server/data-dir-lease.ts"),
  importUpstream("server/message-db.ts"), importUpstream("server/registry-db.ts"), importUpstream("server/registry-dual.ts"),
  importUpstream("server/save-batch.ts"), importUpstream("server/store.ts"), importUpstream("server/testing/flipped-folder.ts"),
  importUpstream("server/default-bot.ts"), importUpstream("server/message-db.ts"),
]);
assert.equal(realpathSync(DATA_DIR), realpathSync(directory));

const CLAUDE = { instanceId: "claude", model: "claude-sonnet-5" };
const OPUS = { instanceId: "claude", model: "claude-opus-5" };
const DAY = 86_400_000;

function talk(store, threadId, count, label = "line") {
  for (let i = 0; i < count; i++) {
    store.appendMessage(threadId, { role: i % 2 ? "bot" : "user", kind: "text", text: `${label} ${i}` });
  }
}

function bot(store, profile, patch = {}) {
  const made = store.createBot({ modelSelection: CLAUDE, ...profile }, { seedMessages: false });
  assert.ok(made);
  if (Object.keys(patch).length) assert.ok(store.patchBot(made.id, patch));
  return store.bot(made.id);
}

function task(store, botId, title, patch = {}, ...rest) {
  const made = store.createTask(botId, title, false, ...rest);
  assert.ok(made, title);
  if (Object.keys(patch).length) assert.ok(store.patchTask(botId, made.threadId, patch), title);
  return made;
}

const scenarios = {
  profiles(store) {
    const mascot = bot(store, {
      name: "Mascot", title: "Designer", description: "Draws things", soul: "Be kind.\n", color: "violet",
      mascotExpression: "happy", mascotBody: "blob", mascotFaceColor: "white", mascotBodyColor: "#aabbcc", mascotMaterial: "fluffy",
    }, {
      notifications: false, pinned: true, avatarCrop: "circle", avatarZoom: 1.5, avatarFocusX: 0.25, avatarFocusY: 0.75,
      replyStyle: "brief", voice: "alloy", memoryEnabled: false, toolsOff: ["pages"], browser: false, computer: "off",
      speakReplies: true, xResearch: true, outbound: { policy: "allow" }, fallback: [OPUS], imageModelSelection: OPUS,
      newThreadModel: OPUS, memoryUpkeep: false, cacheKeepWarm: true, helperModel: false, parkDirectMessages: true,
    });
    talk(store, mascot.threadId, 3, "mascot");
    for (const mode of ["ask", "edits", "auto", "full", "custom"]) {
      const one = bot(store, { name: `Level ${mode}` }, { approvalMode: mode, autoApprove: mode === "auto", alwaysAllow: ["Bash(ls:*)"] });
      talk(store, one.threadId, 1, mode);
    }
    bot(store, { name: "Legacy auto" }, { autoApprove: true });
    bot(store, { name: "Unset level" });
    const threads = bot(store, { name: "Thread levels" }, { approvalMode: "ask" });
    for (const mode of ["ask", "edits", "auto", "full", "custom"]) {
      task(store, threads.id, `Level ${mode} thread`, { approvalMode: mode, autoApprove: mode === "auto", alwaysAllow: mode === "custom" ? ["Read"] : [] });
    }
    task(store, threads.id, "Inherits", {});
    task(store, threads.id, "Own model", { modelSelection: OPUS });
    task(store, threads.id, "Bot model copy", { modelSelection: CLAUDE });
  },

  apps(store) {
    bot(store, { name: "Apps off" }, { composio: false });
    bot(store, { name: "Apps on" }, {
      composio: true, connectorTools: { gmail: { tools: "*" }, slack: { tools: ["SLACK_SEND_MESSAGE"] } },
      connectorScopes: { apps: { gmail: "read", notion: "write" } }, mcpServers: ["github", "filesystem"],
    });
    bot(store, { name: "No tools" }, { connectorTools: {}, mcpServers: [] });
    const hidden = bot(store, { name: "Hidden" }, { hidden: true });
    talk(store, hidden.threadId, 2, "hidden");
    const packaged = bot(store, { name: "Packaged" }, {
      installedPackage: {
        id: "pkg-1", name: "Inbox helper", release: "1.2.0", source: "file", installId: "install-1", agentKey: "helper",
        requiredApps: [{ slug: "gmail", name: "Gmail" }], suggestedApproval: null,
      },
      playbooks: [{ id: "playbook-1", name: "Morning", installId: "install-1" }],
    });
    const project = store.createProject(packaged.id, "Launch", "🚀");
    assert.ok(project);
    task(store, packaged.id, "In a project", {}, project.id);
  },

  chiefs(store) {
    const sales = bot(store, { name: "Sales chief", section: "Sales" });
    assert.ok(store.setChiefOfStaff(sales.id));
    const seller = bot(store, { name: "Seller", section: "Sales" });
    bot(store, { name: "Ops worker", section: "Ops" }, { managedSections: ["Sales"] });
    const lone = bot(store, { name: "Lone chief" });
    assert.ok(store.setChiefOfStaff(lone.id));
    store.patchBot(sales.id, { managedSections: ["Ops"] });
    const room = store.createGroup("Sales floor", [seller.id], false, "Sales", { completed: true, defaultResponder: { kind: "member", botId: seller.id } });
    talk(store, room.threadId, 2, "room");
    const opsRoom = store.createGroup("Ops floor", [sales.id], false, "Ops", { completed: true, defaultResponder: { kind: "everyone" } });
    talk(store, opsRoom.threadId, 1, "ops");
  },

  threads(store) {
    const owner = bot(store, { name: "Threads" });
    talk(store, owner.threadId, 60, "main");
    const archived = task(store, owner.id, "Archived", { archivedAt: Date.now() - DAY });
    talk(store, archived.threadId, 2);
    const pinned = task(store, owner.id, "Pinned", { pinned: true });
    const lines = (talk(store, pinned.threadId, 3), store.messagesFor(pinned.threadId));
    store.patchTask(owner.id, pinned.threadId, { pinnedMessageId: lines[1].id, lastReadMessageId: lines[0].id });
    task(store, owner.id, "Snoozed forever", { snoozedUntil: 0 });
    task(store, owner.id, "Snoozed later", { snoozedUntil: Date.now() + 365 * DAY });
    task(store, owner.id, "Snooze over", { snoozedUntil: Date.now() - DAY });
    task(store, owner.id, "Linked", { link: "https://github.com/example/repo/pull/7", linkAuto: true });
    task(store, owner.id, "Hand linked", { link: "https://github.com/example/repo/issues/9", linkAuto: false });
    const unread = task(store, owner.id, "Unread", { unread: true });
    talk(store, unread.threadId, 1, "unread");
    task(store, owner.id, "Held unread", { unread: false, heldUnread: "held-line" });
    task(store, owner.id, "Rewound", { rewound: true, cwd: "/tmp/project" });
    task(store, owner.id, "Pinned surface", { surface: "local", surfaceSource: "auto" });
    task(store, owner.id, "User surface", { surface: "local", surfaceSource: "user" });
    task(store, owner.id, "Usage", { usage: { inputTokens: 10, outputTokens: 20, costUsd: 0.5 } });
    task(store, owner.id, "Owner API", { botApi: true, botApiAsOwner: true, approvalMode: "full" });
    task(store, owner.id, "Outside API", { botApi: true, outside: true });
    const work = task(store, owner.id, undefined, {}, undefined, { botId: "someone", name: "Someone", kind: "work", at: Date.now() });
    talk(store, work.threadId, 2, "work");
    const chosen = task(store, owner.id, "Chosen main", {});
    store.patchBot(owner.id, { mainThreadChoice: chosen.threadId });
    const selected = task(store, owner.id, "Selected", { titleMode: "manual" });
    assert.ok(store.switchTask(owner.id, selected.threadId));
    talk(store, selected.threadId, 55, "selected");

    const fresh = bot(store, { name: "Fresh main" });
    const first = task(store, fresh.id, "New thread", {});
    talk(store, first.threadId, 1, "fresh");
    const auto = bot(store, { name: "Automatic title" });
    store.patchTask(auto.id, auto.threadId, { title: "Generated", titleMode: "automatic" });
    const kept = bot(store, { name: "Kept main" });
    const later = task(store, kept.id, "Later", {});
    talk(store, later.threadId, 1, "asked");
    store.keepMainThread(kept.id, () => later.threadId);
    store.patchBot(kept.id, { title: "keeps" });
  },

  rooms(store) {
    const a = bot(store, { name: "Ann", section: "Studio" });
    const b = bot(store, { name: "Ben", section: "Studio" });
    const c = bot(store, { name: "Cat" });
    const chief = bot(store, { name: "Studio chief", section: "Studio" });
    assert.ok(store.setChiefOfStaff(chief.id));
    const mentions = store.createGroup("Mentions", [a.id, b.id], false, "Studio", { completed: true, defaultResponder: { kind: "mentions" }, bulletin: "Read me" });
    talk(store, mentions.threadId, 55, "mentions");
    const saved = store.createGroupTask(mentions.id, "Second topic", false);
    talk(store, saved.threadId, 3, "topic");
    store.markGroupThreadUnread(mentions.id, saved.threadId, true);
    const old = store.createGroupTask(mentions.id, "Old topic", false);
    store.patchGroupTask(mentions.id, old.threadId, { archivedAt: Date.now() - DAY });
    store.patchGroupTask(mentions.id, saved.threadId, { pinned: true });
    store.createGroup("Auto", [a.id, c.id], false, undefined, { completed: false, defaultResponder: { kind: "auto", fallbackBotId: c.id } });
    store.createGroup("Auto plain", [b.id], false, "Studio", { completed: true, defaultResponder: { kind: "auto" } });
    const withChief = store.createGroup("With chief", [chief.id, a.id], false, "Studio", { completed: true });
    store.patchGroup(withChief.id, { description: "Planning", turnTimeoutMinutes: 15 });
    store.createGroup("Direct", [a.id, b.id], true);
    store.createGroup("Shrinks", ["deleted-bot", b.id], false, "Studio", { completed: true, defaultResponder: { kind: "member", botId: "deleted-bot" } });
  },
};

const legacy = {
  bots(records) {
    const [first, second] = records.filter((record) => !record.defaultBot);
    Object.assign(first, {
      busy: true, activity: "working", soulHash: "stale", peers: ["x"], approvePeerComms: true, cloudBackend: "mainframe",
      autoStartVps: "yes", approvalMode: "sometimes", avatarZoom: 1, avatarFocusX: 0.5, avatarFocusY: 1.23456, avatarCrop: "hexagon",
      avatarUrl: "https://example.com/tracker.png", managedSections: ["Nowhere"], outbound: { policy: "ask", extra: true },
      connectorScopes: { apps: { zoom: "read" } }, connectorTools: { highlevel: { tools: "*" }, gmail: { tools: "*" } },
      mainThreadKept: { id: first.tasks.at(-1).threadId, under: "former-choice" }, unread: true, rewound: true,
    });
    for (const one of first.tasks) {
      delete one.unread;
      Object.assign(one, { busy: true, activity: "working", turnStartedAt: 5 });
    }
    Object.assign(first.tasks[0], { approvalMode: "whatever", alwaysAllow: ["provider-tool:mcp__a__b", "Bash(ls:*)"] });
    first.tasks.at(-1).modelSelection = structuredClone(first.modelSelection);
    first.tasks.push({
      threadId: "legacy-work-thread", title: "@Sender · work", createdAt: Date.UTC(2026, 0, 1), updatedAt: Date.UTC(2026, 0, 1),
      resumeCursors: {}, unread: false, approvalMode: "ask", alwaysAllow: ["provider-tool:mcp__x__y"],
      openedBy: { botId: "sender", name: "Sender", kind: "work", at: Date.UTC(2026, 0, 1) },
    });
    first.alwaysAllow = ["Read"];
    Object.assign(second, {
      approvalGrant: { requestId: "grant-1", mode: "full", phase: "prepared" }, approvalMode: "full",
      chiefOfStaff: true, hidden: true, section: "Unlisted",
    });
    second.tasks[0].approvalMode = "custom";
    return records;
  },
  groups(records) {
    const [room] = records.filter((record) => !record.dm);
    Object.assign(room, { busyBotId: room.memberIds[0], turnStartedAt: 9, unread: true, lastReadMessageId: "legacy-read" });
    for (const one of room.tasks) delete one.unread;
    return records;
  },
};

async function finish(format) {
  flushLaterSaves();
  await new Promise((resolve) => setTimeout(resolve, 200));
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  if (format === 3) {
    for (const name of REGISTRY_DB_FILES) rmSync(join(directory, name), { force: true });
    const groups = join(directory, "groups.json");
    if (!existsSync(groups)) writeFileSync(groups, "[]");
    handFlip(directory);
    stampDataFormat(directory, "fixture", { reads: 3, writes: 3 });
  } else {
    stampDataFormat(directory, "fixture", { reads: 3, writes: 2 });
  }
}

const [name, layout] = scenario.split(":");
const lease = acquireDataDirLease(DATA_DIR);
try {
  const store = new Store(() => CLAUDE);
  ensureDefaultBot(store, { dataDir: DATA_DIR });
  const build = scenarios[name === "legacy" ? "rooms" : name];
  assert.ok(build, `unknown scenario ${name}`);
  build(store);
  for (const [index, one] of store.bots.entries()) {
    for (const [at, { threadId }] of (one.tasks ?? []).slice(0, 2).entries()) {
      insertNotificationLog({
        id: `note-${index}-${at}`, at: 1_700_000_000_000 + index * 10 + at, kind: "done", botId: one.id,
        botName: one.name, threadId, title: `Note ${index}.${at}`, body: "Corpus notification",
      });
    }
  }
  if (name === "legacy") {
    const extra = bot(store, { name: "Second legacy" });
    task(store, extra.id, "Elevated", { approvalMode: "full" });
  }
  await finish(layout === "inline" || name === "legacy" ? 2 : 3);
} finally {
  lease.release();
}
if (name === "chiefs") {
  const path = join(directory, "section-contexts.json");
  const catalog = JSON.parse(readFileSync(path, "utf8"));
  writeFileSync(path, JSON.stringify({
    ...catalog,
    contexts: { " Research ": { text: "Shared notes", updatedAt: 1 }, Sales: { text: "Sell well", updatedAt: 2 } },
    members: {
      Sales: [
        { id: "x", name: "  Ana  ", email: " Ana@Example.COM ", role: " Lead ", lead: true },
        { id: "ana@example.com", name: "Duplicate" },
        { id: " Bo ", name: "Bo" },
        { id: " ", name: "Cy Young!" },
      ],
      Empty: [],
    },
    coordination: { enabled: true, mode: "chiefs", reach: "chiefs" },
    defaults: { Ops: { approvalMode: "auto", mcpServers: [" github ", "github", "  "], soul: "  Be brief.  ", modelSelection: { instanceId: "claude", model: " claude-opus-5 ", effort: "high" } }, Idle: {} },
  }));
}
if (name === "legacy") {
  for (const [file, change] of [["bots.json", legacy.bots], ["groups.json", legacy.groups]]) {
    const path = join(directory, file);
    writeFileSync(path, JSON.stringify(change(JSON.parse(readFileSync(path, "utf8")))));
  }
  for (const marker of ["always-allow-recovered", "legacy-work-threads-follow-bot", "thread-model-copies-cleared", "asked-at-filled"]) {
    rmSync(join(directory, marker), { force: true });
  }
}
