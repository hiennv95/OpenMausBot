// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/skills-list-oracle.mjs
// skills_list: what GET /api/internal/skills answers (built from pinned Node's own listing and staging) and the tool's text.
import assert from "node:assert/strict";
import { lstatSync, mkdirSync, readdirSync, readFileSync, readlinkSync, realpathSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { importUpstream, upstreamPath } from "./upstream-source.mjs";

const given = process.env.OMB_DATA_DIR;
assert.ok(given, "set OMB_DATA_DIR to an empty temporary folder before the process starts");
const DATA = realpathSync(given);

const { createSkillsLibraryHost } = await importUpstream("server/host/skills-library.ts");
const { installSkill, setSkillEnabled, stageSkillWrite, listStagedSkillWrites } = await importUpstream("server/skills.ts");
const { roomSkillsRefusal } = await importUpstream("server/agents-turn.ts");
const { callSkillTool } = await importUpstream("server/drivers/agents-skill-tools.ts");

const index = readFileSync(upstreamPath("server/index.ts"), "utf8");
const quoted = (text) => { assert.ok(index.includes(`"${text}"`), text); return text; };
const refusals = {
  off: quoted("skill authoring is not enabled in Settings"),
  turn: quoted("skill authoring is not enabled for this turn"),
  foreign: quoted("source conversation does not belong to sender"),
  followUp: roomSkillsRefusal(false),
  handoff: roomSkillsRefusal(true),
};

const md = (name, description, extra = "") => `---\nname: ${name}\ndescription: ${description}\n${extra}---\n\n# ${name}\n`;
const own = (bot, name, description, enable, extra) => {
  const installed = installSkill(bot, "Local folder", [{ path: "SKILL.md", content: md(name, description, extra) }]);
  assert.ok(!("error" in installed), JSON.stringify(installed));
  if (enable) assert.ok(!("error" in setSkillEnabled(bot, name, true)));
};
own("bot-a", "file-invoices", "Files invoices in the accounting portal.", true);
own("bot-a", "slash-only", "Only by slash.", true, "disable-model-invocation: true\n");
own("bot-a", "old-report", "Writes the weekly   report\nfor the team.", false);
own("bot-a", "spaced-out", "Checks   the   invoices  twice.", true);
const wsText = md("ws-shared", "Shared invoices checklist for every bot.");
mkdirSync(join(DATA, "workspace-skills/skills/ws-shared"), { recursive: true });
writeFileSync(join(DATA, "workspace-skills/skills/ws-shared/SKILL.md"), wsText);
writeFileSync(join(DATA, "workspace-skills/index.json"), `${JSON.stringify({ "ws-shared": { name: "ws-shared", description: "Shared invoices checklist for every bot.", source: "Shared", sha256: "0".repeat(64), importedAt: "2026-01-02T03:04:05.000Z" } }, null, 2)}\n`);
const staged = stageSkillWrite("bot-a", { action: "create", files: [{ path: "SKILL.md", content: md("new-thing", "A proposed skill.") }], gist: "Adds a skill", source: "conversation" });
assert.ok(!("error" in staged), JSON.stringify(staged));
const staged2 = stageSkillWrite("bot-a", { action: "update", targetName: "file-invoices", files: [{ path: "SKILL.md", content: md("file-invoices", "Files invoices, now with receipts.") }], gist: "Receipts too", source: "conversation" });

const bots = [{ id: "bot-a", name: "Ada", threadId: "t-bot-a", modelSelection: { instanceId: "none" } }, { id: "bot-z", name: "Zed", threadId: "t-bot-z", modelSelection: { instanceId: "none" } }];
const store = { bots, bot: (id) => bots.find((b) => b.id === id), taskByThread: () => undefined, groupByThread: () => undefined, patchBot: () => {} };
const cfg = { features: {} };
const host = createSkillsLibraryHost({ store, cfg, appendSkillRequestCard: () => ({ requestId: "x", summary: "" }) });
const stagedSkillListing = ({ files: _f, baseSha256: _b, baseAppliedStageId: _a, ...listing }) => listing;
const body = (botId, query) => {
  const from = store.bot(botId);
  const skills = host.harnessListing(from.id, host.listBotSkills(from, from.threadId, false));
  return { skills, staged: listStagedSkillWrites(from.id).map(stagedSkillListing), ...(query ? { offered: [] } : {}) };
};
const mask = (value) => JSON.parse(JSON.stringify(value).split(DATA).join("<DATA>").split(given).join("<DATA>"));
const answers = { a: mask(body("bot-a")), aSearch: mask(body("bot-a", "invoices")), z: mask(body("bot-z")) };
const tool = async (query, answer) => (await callSkillTool("skills_list", query === undefined ? {} : { query }, {
  botId: "bot-a", threadId: "t-bot-a", externalRuntime: false, sharedComputers: false,
  client: { api: async () => answer, apiResponse: async () => ({ ok: true, body: answer, status: 200 }) },
})).text;
const texts = [
  { query: null, answer: "a", text: await tool(undefined, answers.a) },
  { query: "invoices", answer: "aSearch", text: await tool("invoices", answers.aSearch) },
  { query: "weekly report", answer: "aSearch", text: await tool("weekly report", answers.aSearch) },
  { query: "zebra", answer: "aSearch", text: await tool("zebra", answers.aSearch) },
  { query: null, answer: "z", text: await tool(undefined, answers.z) },
];
const tree = [];
const walk = (dir) => {
  for (const name of readdirSync(dir).sort()) {
    const full = join(dir, name);
    const info = lstatSync(full);
    const path = full.replace(DATA, "<DATA>");
    if (info.isSymbolicLink()) tree.push({ path, kind: "link", target: readlinkSync(full).replace(DATA, "<DATA>") });
    else if (info.isDirectory()) { tree.push({ path, kind: "dir" }); walk(full); }
    else tree.push({ path, kind: "file", mode: info.mode & 0o777, text: readFileSync(full, "utf8").split(DATA).join("<DATA>") });
  }
};
walk(DATA);
process.stdout.write(`${JSON.stringify({ upstream: "pinned", fixture: tree, refusals, answers, texts, staged2: !("error" in staged2) }, null, 1)}\n`);
process.exit(0);
