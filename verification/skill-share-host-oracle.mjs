// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/skill-share-host-oracle.mjs
// The skills library host's share glue as pinned Node's index.ts runs it around skill_manage (the glue is repeated here,
// its words checked against the pinned source): the receipt's Share button, `auto` mode sharing a skill as it applies,
// the shared skill listed editable with its revision, a teammate's update and rename of it through skill_manage, their
// receipts and Undo, and the Skills page's Share route.
import assert from "node:assert/strict";
import { lstatSync, readdirSync, readFileSync, readlinkSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { importUpstream, upstreamPath } from "./upstream-source.mjs";

const given = process.env.OMB_DATA_DIR;
assert.ok(given, "set OMB_DATA_DIR to an empty temporary folder before the process starts");
const DATA = realpathSync(given);
const hide = (text) => text.split(DATA).join("<DATA>").split(given).join("<DATA>");

const skills = await importUpstream("server/skills.ts");
const { skillWriteRequest } = await importUpstream("server/skill-patch.ts");
const { skillCardCopy, skillRequestData, previousSkillVersion, parseSkillManageReferences } = await importUpstream("server/skill-request-card.ts");
const { createSkillsLibraryHost } = await importUpstream("server/host/skills-library.ts");
const { appendDecision, flushDecisionLog } = await importUpstream("server/decision-log.ts");
const { learnSource } = await importUpstream("server/skill-learn.ts");
const { personRuleSkillTexts } = await importUpstream("server/skills-index.ts");
const { appliesNow, skillImportApplies, UNDO_STALE } = await importUpstream("server/direct-apply.ts");
const { DATA_DIR } = await importUpstream("server/config.ts");

const index = readFileSync(upstreamPath("server/index.ts"), "utf8");
for (const words of [
  'if (action === "update" && skillsHost.editable(from.id, targetName)) return references.length ? json(res, 400, { error: "A skill shared through the team library cannot keep reference files yet; put that guidance in SKILL.md." }) : json(res, ...skillsHost.harnessUpdate(from, fromThreadId, targetName, skillMd, body.gist, body.base_revision, level));',
  'if (received.action === "rename") { const renamed = skillsHost.harnessRename(from, fromThreadId, typeof received.skill_name === "string" ? received.skill_name.trim() : "", typeof received.new_name === "string" ? received.new_name.trim() : "", received.base_revision, appliesDirectly(from.id, fromThreadId)); return json(res, renamed[0], renamed[1]); }',
  'return "error" in applied ? applied : skillsHost.afterOwnApply(from.id, threadId, staged, applied);',
  'if (request.shared) return skillsHost.undoReceipt(botId, threadId, message, { ...request, action, shared: request.shared });',
  'const skills = skillsHost.harnessListing(from.id, listBotSkills(from, from.threadId, false));',
]) assert.ok(index.includes(words), words);

const team = { people: ["a@example.com", "@team.example"] };
const bots = [
  { id: "bot-a", name: "Ada", color: "#123456", threadId: "t-a", visibility: team, modelSelection: { instanceId: "none" } },
  { id: "bot-b", name: "Bea", color: "#654321", threadId: "t-b", visibility: team, modelSelection: { instanceId: "none" } },
];
const messages = new Map();
let nextId = 0;
const store = {
  get bots() { return bots; },
  botsUnreadable: false,
  bot: (id) => bots.find((b) => b.id === id),
  botByThread: (threadId) => bots.find((b) => b.threadId === threadId),
  taskByThread: () => undefined,
  groupByThread: () => undefined,
  patchBot: (id, patch) => { Object.assign(bots.find((b) => b.id === id), patch); },
  appendMessage: (threadId, message) => {
    const row = { id: `m${++nextId}`, ...message };
    messages.set(threadId, [...(messages.get(threadId) ?? []), row]);
    return row;
  },
  patchMessage: (threadId, id, patch) => {
    const list = messages.get(threadId) ?? [];
    const at = list.findIndex((m) => m.id === id);
    if (at < 0) return undefined;
    list[at] = { ...list[at], ...patch };
    return list[at];
  },
  messagesFor: (threadId) => messages.get(threadId) ?? [],
};
const cfg = { features: { skillsLibrary: true, shareLearnedSkills: "ask" } };
let guest = false;
const owns = (botId, threadId) => store.bot(botId)?.threadId === threadId;
const appliesDirectly = (botId, threadId) => appliesNow({ fullAccess: false, ownerMustConfirm: guest || !owns(botId, threadId) });

function appendSkillRequestCard(args) {
  const copy = skillCardCopy(args.staged);
  const payload = skillRequestData(args), requestId = payload.requestId;
  const from = store.bot(args.botId);
  store.appendMessage(args.threadId, {
    role: "bot", kind: "options", from: from ? { botId: from.id, name: from.name, color: from.color } : undefined,
    card: {
      title: copy.title, subtitle: copy.subtitle,
      options: args.applied ? [] : [args.staged.action === "create" ? "Enable" : args.staged.action === "rename" ? "Rename" : "Update", "Deny"],
      ...(args.applied ? { answered: "allow", autoApplied: true, title: args.staged.action === "rename" ? `Skill "${args.staged.from}" renamed to "${args.staged.name}"` : `Skill "${args.staged.name}" ${args.staged.action === "create" ? "enabled" : "updated"}` } : {}),
      requestId, tool: copy.tool, skillRequest: payload,
    },
  });
  return { requestId, summary: args.staged.action === "rename" ? `Renamed skill "${args.staged.from}" to "${args.staged.name}".` : `${copy.title} ${args.staged.gist}`.trim() };
}
const host = createSkillsLibraryHost({ store, cfg, appendSkillRequestCard });

function applyOwnStagedSkill(from, threadId, staged, direct) {
  const previous = previousSkillVersion(from.id, staged);
  const applied = skills.applySkillWriteWithReceipt(from.id, staged, () => {
    const receipt = appendSkillRequestCard({ botId: from.id, threadId, staged, applied: true, previous });
    appendDecision(DATA_DIR, { threadId, requestId: receipt.requestId, botId: from.id, botName: from.name, tool: "stage_skill", summary: receipt.summary, decision: "auto-approved", source: direct });
  });
  if ("error" in applied) skills.rejectStagedSkillWrite(from.id, staged.id);
  return "error" in applied ? applied : host.afterOwnApply(from.id, threadId, staged, applied);
}

function stage(botId, raw) {
  const from = store.bot(botId), threadId = from.threadId;
  const received = skillWriteRequest(raw, (name) => host.readBotSkillFile(from, name), () => personRuleSkillTexts(from.id));
  if ("patchError" in received) return [422, { error: received.patchError }];
  if (received.action === "rename") return host.harnessRename(from, threadId, typeof received.skill_name === "string" ? received.skill_name.trim() : "", typeof received.new_name === "string" ? received.new_name.trim() : "", received.base_revision, appliesDirectly(from.id, threadId));
  const body = received;
  const level = appliesDirectly(from.id, threadId), direct = skillImportApplies(level, false, false);
  const action = body.action;
  const skillMd = typeof body.skill_md === "string" ? body.skill_md : "";
  const source = typeof body.source === "string" ? body.source.trim() : "";
  const targetName = typeof body.skill_name === "string" ? body.skill_name.trim() : "";
  const references = parseSkillManageReferences(body.references);
  if ("error" in references) return [400, references];
  if (action === "update" && host.editable(from.id, targetName)) return references.length ? [400, { error: "A skill shared through the team library cannot keep reference files yet; put that guidance in SKILL.md." }] : host.harnessUpdate(from, threadId, targetName, skillMd, body.gist, body.base_revision, level);
  const staged = skills.stageSkillWrite(from.id, { action, targetName: targetName || undefined, files: [{ path: "SKILL.md", content: skillMd }, ...references], gist: typeof body.gist === "string" ? body.gist : undefined, source: learnSource(source) });
  if ("error" in staged) return [422, { error: staged.error }];
  const applied = applyOwnStagedSkill(from, threadId, staged, direct);
  if ("error" in applied) return [422, { state: "failed", error: applied.error }];
  return [201, { state: "applied", stagedId: staged.id, name: staged.name, action: staged.action, gist: staged.gist, warnings: staged.warnings, ...applied, summary: `Skill ${staged.name} ${staged.action === "create" ? "enabled" : "updated"}.` }];
}

function undo(botId, requestId) {
  const threadId = store.bot(botId).threadId;
  const message = store.messagesFor(threadId).find((m) => m.card?.requestId === requestId);
  assert.ok(message, `no receipt ${requestId}`);
  const card = message.card, request = card.skillRequest;
  if (card.undone) return [200, { state: "already_undone" }];
  if (!card.autoApplied || card.answered !== "allow") return [409, { error: "Only a change that applied on its own can be undone here." }];
  if (request.botId !== botId || request.threadId !== threadId) return [403, { error: "this skill request belongs to a different bot" }];
  const action = request.action;
  let result;
  if (action === "rename") result = host.undoRename(botId, threadId, message, { ...request, action });
  else if (request.shared) result = host.undoReceipt(botId, threadId, message, { ...request, action, shared: request.shared });
  else {
    const undone = skills.undoSkillWrite(botId, { stagedId: request.stagedId, name: request.name, action, ...(request.previous ? { previous: { skillMd: request.previous.preview, source: request.previous.source, references: request.previous.references ?? [] } } : {}) });
    if ("stale" in undone) return [409, { error: UNDO_STALE, stale: true }];
    if ("error" in undone) return [409, { error: undone.error }];
    store.patchMessage(threadId, message.id, { card: { ...card, undone: true } });
    return [200, { state: "undone" }];
  }
  return result.state === "invalid" ? [result.status, { error: result.error, ...(result.stale ? { stale: true } : {}) }] : [200, { state: result.state }];
}

const shareRoute = (botId, name) => {
  if (host.mode() === "off") return [404, { error: "sharing learned skills is not enabled" }];
  const shared = host.shareFromBot(botId, name);
  return "error" in shared ? [422, { error: shared.error }] : [200, { ok: true, shared }];
};
const fromReceipt = (threadId, requestId) => {
  const result = host.shareFromReceipt(threadId, requestId);
  return result.ok ? [200, { ok: true, shared: result.shared }] : [result.status, { error: result.error }];
};
const listing = (botId) => {
  const from = store.bot(botId);
  return [200, host.harnessListing(from.id, host.listBotSkills(from, from.threadId, false)).map(({ name, editable, revision, enabled }) => ({ name, editable, ...(revision ? { revision } : {}), enabled }))];
};

const tree = () => {
  const out = [];
  const walk = (dir) => {
    for (const name of readdirSync(dir).sort()) {
      const full = join(dir, name);
      const info = lstatSync(full);
      const path = full.replace(DATA, "<DATA>");
      if (info.isSymbolicLink()) out.push({ path, kind: "link", target: hide(readlinkSync(full)) });
      else if (info.isDirectory()) { out.push({ path, kind: "dir" }); if (name !== "link-removal") walk(full); }
      else if (!full.includes("/decisions/") && !path.includes("/staged/")) out.push({ path, kind: "file", mode: info.mode & 0o777, text: hide(readFileSync(full, "utf8")) });
    }
  };
  walk(DATA);
  return out;
};

const md = (name, description, body = "") => `---\nname: ${name}\ndescription: ${description}\n---\n\n# ${name}\n${body}`;
const recap = md("recap-notes", "Use when writing meeting recaps.", "\n1. List who came.\n");
const receipts = {};
const OPS = [
  { label: "Ada learns the recap skill", op: "stage", bot: "bot-a", body: { action: "create", skill_md: recap, source: "conversation", gist: "Recaps" }, keep: "create" },
  { label: "Bea's listing before the share", op: "listing", bot: "bot-b" },
  { label: "share from a receipt not there", op: "receipt", thread: "t-a", request: "nope" },
  { label: "share from the receipt", op: "receipt", thread: "t-a", receipt: "create" },
  { label: "share from the receipt again", op: "receipt", thread: "t-a", receipt: "create" },
  { label: "Bea's listing after the share", op: "listing", bot: "bot-b" },
  { label: "Bea updates it without a revision", op: "stage", bot: "bot-b", body: { action: "update", skill_name: "recap-notes", skill_md: md("recap-notes", "Use when writing meeting recaps.", "\n1. List who came.\n2. Note decisions.\n"), source: "conversation" } },
  { label: "Bea updates it with references", op: "stage", bot: "bot-b", body: { action: "update", skill_name: "recap-notes", skill_md: recap, source: "conversation", references: [{ path: "references/x.md", content: "X.\n" }] } },
  { label: "Bea updates it with an old revision", op: "stage", bot: "bot-b", body: { action: "update", skill_name: "recap-notes", skill_md: md("recap-notes", "Use when writing meeting recaps.", "\n1. List who came.\n2. Note decisions.\n"), source: "conversation", base_revision: "aaaaaaaaaaaa", gist: "Decisions  too" } },
  { label: "Bea updates it", op: "stage", bot: "bot-b", body: { action: "update", skill_name: "recap-notes", skill_md: md("recap-notes", "Use when writing meeting recaps.", "\n1. List who came.\n2. Note decisions.\n"), source: "conversation", base_revision: "$revision:recap-notes", gist: "Decisions  too" }, keep: "update" },
  { label: "Bea undoes her update", op: "undo", bot: "bot-b", receipt: "update" },
  { label: "Bea undoes it again", op: "undo", bot: "bot-b", receipt: "update" },
  { label: "Bea renames it with an old revision", op: "stage", bot: "bot-b", body: { action: "rename", skill_name: "recap-notes", new_name: "meeting-recaps", base_revision: "aaaaaaaaaaaa" } },
  { label: "Bea renames a skill she does not have", op: "stage", bot: "bot-b", body: { action: "rename", skill_name: "ghost", new_name: "other", base_revision: "aaaaaaaaaaaa" } },
  { label: "Bea renames it", op: "stage", bot: "bot-b", body: { action: "rename", skill_name: "recap-notes", new_name: "meeting-recaps", base_revision: "$revision:recap-notes" }, keep: "rename" },
  { label: "Bea undoes the rename", op: "undo", bot: "bot-b", receipt: "rename" },
  { op: "mode", value: "auto" },
  { label: "Ada learns twin notes in auto mode", op: "stage", bot: "bot-a", body: { action: "create", skill_md: md("twin-notes", "Use for twin notes."), source: "conversation" }, keep: "auto" },
  { label: "Ada undoes the shared create", op: "undo", bot: "bot-a", receipt: "auto" },
  { label: "share a skill Ada does not have", op: "route", bot: "bot-a", name: "ghost" },
  { label: "share recap from the Skills page", op: "route", bot: "bot-a", name: "recap-notes" },
  { label: "Ada learns a quiet skill", op: "stage", bot: "bot-a", body: { action: "create", skill_md: md("quiet-notes", "Use when quiet."), source: "conversation" }, keep: "quiet" },
  { op: "mode", value: "off" },
  { label: "share with sharing off", op: "route", bot: "bot-a", name: "quiet-notes" },
  { label: "share a receipt with sharing off", op: "receipt", thread: "t-a", receipt: "quiet" },
  { label: "Bea's listing with sharing off", op: "listing", bot: "bot-b" },
];
const steps = [];
const revision = (name) => JSON.parse(readFileSync(join(DATA, "skills-library", "index.json"), "utf8"))[name].sha256.slice(0, 12);
for (const op of OPS) {
  if (op.op === "mode") { cfg.features.shareLearnedSkills = op.value; steps.push({ ...op }); continue; }
  const before = new Map([...messages].map(([k, v]) => [k, v.length]));
  let status, answer;
  if (op.op === "stage") {
    const body = { ...op.body, ...(op.body.base_revision?.startsWith("$revision:") ? { base_revision: revision(op.body.base_revision.slice(10)) } : {}) };
    [status, answer] = stage(op.bot, body);
  } else if (op.op === "listing") [status, answer] = listing(op.bot);
  else if (op.op === "receipt") [status, answer] = fromReceipt(op.thread, op.request ?? receipts[op.receipt]);
  else if (op.op === "undo") { try { [status, answer] = undo(op.bot, receipts[op.receipt]); } catch (error) { console.error(JSON.stringify(steps.map((s) => [s.label, s.status, s.answer]), null, 0).slice(0, 4000)); throw error; } }
  else [status, answer] = shareRoute(op.bot, op.name);
  await flushDecisionLog(DATA_DIR);
  const appended = [...messages].flatMap(([thread, list]) => list.slice(before.get(thread) ?? 0).map((m) => ({ thread, ...m })));
  if (op.keep) receipts[op.keep] = appended.at(-1)?.card?.requestId;
  steps.push({ ...op, status, answer: JSON.parse(hide(JSON.stringify(answer))), appended: JSON.parse(hide(JSON.stringify(appended))),
    cards: JSON.parse(hide(JSON.stringify([...messages].flatMap(([thread, list]) => list.map((m) => ({ thread, ...m })))))),
    assigned: bots.map((bot) => [bot.id, bot.assignedSkills ?? null]), tree: tree() });
}
const decisions = readdirSync(join(DATA, "decisions")).flatMap((name) => readFileSync(join(DATA, "decisions", name), "utf8").trim().split("\n").map((line) => JSON.parse(line)));
process.stdout.write(`${JSON.stringify({ upstream: "pinned", bots: bots.map(({ id, name, color, threadId }) => ({ id, name, color, threadId })), team, steps, decisions: decisions.map(({ at: _at, ...row }) => row) }, null, 1)}\n`);
process.exit(0);
