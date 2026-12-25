// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/skill-batch-oracle.mjs
// skill_manage batch: the batch branch of POST /api/internal/skills/stage as pinned Node's index.ts runs it (the glue is
// repeated here around Node's own createSkillBatchHost, skill store, card copy and decision log), the person's answer on
// a batch card, a Stop that closes one, and what the skill_manage tool says back.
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
const { skillCardCopy, skillRequestData, previousSkillVersion } = await importUpstream("server/skill-request-card.ts");
const { createSkillsLibraryHost } = await importUpstream("server/host/skills-library.ts");
const { createSkillBatchHost } = await importUpstream("server/host/skill-batch-host.ts");
const { appendDecision, flushDecisionLog } = await importUpstream("server/decision-log.ts");
const { personRuleSkillTexts } = await importUpstream("server/skills-index.ts");
const { appliesNow, skillImportApplies } = await importUpstream("server/direct-apply.ts");
const { callSkillTool } = await importUpstream("server/drivers/agents-skill-tools.ts");

const index = readFileSync(upstreamPath("server/index.ts"), "utf8");
for (const words of ["const staged = await skillBatchHost.stage({ from, threadId: fromThreadId, value: { skills: received.skills, all_bots: received.all_bots, changes: received.changes }, direct", "const now = appliesDirectly(from.id, fromThreadId); return now ? applyOwnStagedSkill(from, fromThreadId, staged, now) : { deferred: true };", "if (message && card?.skillBatch) return skillBatchHost.resolve(args, message, card);"]) assert.ok(index.includes(words), words);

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
const host = createSkillsLibraryHost({ store, cfg: { features: {} }, appendSkillRequestCard: () => ({ requestId: "x", summary: "" }) });
let guest = false;
const owns = (botId, threadId) => threadId === "t-a" || threadId === "t-guest";
const appliesDirectly = (botId, threadId) => appliesNow({ fullAccess: false, ownerMustConfirm: guest || !owns(botId, threadId) });
const skillBatchHost = createSkillBatchHost({ store, dataDir: DATA, editable: () => false, read: (bot, name) => host.readBotSkillFile(bot, name), noteSkillChange: () => {}, answerCardNode: () => true });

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

async function stage(threadId, raw) {
  const from = store.bot("bot-a");
  const received = skillWriteRequest(raw, (name) => host.readBotSkillFile(from, name), () => personRuleSkillTexts(from.id));
  if ("patchError" in received) return [422, { error: received.patchError }];
  if (!owns(from.id, threadId)) return [403, { error: "source conversation does not belong to sender" }];
  const level = appliesDirectly(from.id, threadId);
  const direct = skillImportApplies(level, Array.isArray(received.skills) && received.skills.some((item) => item?.action === "import"), false);
  assert.ok(direct, "without an import a batch of the bot's own writes applies item by item, deferring what may not apply now");
  const staged = await skillBatchHost.stage({
    from, threadId, value: { skills: received.skills, all_bots: received.all_bots, changes: received.changes }, direct, importBody: async (item) => item,
    personRules: () => personRuleSkillTexts(from.id),
    applyDirect: (entry) => { const now = appliesDirectly(from.id, threadId); return now ? applyOwnStagedSkill(from, threadId, entry, now) : { deferred: true }; },
  });
  return [staged.status, staged.body];
}

const cardOf = (label) => {
  const step = steps.find((one) => one.label === label);
  const message = [...messages.values()].flat().find((m) => m.card?.requestId === step.batchId);
  return message;
};
const fill = (value, batch) => (typeof value === "string" && value.startsWith("$item") ? batch.items[Number(value.slice(5))].stagedId : typeof value === "string" && value.startsWith("$sha") ? batch.items[Number(value.slice(4))].sha256 : value);
function resolve(op) {
  const message = cardOf(op.card);
  const batch = message.card.skillBatch;
  const decisions = op.decisions && Object.fromEntries(Object.entries(op.decisions).map(([key, value]) => [fill(key, batch), value]));
  const reviewed = op.reviewed && Object.fromEntries(Object.entries(op.reviewed).map(([key, value]) => [fill(key, batch), fill(value, batch)]));
  const args = { botId: op.bot ?? "bot-a", botName: "Ada", threadId: op.thread, requestId: op.requestId ?? batch.batchId, behavior: op.behavior, ...(decisions ? { decisions } : {}), ...(reviewed ? { reviewedSha256ByStage: reviewed } : {}) };
  const result = skillBatchHost.resolve(args, message, store.messagesFor(op.thread).find((m) => m.id === message.id).card);
  if ("error" in result) return [result.status, { error: result.error }];
  const { claimed: _claimed, ...rest } = result;
  return [200, rest];
}

