// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/skill-manage-oracle.mjs
// skill_manage: the steps of POST /api/internal/skills/stage after its gates, as pinned Node's index.ts runs them with its own
// skill store, switch host, card copy and decision log (the index.ts glue is repeated here, its words checked against the
// pinned source), then the person's answer on a switch card and Undo from each receipt.
import assert from "node:assert/strict";
import { lstatSync, mkdirSync, readdirSync, readFileSync, readlinkSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { importUpstream, upstreamPath } from "./upstream-source.mjs";

const given = process.env.OMB_DATA_DIR;
assert.ok(given, "set OMB_DATA_DIR to an empty temporary folder before the process starts");
const DATA = realpathSync(given);
const hide = (text) => text.split(DATA).join("<DATA>").split(given).join("<DATA>");

const skills = await importUpstream("server/skills.ts");
const { skillWriteRequest } = await importUpstream("server/skill-patch.ts");
const { skillCardCopy, skillRequestData, previousSkillVersion, parseSkillManageReferences } = await importUpstream("server/skill-request-card.ts");
const { createSkillSwitchHost } = await importUpstream("server/host/skill-switch-host.ts");
const { createSkillsLibraryHost } = await importUpstream("server/host/skills-library.ts");
const { appendDecision, flushDecisionLog } = await importUpstream("server/decision-log.ts");
const { learnSource } = await importUpstream("server/skill-learn.ts");
const { personRuleSkillTexts } = await importUpstream("server/skills-index.ts");
const { appliesNow, skillImportApplies, UNDO_STALE } = await importUpstream("server/direct-apply.ts");
const { storeImportedSkills } = await importUpstream("server/imported-skills.ts");
const { createHash } = await import("node:crypto");

const index = readFileSync(upstreamPath("server/index.ts"), "utf8");
const said = (text) => { assert.ok(index.includes(text), text); return text; };

const bots = [{ id: "bot-a", name: "Ada", color: "#123456", threadId: "t-a", modelSelection: { instanceId: "none" } }];
const messages = new Map();
let nextId = 0;
const store = {
  bots,
  bot: (id) => bots.find((b) => b.id === id),
  taskByThread: () => undefined,
  groupByThread: () => undefined,
  patchBot: () => {},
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
const cfg = { features: {} };
const host = createSkillsLibraryHost({ store, cfg, appendSkillRequestCard: () => ({ requestId: "x", summary: "" }) });
let guest = false;
const owns = (botId, threadId) => threadId === "t-a" || threadId === "t-guest";
const persistence = (botId, threadId, opensCard = true) => {
  if (!store.bot(botId)) return { ok: false, status: 403, error: "unknown sender" };
  if (!owns(botId, threadId)) return { ok: false, status: 403, error: "source conversation does not belong to sender" };
  if (!opensCard) return { ok: true };
  const open = store.messagesFor(threadId).filter((m) => (m.card?.skillRequest?.botId === botId || m.card?.skillBatch?.botId === botId) && !m.card.answered && !m.card.dismissed).length;
  return open >= 8 ? { ok: false, status: 429, error: said("confirm or cancel an existing learned-skill card first") } : { ok: true };
};
const skillSwitch = createSkillSwitchHost({ store, dataDir: DATA, persistence, listBotSkills: (bot) => host.listBotSkills(bot), readBotSkillFile: host.readBotSkillFile, noteSkillChange: () => {} });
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

function applyOwnStagedSkill(from, threadId, staged, direct) {
  const previous = previousSkillVersion(from.id, staged);
  const applied = skills.applySkillWriteWithReceipt(from.id, staged, () => {
    const receipt = appendSkillRequestCard({ botId: from.id, threadId, staged, applied: true, previous });
    appendDecision(DATA, { threadId, requestId: receipt.requestId, botId: from.id, botName: from.name, tool: "stage_skill", summary: receipt.summary, decision: "auto-approved", source: direct });
  });
  if ("error" in applied) skills.rejectStagedSkillWrite(from.id, staged.id);
  return applied;
}

/** POST /api/internal/skills/stage after the gates and the body checks, for create, update, patch and the switches. */
function stage(threadId, raw) {
  const from = store.bot("bot-a");
  const received = skillWriteRequest(raw, (name) => host.readBotSkillFile(from, name), () => personRuleSkillTexts(from.id));
  if ("patchError" in received) return [422, { error: received.patchError }];
  if (!owns(from.id, threadId)) return [403, { error: said("source conversation does not belong to sender") }];
  if (["enable", "disable", "delete"].includes(received.action)) {
    const staged = skillSwitch.stage(from, threadId, received.action, received, appliesDirectly(from.id, threadId));
    return [staged.status, staged.body];
  }
  const body = received;
  const level = appliesDirectly(from.id, threadId), direct = skillImportApplies(level, false, false);
  const p = persistence(from.id, threadId, !direct);
  if (!p.ok) return [p.status, { error: p.error }];
  const action = body.action === "create" || body.action === "update" ? body.action : "";
  if (!action) return [400, { error: said('action must be "create", "update" or "import"') }];
  const skillMd = typeof body.skill_md === "string" ? body.skill_md : "";
  if (!skillMd.trim()) return [400, { error: 'skill_manage needs skill_md: the full SKILL.md including YAML frontmatter, for example ---\\nname: file-expense\\ndescription: Files an expense in the company portal.\\n---\\n\\n# File expense\\n' }];
  const source = typeof body.source === "string" ? body.source.trim() : "";
  if (!source) return [400, { error: said('source must be a URL, folder, or "conversation"') }];
  const targetName = typeof body.skill_name === "string" ? body.skill_name.trim() : "";
  if (action === "update" && !targetName) return [400, { error: said("skill_name is required when action is update") }];
  const references = parseSkillManageReferences(body.references);
  if ("error" in references) return [400, references];
  const staged = skills.stageSkillWrite(from.id, { action, targetName: targetName || undefined, files: [{ path: "SKILL.md", content: skillMd }, ...references], gist: typeof body.gist === "string" ? body.gist : undefined, source: learnSource(source) });
  if ("error" in staged) return [422, { error: staged.error }];
  const applied = applyOwnStagedSkill(from, threadId, staged, direct);
  if ("error" in applied) return [422, { state: "failed", error: applied.error }];
  return [201, { state: "applied", stagedId: staged.id, name: staged.name, action: staged.action, gist: staged.gist, warnings: staged.warnings, ...applied, summary: `Skill ${staged.name} ${staged.action === "create" ? "enabled" : "updated"}.` }];
}

function undo(threadId, requestId) {
  const message = store.messagesFor(threadId).find((m) => m.card?.requestId === requestId);
  const card = message.card, request = card.skillRequest, botId = "bot-a";
  if (card.undone) return [200, { state: "already_undone" }];
  if (!card.autoApplied || card.answered !== "allow") return [409, { error: "Only a change that applied on its own can be undone here." }];
  if (["enable", "disable", "delete"].includes(request.action)) {
    const result = skillSwitch.undo(botId, threadId, message, request);
    return result.state === "invalid" ? [result.status, { error: result.error, ...(result.stale ? { stale: true } : {}) }] : [200, { state: result.state }];
  }
  const undone = skills.undoSkillWrite(botId, { stagedId: request.stagedId, name: request.name, action: request.action,
    ...(request.previous ? { previous: { skillMd: request.previous.preview, source: request.previous.source, references: request.previous.references ?? [] } } : {}) });
  if ("stale" in undone) return [409, { error: UNDO_STALE, stale: true }];
  if ("error" in undone) return [409, { error: undone.error }];
  store.patchMessage(threadId, message.id, { card: { ...card, undone: true } });
  return [200, { state: "undone" }];
}

function resolve(threadId, requestId, behavior, reviewed) {
  const message = store.messagesFor(threadId).find((m) => m.card?.requestId === requestId);
  const result = skillSwitch.resolve({ botId: "bot-a", botName: "Ada", threadId, requestId, behavior, reviewedSha256: reviewed }, message.id, message.card, message.card.skillRequest);
  return "error" in result ? [result.status, { error: result.error }] : [200, { outcome: result.outcome, ...(result.alreadySettled ? { alreadySettled: true } : {}) }];
}

// A skill brought in from this computer, and one installed from a folder (not learned).
const md = (name, description, body = "") => `---\nname: ${name}\ndescription: ${description}\n---\n\n# ${name}\n${body}`;
mkdirSync(join(DATA, "home"), { recursive: true });
storeImportedSkills([{ name: "from-computer", entry: { description: "Brought in.", source: "claudeCode", root: join(DATA, "home"), origin: join(DATA, "home/from-computer"), label: "Claude Code", sha256: createHash("sha256").update(md("from-computer", "Brought in.")).digest("hex"), warnings: [] }, skillMd: md("from-computer", "Brought in."), files: [] }]);
assert.ok(!("error" in skills.installSkill("bot-a", "Local folder", [{ path: "SKILL.md", content: md("folder-skill", "Installed from a folder.") }])));
skills.setSkillEnabled("bot-a", "folder-skill", true);

const tree = () => {
  const out = [];
  const walk = (dir) => {
    for (const name of readdirSync(dir).sort()) {
      const full = join(dir, name);
      const info = lstatSync(full);
      const path = full.replace(DATA, "<DATA>");
      if (info.isSymbolicLink()) out.push({ path, kind: "link", target: hide(readlinkSync(full)) });
      else if (info.isDirectory()) { out.push({ path, kind: "dir" }); if (name !== "link-removal") walk(full); }
      else if (!full.includes("/decisions/")) out.push({ path, kind: "file", mode: info.mode & 0o777, text: hide(readFileSync(full, "utf8")) });
    }
  };
  walk(DATA);
  return out;
};
const fixture = tree();

const recap = md("recap-notes", "Use when writing meeting recaps.", "\n1. List who came.\n2. Note decisions.\n");
const steps = [];
let lastRequest = {};
const record = async (label, run) => {
  const before = new Map([...messages].map(([k, v]) => [k, v.length]));
  const [status, answer] = run();
  await flushDecisionLog(DATA);
  const appended = [...messages].flatMap(([thread, list]) => list.slice(before.get(thread) ?? 0).map((m) => ({ thread, ...m })));
  for (const m of appended) if (m.card?.requestId) lastRequest[m.card.skillRequest.action] = { thread: m.thread, requestId: m.card.requestId, sha256: m.card.skillRequest.sha256 };
  steps.push({ label, status, answer: JSON.parse(hide(JSON.stringify(answer))), appended: JSON.parse(hide(JSON.stringify(appended))), tree: tree() });
};
const REQUESTS = [];
const call = (label, thread, body) => REQUESTS.push({ label, thread, body });
await record("create with a reference", () => stage("t-a", { action: "create", skill_md: recap, source: "conversation", gist: "Meeting  recaps\nformat", references: [{ path: " references/example.md ", content: "An example recap.\n" }] }));
await record("create again", () => stage("t-a", { action: "create", skill_md: recap, source: "conversation" }));
await record("patch it", () => stage("t-a", { action: "patch", skill_name: "recap-notes", old_string: "2. Note decisions.", new_string: "2. Note decisions and owners." }));
const patchReceipt = { ...lastRequest.update };
await record("patch with a passage not there", () => stage("t-a", { action: "patch", skill_name: "recap-notes", old_string: "nowhere", new_string: "x" }));
await record("patch an unknown skill", () => stage("t-a", { action: "patch", skill_name: "ghost", old_string: "a", new_string: "b" }));
await record("create a second skill of the person's rules", () => stage("t-a", { action: "create", skill_md: md("meeting-recap", "Use when writing meeting recaps."), source: "conversation" }));
await record("update without a name", () => stage("t-a", { action: "update", skill_md: recap, source: "conversation" }));
await record("create without SKILL.md", () => stage("t-a", { action: "create", skill_md: "  ", source: "conversation" }));
await record("create without source", () => stage("t-a", { action: "create", skill_md: md("other", "Other."), source: " " }));
await record("bad references", () => stage("t-a", { action: "create", skill_md: md("other", "Other."), source: "conversation", references: "no" }));
await record("unknown action", () => stage("t-a", { action: "dance", source: "x" }));
await record("invalid SKILL.md", () => stage("t-a", { action: "create", skill_md: "no frontmatter", source: "conversation" }));
await record("a secret is hidden", () => stage("t-a", { action: "create", skill_md: md("api-call", "Calls the API.", "\nUse key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH to call it.\n"), source: "https://example.com/doc" }));
const createReceipt = { ...lastRequest.create };
await record("turn off the learned skill", () => stage("t-a", { action: "disable", skill_name: "recap-notes" }));
const disableReceipt = { ...lastRequest.disable };
await record("turn it off again", () => stage("t-a", { action: "disable", skill_name: "recap-notes" }));
await record("turn on without a name", () => stage("t-a", { action: "enable", skill_name: " " }));
await record("turn on an unknown skill", () => stage("t-a", { action: "enable", skill_name: "ghost" }));
await record("delete a skill from this computer", () => stage("t-a", { action: "delete", skill_name: "from-computer" }));
await record("turn on a skill from this computer", () => stage("t-a", { action: "enable", skill_name: "from-computer" }));
await record("turn off a skill from this computer", () => stage("t-a", { action: "disable", skill_name: "from-computer" }));
const importedOff = { ...lastRequest.disable };
await record("delete the folder skill", () => stage("t-a", { action: "delete", skill_name: "folder-skill" }));
const deleteReceipt = { ...lastRequest.delete };
await record("a conversation not the bot's", () => stage("t-other", { action: "disable", skill_name: "recap-notes" }));
guest = true;
await record("a guest's turn: turn it on", () => stage("t-guest", { action: "enable", skill_name: "recap-notes" }));
const pending = { ...lastRequest.enable };
await record("the person answers with another skill's hash", () => resolve(pending.thread, pending.requestId, "allow", "0".repeat(64)));
await record("the person approves", () => resolve(pending.thread, pending.requestId, "allow", pending.sha256));
await record("approved again", () => resolve(pending.thread, pending.requestId, "allow", pending.sha256));
await record("a guest's turn: turn it off", () => stage("t-guest", { action: "disable", skill_name: "recap-notes" }));
const denied = { ...lastRequest.disable };
await record("the person denies", () => resolve(denied.thread, denied.requestId, "deny"));
for (let i = 0; i < 8; i++) await record(`open card ${i}`, () => stage("t-guest", { action: "disable", skill_name: "recap-notes" }));
await record("a ninth open card", () => stage("t-guest", { action: "disable", skill_name: "recap-notes" }));
guest = false;
await record("undo turning off the skill from this computer", () => undo(importedOff.thread, importedOff.requestId));
await record("undo the turn-off", () => undo(disableReceipt.thread, disableReceipt.requestId));
await record("undo the turn-off again", () => undo(disableReceipt.thread, disableReceipt.requestId));
await record("undo the patch", () => undo(patchReceipt.thread, patchReceipt.requestId));
await record("undo the delete", () => undo(deleteReceipt.thread, deleteReceipt.requestId));
await record("undo the delete again", () => undo(deleteReceipt.thread, deleteReceipt.requestId));
await record("undo the create", () => undo(createReceipt.thread, createReceipt.requestId));
const { callSkillTool } = await importUpstream("server/drivers/agents-skill-tools.ts");
const toolText = async (args, answer) => {
  const result = await callSkillTool("skill_manage", args, { botId: "bot-a", threadId: "t-a", externalRuntime: false, sharedComputers: false,
    client: { api: async () => answer, apiResponse: async () => ({ ok: true, status: 200, body: answer }) } });
  return { args, answer, text: result.text, isError: result.isError === true };
};
const answerOf = (label) => steps.find((s) => s.label === label).answer;
const texts = [
  await toolText({ action: "create", skill_md: recap, source: "conversation" }, answerOf("create with a reference")),
  await toolText({ action: "patch", skill_name: "recap-notes", old_string: "a", new_string: "b" }, answerOf("patch it")),
  await toolText({ action: "update", skill_name: "recap-notes", skill_md: recap, source: "conversation" }, { state: "pending", name: "recap-notes", warnings: ["curl-pipe-sh", "references/x.md:base64-blob", "an old sentence"] }),
  await toolText({ action: "create", skill_md: recap, source: "conversation" }, { state: "applied", name: "x", warnings: [], result: { state: "failed", error: "boom" }, summary: " done " }),
  await toolText({ action: "create", skill_md: recap, source: "conversation" }, { state: "applied", name: "x", result: { name: "x" }, settlementPending: true, message: "Recording its receipt could not finish." }),
  await toolText({ action: "disable", skill_name: " recap-notes " }, answerOf("turn off the learned skill")),
  await toolText({ action: "enable", skill_name: "recap-notes" }, answerOf("a guest's turn: turn it on")),
  await toolText({ action: "delete", skill_name: "" }, {}),
  await toolText({ action: "patch", skill_name: "recap-notes", old_string: "" }, {}),
  await toolText({ action: "patch", old_string: "a", new_string: "b" }, {}),
  await toolText({ action: "update", skill_md: recap }, {}),
  await toolText({ action: "create", skill_md: " ", source: "x" }, {}),
  await toolText({ action: "create", skill_md: recap }, {}),
  await toolText({ action: "import" }, {}),
  await toolText({ action: "dance" }, {}),
  await toolText({ action: "rename", skill_name: "a", new_name: "b" }, {}),
  await toolText({ action: "rename", skill_name: "a" }, {}),
  await toolText({ action: "teammates", changes: [] }, { state: "pending" }),
];
const decisions = readdirSync(join(DATA, "decisions")).flatMap((name) => readFileSync(join(DATA, "decisions", name), "utf8").trim().split("\n").map((line) => JSON.parse(line)));
process.stdout.write(`${JSON.stringify({ upstream: "pinned", fixture, steps, texts, decisions: decisions.map(({ at: _at, ...row }) => row) }, null, 1)}\n`);
process.exit(0);
