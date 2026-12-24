// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/bot-skills-oracle.mjs
// A bot's skills in order and their switches, the library off, against fake engines and a fake home folder.
import assert from "node:assert/strict";
import { chmodSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, readlinkSync, realpathSync, rmSync, symlinkSync, utimesSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join, relative } from "node:path";
import { createHash } from "node:crypto";
import { importUpstream } from "./upstream-source.mjs";

const given = process.env.OMB_DATA_DIR;
assert.ok(given, "set OMB_DATA_DIR to an empty temporary folder before the process starts");
const DATA = realpathSync(given);
const HOME = realpathSync(mkdtempSync(join(tmpdir(), "omb-skills-home-")));
const PROJECT = realpathSync(mkdtempSync(join(tmpdir(), "omb-skills-project-")));
process.env.HOME = HOME;
delete process.env.CODEX_HOME;
delete process.env.CLAUDE_CONFIG_DIR;
delete process.env.OMB_CLAUDE_INHERIT_USER_CONFIG;

const { json, readBody } = await importUpstream("server/harness/http.ts");
const { dispatchRoutes } = await importUpstream("server/routes/table.ts");
const { createBotSkillsRoutes } = await importUpstream("server/routes/bot-skills.ts");
const { createSkillsLibraryHost } = await importUpstream("server/host/skills-library.ts");
const { installSkill, setSkillEnabled } = await importUpstream("server/skills.ts");
const { storeImportedSkills } = await importUpstream("server/imported-skills.ts");

const sha = (text) => createHash("sha256").update(text).digest("hex");
const put = (path, text, mode) => {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, text);
  if (mode !== undefined) chmodSync(path, mode);
};
const md = (name, description, extra = "") => `---\nname: ${name}\ndescription: ${description}\n${extra}---\n\n# ${name}\n\nSteps for ${name}.\n`;

// Engines and their folders.
put(join(HOME, ".claude/skills/home-claude/SKILL.md"), md("home-claude", "A skill from the person's Claude Code folder."));
put(join(HOME, ".claude/skills/hidden-one/SKILL.md"), md("hidden-one", "Only the model may use it.", "user-invocable: false\n"));
put(join(HOME, ".claude/skills/shared-name/SKILL.md"), md("shared-name", "Claude's copy, shadowed by the bot's own."));
put(join(HOME, ".codex/skills/codex-home/SKILL.md"), md("codex-home", "A skill in CODEX_HOME."));
put(join(HOME, ".agents/skills/agents-home/SKILL.md"), "No frontmatter here.\n\nSecond paragraph.\n");
put(join(HOME, ".agents/skills/Bad_Name/SKILL.md"), md("bad", "Not a skill name."));
mkdirSync(join(PROJECT, ".git"), { recursive: true });
put(join(PROJECT, ".claude/skills/project-claude/SKILL.md"), md("project-claude", "Claude Code loads this itself.", "disable-model-invocation: true\n"));
put(join(PROJECT, ".agents/skills/project-agents/SKILL.md"), md("project-agents", "Shipped for any agent."));
put(join(PROJECT, "agents/skills/project-plain/SKILL.md"), md("project-plain", "Also shipped for any agent.", "user-invocable: no\n"));
put(join(PROJECT, "sub/.agents/skills/project-near/SKILL.md"), md("project-near", "Nearer the turn's folder."));
mkdirSync(join(PROJECT, "sub/work"), { recursive: true });
mkdirSync(join(PROJECT, "nested/repo/.git"), { recursive: true });
mkdirSync(join(PROJECT, "nested/repo/work"), { recursive: true });
put(join(PROJECT, "nested/.agents/skills/above-root/SKILL.md"), md("above-root", "Above the repository root, never the project's."));
put(join(PROJECT, "nested/repo/.agents/skills/in-repo/SKILL.md"), md("in-repo", "At the repository root."));