const md = (name, description, body = "") => `---\nname: ${name}\ndescription: ${description}\n---\n\n# ${name}\n${body}`;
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

const OPS = [
  { label: "two new skills", op: "stage", thread: "t-a", body: { action: "batch", skills: [{ action: "create", skill_md: md("alpha-notes", "Use when writing alpha notes.", "\nSteps.\n"), source: "conversation", gist: "Alpha" }, { action: "create", skill_md: md("beta-notes", "Use when writing beta notes."), source: "https://example.com/doc", references: [{ path: "references/beta.md", content: "Beta example.\n" }] }] } },
  { label: "a patch and a create", op: "stage", thread: "t-a", body: { action: "batch", skills: [{ action: "patch", skill_name: "alpha-notes", old_string: "Steps.", new_string: "More steps." }, { action: "create", skill_md: md("gamma-notes", "Use when writing gamma notes."), source: "conversation" }] } },
  { label: "one item", op: "stage", thread: "t-a", body: { action: "batch", skills: [{ action: "create", skill_md: md("x", "x"), source: "c" }] } },
  { label: "not a list", op: "stage", thread: "t-a", body: { action: "batch", skills: "no" } },
  { label: "with all_bots", op: "stage", thread: "t-a", body: { action: "batch", all_bots: true, skills: [] } },
  { label: "with changes", op: "stage", thread: "t-a", body: { action: "batch", changes: [1], skills: [] } },
  { label: "an item that is not an object", op: "stage", thread: "t-a", body: { action: "batch", skills: [{ action: "create" }, "no"] } },
  { label: "a delete in a batch", op: "stage", thread: "t-a", body: { action: "batch", skills: [{ action: "delete", skill_name: "alpha-notes" }, { action: "create", skill_md: md("x", "x"), source: "c" }] } },
  { label: "an item without SKILL.md", op: "stage", thread: "t-a", body: { action: "batch", skills: [{ action: "create", skill_md: " ", source: "c" }, { action: "create", skill_md: md("x", "x"), source: "c" }] } },
  { label: "an item without source", op: "stage", thread: "t-a", body: { action: "batch", skills: [{ action: "create", skill_md: md("x", "x"), source: " " }, { action: "create", skill_md: md("y", "y"), source: "c" }] } },
  { label: "an update without a name", op: "stage", thread: "t-a", body: { action: "batch", skills: [{ action: "update", skill_md: md("x", "x"), source: "c" }, { action: "create", skill_md: md("y", "y"), source: "c" }] } },
  { label: "a patch of a passage not there", op: "stage", thread: "t-a", body: { action: "batch", skills: [{ action: "patch", skill_name: "alpha-notes", old_string: "nowhere", new_string: "x" }, { action: "create", skill_md: md("y", "y"), source: "c" }] } },
  { label: "bad references in the second item", op: "stage", thread: "t-a", body: { action: "batch", skills: [{ action: "create", skill_md: md("delta-notes", "Use when writing delta notes."), source: "c" }, { action: "create", skill_md: md("epsilon-notes", "Use when writing epsilon notes."), source: "c", references: "no" }] } },
  { label: "the same name twice", op: "stage", thread: "t-a", body: { action: "batch", skills: [{ action: "create", skill_md: md("zeta-notes", "Use when writing zeta notes."), source: "c" }, { action: "create", skill_md: md("zeta-notes", "Use when writing zeta notes."), source: "c" }] } },
  { label: "a name already taken", op: "stage", thread: "t-a", body: { action: "batch", skills: [{ action: "create", skill_md: md("eta-notes", "Use when writing eta notes."), source: "c" }, { action: "create", skill_md: md("alpha-notes", "Use when writing alpha notes."), source: "c" }] } },
  { label: "a conversation not the bot's", op: "stage", thread: "t-other", body: { action: "batch", skills: [] } },
  { op: "guest", value: true },
  { label: "a guest's batch", op: "stage", thread: "t-guest", body: { action: "batch", skills: [{ action: "create", skill_md: md("theta-notes", "Use when writing theta notes."), source: "c", gist: "Theta  gist" }, { action: "update", skill_name: "beta-notes", skill_md: md("beta-notes", "Use when writing beta notes.", "\nNew body.\n"), source: "conversation" }, { action: "create", skill_md: md("iota-notes", "Use when writing iota notes."), source: "c" }] } },
  { label: "another bot answers", op: "resolve", card: "a guest's batch", thread: "t-guest", bot: "bot-b", behavior: "allow" },
  { label: "a plain answer", op: "resolve", card: "a guest's batch", thread: "t-guest", behavior: "answer" },
  { label: "a decision for a skill outside", op: "resolve", card: "a guest's batch", thread: "t-guest", behavior: "allow", decisions: { nope: "allow" } },
  { label: "a decision that is neither", op: "resolve", card: "a guest's batch", thread: "t-guest", behavior: "allow", decisions: { $item0: "maybe" } },
  { label: "deny all that approves one", op: "resolve", card: "a guest's batch", thread: "t-guest", behavior: "deny", decisions: { $item0: "allow" } },
  { label: "approve without the reviewed hash", op: "resolve", card: "a guest's batch", thread: "t-guest", behavior: "allow" },
  { label: "approve one, deny one, leave one", op: "resolve", card: "a guest's batch", thread: "t-guest", behavior: "allow", decisions: { $item0: "allow", $item1: "deny" }, reviewed: { $item0: "$sha0" } },
  { label: "approve the last one", op: "resolve", card: "a guest's batch", thread: "t-guest", behavior: "allow", decisions: { $item2: "allow" }, reviewed: { $item2: "$sha2" } },
  { label: "answered again", op: "resolve", card: "a guest's batch", thread: "t-guest", behavior: "allow" },
  { label: "a second guest batch", op: "stage", thread: "t-guest", body: { action: "batch", skills: [{ action: "create", skill_md: md("kappa-notes", "Use when writing kappa notes."), source: "c" }, { action: "create", skill_md: md("lambda-notes", "Use when writing lambda notes."), source: "c" }] } },
  { label: "deny them all", op: "resolve", card: "a second guest batch", thread: "t-guest", behavior: "deny" },
  { label: "a third guest batch", op: "stage", thread: "t-guest", body: { action: "batch", skills: [{ action: "create", skill_md: md("mu-notes", "Use when writing mu notes."), source: "c" }, { action: "create", skill_md: md("nu-notes", "Use when writing nu notes."), source: "c" }] } },
  { label: "approve them all", op: "resolve", card: "a third guest batch", thread: "t-guest", behavior: "allow", reviewed: { $item0: "$sha0", $item1: "$sha1" } },
  { label: "a fourth guest batch", op: "stage", thread: "t-guest", body: { action: "batch", skills: [{ action: "create", skill_md: md("xi-notes", "Use when writing xi notes."), source: "c" }, { action: "create", skill_md: md("omicron-notes", "Use when writing omicron notes."), source: "c" }] } },
  { label: "Stop closes it", op: "stop", card: "a fourth guest batch", thread: "t-guest" },
  { label: "answered after Stop", op: "resolve", card: "a fourth guest batch", thread: "t-guest", behavior: "allow" },
  { op: "guest", value: false },
];
const steps = [];
for (const op of OPS) {
  if (op.op === "guest") {
    guest = op.value;
    steps.push({ op });
    continue;
  }
  const before = new Map([...messages].map(([k, v]) => [k, v.length]));
  let status;
  let answer;
  if (op.op === "stage") [status, answer] = await stage(op.thread, op.body);
  else if (op.op === "resolve") [status, answer] = resolve(op);
  else {
    const message = cardOf(op.card);
    const closed = { ...message.card, answered: "unavailable", dismissed: true };
    store.patchMessage(op.thread, message.id, { card: closed });
    skillBatchHost.releaseStoppedBatch(op.thread, message, closed);
    [status, answer] = [0, {}];
  }
  await flushDecisionLog(DATA);
  const appended = [...messages].flatMap(([thread, list]) => list.slice(before.get(thread) ?? 0).map((m) => ({ thread, ...m })));
  const cards = [...messages].flatMap(([thread, list]) => list.filter((m) => m.card?.skillBatch).map((m) => ({ thread, ...m })));
  const said = op.op === "stage" ? await callSkillTool("skill_manage", op.body, { botId: "bot-a", threadId: op.thread, externalRuntime: false, sharedComputers: false, client: { api: async () => answer, apiResponse: async () => ({ ok: status >= 200 && status < 300, status, body: answer }) } }) : null;
  steps.push({ ...op, status, answer: JSON.parse(hide(JSON.stringify(answer))), batchId: answer?.batchId, appended: JSON.parse(hide(JSON.stringify(appended))), cards: JSON.parse(hide(JSON.stringify(cards))), tree: tree(), ...(said ? { said: { text: said.text, isError: said.isError === true } } : {}) });
}
const decisions = readdirSync(join(DATA, "decisions")).flatMap((name) => readFileSync(join(DATA, "decisions", name), "utf8").trim().split("\n").map((line) => JSON.parse(line)));
process.stdout.write(`${JSON.stringify({ upstream: "pinned", steps, decisions: decisions.map(({ at: _at, ...row }) => row) }, null, 1)}\n`);
process.exit(0);
