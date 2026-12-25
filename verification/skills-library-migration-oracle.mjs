// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/skills-library-migration-oracle.mjs
// The skills library switched on and off as pinned Node's skills-library-migration.ts does it: each bot's own copies moved
// into the library at boot (migrated, deduplicated or skipped, with why), their assignments merged, the originals
// archived write-once, and on switching off, the archived copies and the approved library skills put back.
import assert from "node:assert/strict";
import { lstatSync, readdirSync, readFileSync, readlinkSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const given = process.env.OMB_DATA_DIR;
assert.ok(given, "set OMB_DATA_DIR to an empty temporary folder before the process starts");
const DATA = realpathSync(given);
const hide = (text) => text.split(DATA).join("<DATA>").split(given).join("<DATA>");

const skills = await importUpstream("server/skills.ts");
const { installLibrarySkill, skillsLibraryRoot } = await importUpstream("server/skill-library.ts");
const { readDepartmentSkills } = await importUpstream("server/department-skills.ts");
const migration = await importUpstream("server/skills-library-migration.ts");
assert.equal(realpathSync(given), DATA);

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
      else out.push({ path, kind: "file", mode: info.mode & 0o777, text: hide(readFileSync(full, "utf8")) });
    }
  };
  walk(DATA);
  return out;
};

const OPS = [
  { op: "install", bot: "bot-a", source: "Local folder", files: [{ path: "SKILL.md", content: md("alpha", "Alpha notes.") }], enabled: true },
  { op: "install", bot: "bot-a", source: "Local folder", files: [{ path: "SKILL.md", content: md("beta", "Beta notes.") }], enabled: false },
  { op: "install", bot: "bot-a", source: "Local folder", files: [{ path: "SKILL.md", content: md("gamma", "Gamma notes.") }, { path: "references/more.md", content: "More.\n" }], enabled: true },
  { op: "install", bot: "bot-a", source: "Local folder", files: [{ path: "SKILL.md", content: md("delta", "Delta notes.") }], enabled: true },
  { op: "tamper", path: "workspaces/bot-a/skills/delta/SKILL.md", content: md("delta", "Changed by hand.") },
  { op: "install", bot: "bot-a", source: "Local folder", files: [{ path: "SKILL.md", content: md("eta", "Eta notes.") }], enabled: true },
  { op: "install", bot: "bot-a", source: "Local folder", files: [{ path: "SKILL.md", content: md("iota", "Iota notes.") }], enabled: true },
  { op: "install", bot: "bot-b", source: "Local folder", files: [{ path: "SKILL.md", content: md("alpha", "Alpha notes.") }], enabled: true },
  { op: "install", bot: "bot-b", source: "Local folder", files: [{ path: "SKILL.md", content: md("beta", "Beta notes.") }], enabled: true },
  { op: "install", bot: "bot-b", source: "Local folder", files: [{ path: "SKILL.md", content: md("epsilon", "Epsilon, bot B's own.") }], enabled: true },
  { op: "install", bot: "bot-b", source: "Local folder", files: [{ path: "SKILL.md", content: md("zeta", "Zeta notes.") }], enabled: true },
  { op: "library", name: "epsilon", instructions: md("epsilon", "Epsilon, the library's."), approved: true },
  { op: "library", name: "zeta", instructions: md("zeta", "Zeta notes."), approved: true },
  { op: "tamper", path: "skills-library/skills/zeta/SKILL.md", content: md("zeta", "Zeta changed in the library.") },
  { op: "library", name: "theta", instructions: md("theta", "Theta notes."), approved: true },
  { op: "library", name: "kappa", instructions: md("kappa", "Kappa notes."), approved: false },
  { label: "the first boot with the library on", op: "boot", bots: [{ id: "bot-a", assignedSkills: ["kept"] }, { id: "bot-b" }, { id: "bot-c", assignedSkills: ["theta"] }] },
  { label: "the next boot changes nothing", op: "boot", bots: [{ id: "bot-a", assignedSkills: ["alpha", "eta", "iota", "kept"] }, { id: "bot-b", assignedSkills: ["alpha"] }, { id: "bot-c", assignedSkills: ["theta"] }] },
  { op: "install", bot: "bot-a", source: "Local folder", files: [{ path: "SKILL.md", content: md("eta", "Eta notes.") }], enabled: true },
  { label: "a second archive of one name", op: "boot", bots: [{ id: "bot-a", assignedSkills: ["alpha", "eta", "iota", "kept"] }] },
  { label: "a boot that saves nothing", op: "migrate", bot: "bot-b" },
  { label: "the private entry put back after a crash", op: "manifest", bot: "bot-a", name: "iota", entry: { description: "Iota notes.", enabled: true, source: "Local folder", sha256: "$sha:iota", importedAt: "2026-01-01T00:00:00.000Z", warnings: [], skippedFiles: [] } },
  { label: "an entry with other content", op: "manifest", bot: "bot-a", name: "iota", entry: { description: "Iota notes.", enabled: true, source: "Local folder", sha256: "0".repeat(64), importedAt: "2026-01-01T00:00:00.000Z", warnings: [], skippedFiles: [] } },
  { label: "an entry that is not one", op: "manifest", bot: "bot-a", name: "iota", entry: { description: 1 } },
  { label: "a name that is not one", op: "manifest", bot: "bot-a", name: "Not A Name", entry: {} },
  { label: "the library switched off", op: "rollback", bots: [{ id: "bot-a", assignedSkills: ["alpha", "eta", "iota", "kept"] }, { id: "bot-b", assignedSkills: ["alpha"] }, { id: "bot-c", assignedSkills: ["theta"] }] },
  { label: "switched off again", op: "rollback", bots: [{ id: "bot-a", assignedSkills: ["alpha", "eta", "iota", "kept"] }, { id: "bot-b", assignedSkills: ["alpha"] }] },
  { label: "bot C's approved library skills put back", op: "restore", bot: { id: "bot-c", assignedSkills: ["theta", "kappa", "zeta"] } },
  { label: "the bots with skill state", op: "ids" },
];
const sha = (text) => (typeof text === "string" && text.startsWith("$sha:") ? (() => { const name = text.slice(5); return skills.readManifest("bot-a")[name]?.sha256 ?? createHashOf(md(name, `${name[0].toUpperCase()}${name.slice(1)} notes.`)); })() : text);
const { createHash } = await import("node:crypto");
const createHashOf = (text) => createHash("sha256").update(text).digest("hex");