// Workspace skills, each scoped differently, and a linked folder.
const wsEntry = (name, description, scope, extra = {}) => {
  const text = md(name, description);
  put(join(DATA, "workspace-skills/skills", name, "SKILL.md"), text);
  return [name, { name, description, source: "Shared", sha256: sha(text), importedAt: "2026-01-02T03:04:05.000Z", scope, ...extra }];
};
const wsIndex = Object.fromEntries([
  wsEntry("ws-everyone", "For every bot.", { allBots: true, departments: [], bots: [] }),
  wsEntry("ws-sales", "For the Sales department.", { allBots: false, departments: [" Sales", "Sales", "Ops"], bots: [] }),
  wsEntry("ws-bot-b", "For one bot.", { allBots: false, bots: ["bot-b"] }),
  wsEntry("ws-device", "For bots on one device.", { allBots: false, devices: ["dev-1"] }),
  wsEntry("ws-off", "Switched off for every bot.", { allBots: true }, { enabled: false }),
  wsEntry("ws-bot-off", "Off for bot-a.", undefined, { botOff: ["bot-a"], sourceKind: "github", warnings: ["curl-pipe-sh"] }),
  wsEntry("shadowed-ws", "The bot's own skill wins this name."),
]);
put(join(DATA, "workspace-skills/index.json"), `${JSON.stringify(wsIndex, null, 2)}\n`);
put(join(HOME, "linked/alpha/SKILL.md"), md("linked-alpha", "From a linked folder."));
put(join(HOME, "linked/nested/beta/SKILL.md"), "---\nname: Linked Beta!\n---\nA nested linked skill with a long first paragraph\nthat wraps.\n\nMore.\n");
put(join(HOME, "linked/tool.py"), "#!/usr/bin/env python3\n# Converts the weekly report into a table\nprint(1)\n");
put(join(HOME, "linked/.hidden/SKILL.md"), md("hidden-linked", "Never scanned."));
for (const file of ["linked/alpha/SKILL.md", "linked/nested/beta/SKILL.md", "linked/tool.py"]) utimesSync(join(HOME, file), 1_700_000_000, 1_700_000_000);
put(join(DATA, "workspace-skills/linked-folders.json"), `${JSON.stringify([
  { id: "lf1", label: "My linked skills", path: join(HOME, "linked"), scope: { allBots: true, departments: [], bots: [] } },
  { id: "lf2", label: "Gone folder", path: join(HOME, "nowhere") },
], null, 2)}\n`);

// This computer's skills, brought in through the store the welcome flow uses.
const imports = [];
const importOne = (name, description, { warnings = [], origin = true, files = [] } = {}) => {
  const root = join(HOME, "from-tools");
  const folder = join(root, name);
  const skillMd = md(name, description);
  if (origin) put(join(folder, "SKILL.md"), skillMd);
  imports.push({ name, entry: { description, source: "claudeCode", root, origin: folder, label: "Claude Code", sha256: sha(skillMd), warnings }, skillMd, files });
};
importOne("imp-plain", "Plain imported skill about invoices.");
importOne("imp-flagged", "Flagged by the scan.", { warnings: ["curl-pipe-sh"] });
importOne("imp-gone", "Its source folder is gone.", { origin: false });
importOne("imp-tampered", "A copy changed after it came in.");
importOne("imp-script", "Has a script.", { files: [{ path: "run.sh", content: "echo hi\n", executable: true }] });
importOne("shadowed-imp", "The bot's own skill wins this name.");
importOne("home-claude", "Same name as a Claude Code skill.");
for (let i = 0; i < 16; i++) importOne(`many-${String(i).padStart(2, "0")}`, i % 3 === 0 ? `Weather forecast helper ${i}` : `Spreadsheet cleanup task ${i}`);
for (let i = 0; i < 5; i++) importOne(`zeta-spreadsheet-${i}`, "Tidies rows in tables");
for (let i = 0; i < 5; i++) importOne(`table-helper-${i}`, "Tidies spreadsheet rows");
storeImportedSkills(imports);
chmodSync(join(DATA, "imported-skills/imp-tampered"), 0o700);
chmodSync(join(DATA, "imported-skills/imp-tampered/SKILL.md"), 0o600);
writeFileSync(join(DATA, "imported-skills/imp-tampered/SKILL.md"), "changed\n");
chmodSync(join(DATA, "imported-skills/imp-tampered/SKILL.md"), 0o400);
const removedFor = (botId, count) => put(join(DATA, "skill-state", botId, "imported-skills-removed.json"),
  `${JSON.stringify({ removed: Array.from({ length: count }, (_, i) => `many-${String(i).padStart(2, "0")}`) }, null, 2)}\n`);
removedFor("bot-d", 5);
removedFor("bot-e", 6);
put(join(DATA, "skill-state/bot-c/imported-skills.json"), `${JSON.stringify({ off: [], on: {}, listed: ["many-05"] }, null, 2)}\n`);

// The bots' own skills.
const own = (bot, name, description, enable, extra = "") => {
  const installed = installSkill(bot, "Local folder", [{ path: "SKILL.md", content: md(name, description, extra) }]);
  assert.ok(!("error" in installed), JSON.stringify(installed));
  if (enable) assert.ok(!("error" in setSkillEnabled(bot, name, true)));
};
own("bot-a", "own-alpha", "The bot's own skill.", true);
own("bot-a", "own-quiet", "Only by slash.", true, "disable-model-invocation: true\n");
own("bot-a", "shadowed-ws", "Own wins over workspace.", true);
own("bot-a", "shadowed-imp", "Own wins over imported.", false);
own("bot-a", "shared-name", "Own wins over native.", true);
own("bot-a", "own-tampered", "Changed after review.", true);
writeFileSync(join(DATA, "workspaces/bot-a/skills/own-tampered/SKILL.md"), md("own-tampered", "Changed after review.", "license: MIT\n"));
own("bot-b", "own-b", "Bot b's own.", false);

const bot = (id, patch) => ({
  id, name: id, threadId: `t-${id}`, modelSelection: { instanceId: `i-${id}` }, toolScope: undefined, ...patch,
});
const bots = [
  bot("bot-a", { name: "Ada", section: "Sales", cwd: join(PROJECT, "sub/work"), description: "Sells things" }),
  bot("bot-b", { name: "Bob", description: "Weather and forecasts" }),
  bot("bot-c", { name: "Cleo", soul: "Forecast the weather every morning", modelSelection: { instanceId: "i-none" } }),
  bot("bot-d", { name: "Dee", description: "Spreadsheet cleanup", modelSelection: { instanceId: "i-none" } }),
  bot("bot-e", { name: "Eve", description: "Spreadsheet cleanup", modelSelection: { instanceId: "i-none" } }),
];
const tasks = {
  "bot-a": { "t-elsewhere": { cwd: join(PROJECT, "sub") }, "t-resumed": { resumeCursors: { x: 1 } }, "t-nested": { cwd: join(PROJECT, "nested/repo/work") } },
};
const drivers = { "i-bot-a": "claudeAgent", "i-bot-b": "codex" };
const store = {
  bots,
  bot: (id) => bots.find((one) => one.id === id),
  taskByThread: (botId, threadId) => tasks[botId]?.[threadId],
  groupByThread: () => undefined,
  patchBot: () => {},
};
const cfg = { features: { claudeUserSkills: true } };
const host = createSkillsLibraryHost({
  store, cfg, appendSkillRequestCard: () => ({ requestId: "x", summary: "" }),
  engineConfig: () => ({ environment: {} }),
  instanceOf: (id) => (drivers[id] ? { instanceId: id, driverKind: drivers[id] } : undefined),
  skillDeviceIds: (b) => (b.id === "bot-b" ? ["dev-1"] : []),
});
const routes = [createBotSkillsRoutes({
  store, cfg, listBotSkills: host.listBotSkills, readBotSkillFile: host.readBotSkillFile,
  toggleWorkspaceSkill: host.toggleWorkspaceSkill, stagedSkillListing: (s) => s, team: false,
})];
const server = createServer(async (req, res) => {
  const url = new URL(req.url, "http://localhost");
  try {
    const handled = await dispatchRoutes(routes, { req, res, url, path: url.pathname, method: req.method, auth: { kind: "loopback" }, json, readBody });
    if (!handled) json(res, 404, { error: "passed on" });
  } catch (error) {
    json(res, error.status ?? 500, { error: error.message ?? String(error) });
  }
});
await new Promise((ready) => server.listen(0, "127.0.0.1", ready));
const base = `http://127.0.0.1:${server.address().port}`;

const mask = (text) => text.split(DATA).join("<DATA>").split(given).join("<DATA>").split(HOME).join("<HOME>").split(PROJECT).join("<PROJECT>");
/** Every entry under the three roots, files with their mode and text, links with their target. */
const tree = (roots = [DATA, HOME, PROJECT]) => {
  const out = [];
  const walk = (dir) => {
    for (const name of readdirSync(dir).sort()) {
      const full = join(dir, name);
      const info = lstatSync(full);
      const path = mask(full);
      if (info.isSymbolicLink()) out.push({ path, kind: "link", target: mask(readlinkSync(full)) });
      else if (info.isDirectory()) {
        out.push({ path, kind: "dir" });
        if (!full.endsWith("link-removal")) walk(full);
      } else out.push({ path, kind: "file", mode: info.mode & 0o777, mtime: Math.trunc(info.mtimeMs / 1000), text: mask(readFileSync(full, "utf8")) });
    }
  };
  for (const root of roots) walk(root);
  return out;
};
const fixture = tree();