const steps = [];
for (const op of OPS) {
  let answer = null;
  const patches = [];
  if (op.op === "install") {
    const installed = skills.installSkill(op.bot, op.source, op.files);
    assert.ok(!("error" in installed), JSON.stringify(installed));
    if (op.enabled) assert.ok(!("error" in skills.setSkillEnabled(op.bot, op.files[0].content.match(/name: (.*)/)[1], true)));
  } else if (op.op === "tamper") writeFileSync(join(DATA, op.path), op.content);
  else if (op.op === "library") assert.ok(!("error" in installLibrarySkill({ name: op.name, instructions: op.instructions, source: "Local folder", reviewState: op.approved ? "approved" : "disabled" })));
  else if (op.op === "boot") {
    const { ranAt: _ranAt, ...report } = migration.runSkillsLibraryBootSweep({ bots: op.bots, patch: (botId, assignedSkills) => patches.push({ botId, assignedSkills }) });
    answer = report;
  } else if (op.op === "migrate") {
    const { ranAt: _ranAt, ...report } = migration.migrateBotSkillsToLibrary(op.bot);
    answer = report;
  } else if (op.op === "manifest") {
    answer = migration.restoreManifestEntry(op.bot, op.name, { ...op.entry, ...(op.entry.sha256 ? { sha256: sha(op.entry.sha256) } : {}) });
  } else if (op.op === "rollback") {
    const { ranAt: _ranAt, ...report } = migration.runSkillsLibraryRollbackSweep({ bots: op.bots });
    answer = report;
  } else if (op.op === "restore") {
    const { ranAt: _ranAt, ...report } = migration.restoreBotSkillsFromLibrary(op.bot);
    answer = report;
  } else answer = migration.botIdsWithSkillState(DATA);
  steps.push({ ...op, answer: answer && JSON.parse(hide(JSON.stringify(answer))), patches, tree: tree() });
}
assert.ok(readDepartmentSkills(skillsLibraryRoot()));
process.stdout.write(`${JSON.stringify({ upstream: "pinned", steps }, null, 1)}\n`);
process.exit(0);