const STEPS = [
  ["GET", "/api/skills"],
  ["POST", "/api/skills"],
  ["GET", "/api/bots/bot-a/skills"],
  ["GET", "/api/bots/bot-b/skills"],
  ["GET", "/api/bots/bot-c/skills"],
  ["GET", "/api/bots/bot-a/skills?threadId=t-elsewhere"],
  ["GET", "/api/bots/bot-a/skills?threadId=t-resumed"],
  ["GET", "/api/bots/bot-a/skills?threadId=t-unknown"],
  ["GET", "/api/bots/nobody/skills"],
  ["GET", "/api/bots/bot-a/skills?threadId=t-nested"],
  ["GET", "/api/bots/bot-d/skills"],
  ["GET", "/api/bots/bot-e/skills"],
  ["GET", "/api/bots/bot-a/skills/own-alpha"],
  ["GET", "/api/bots/bot-a/skills/own-tampered"],
  ["GET", "/api/bots/bot-a/skills/shadowed-ws"],
  ["GET", "/api/bots/bot-a/skills/ws-everyone"],
  ["GET", "/api/bots/bot-a/skills/ws-bot-b"],
  ["GET", "/api/bots/bot-b/skills/ws-bot-b"],
  ["GET", "/api/bots/bot-a/skills/ws-bot-off"],
  ["GET", "/api/bots/bot-a/skills/linked-alpha"],
  ["GET", "/api/bots/bot-a/skills/imp-plain"],
  ["GET", "/api/bots/bot-a/skills/imp-tampered"],
  ["GET", "/api/bots/bot-a/skills/home-claude"],
  ["GET", "/api/bots/bot-a/skills/project-agents"],
  ["GET", "/api/bots/bot-b/skills/codex-home"],
  ["GET", "/api/bots/bot-b/skills/agents-home"],
  ["GET", "/api/bots/bot-a/skills/no-such"],
  ["GET", "/api/bots/nobody/skills/own-alpha"],
  ["GET", "/api/bots/bot-a/skills/Bad_Name"],
  ["PUT", "/api/bots/bot-a/skills/own-alpha", { enabled: true }],
  ["PATCH", "/api/bots/bot-a/skills/own-alpha", { enabled: "yes" }],
  ["PATCH", "/api/bots/bot-a/skills/own-alpha", "RAW:{not json"],
  ["PATCH", "/api/bots/bot-a/skills/own-alpha", { enabled: false }],
  ["PATCH", "/api/bots/bot-a/skills/own-alpha", { enabled: true }],
  ["PATCH", "/api/bots/bot-a/skills/own-tampered", { enabled: true }],
  ["PATCH", "/api/bots/bot-a/skills/shadowed-imp", { enabled: true }],
  ["PATCH", "/api/bots/bot-a/skills/ws-everyone", { enabled: false }],
  ["PATCH", "/api/bots/bot-a/skills/ws-bot-off", { enabled: true }],
  ["PATCH", "/api/bots/bot-a/skills/linked-alpha", { enabled: false }],
  ["PATCH", "/api/bots/bot-a/skills/imp-flagged", { enabled: true }],
  ["PATCH", "/api/bots/bot-a/skills/imp-plain", { enabled: false }],
  ["PATCH", "/api/bots/bot-a/skills/imp-tampered", { enabled: true }],
  ["PATCH", "/api/bots/bot-a/skills/home-claude", { enabled: false }],
  ["PATCH", "/api/bots/bot-a/skills/project-agents", { enabled: false }],
  ["PATCH", "/api/bots/bot-b/skills/codex-home", { enabled: false }],
  ["GET", "/api/bots/bot-b/skills"],
  ["PATCH", "/api/bots/bot-b/skills/codex-home", { enabled: true }],
  ["PATCH", "/api/bots/bot-a/skills/no-such", { enabled: true }],
  ["PATCH", "/api/bots/nobody/skills/own-alpha", { enabled: true }],
  ["GET", "/api/bots/bot-a/skills"],
  ["DELETE", "/api/bots/bot-a/skills/imp-plain?scope=bogus"],
  ["DELETE", "/api/bots/bot-a/skills/imp-plain"],
  ["DELETE", "/api/bots/bot-a/skills/imp-flagged?scope=all-bots"],
  ["DELETE", "/api/bots/bot-a/skills/imp-gone?scope=all-bots"],
  ["DELETE", "/api/bots/bot-a/skills/home-claude"],
  ["DELETE", "/api/bots/bot-a/skills/ws-everyone"],
  ["DELETE", "/api/bots/bot-a/skills/own-alpha"],
  ["DELETE", "/api/bots/bot-a/skills/no-such"],
  ["DELETE", "/api/bots/nobody/skills/own-alpha"],
  ["PATCH", "/api/bots/bot-a/skills/imp-plain", { enabled: true }],
  ["GET", "/api/bots/bot-a/skills"],
  ["GET", "/api/bots/bot-c/skills"],
];
const steps = [];
for (const [method, path, body] of STEPS) {
  const raw = typeof body === "string" && body.startsWith("RAW:") ? body.slice(4) : body === undefined ? undefined : JSON.stringify(body);
  const response = await fetch(base + path, { method, body: raw });
  const answer = JSON.parse(mask(await response.text()));
  steps.push({ method, path, body, status: response.status, answer, tree: method === "GET" ? undefined : tree([DATA]).map(({ mtime: _mtime, ...entry }) => entry) });
}
server.close();
process.stdout.write(`${JSON.stringify({ upstream: "pinned", fixture, steps }, null, 1)}\n`);
for (const root of [HOME, PROJECT]) rmSync(root, { recursive: true, force: true });
process.exit(0);
