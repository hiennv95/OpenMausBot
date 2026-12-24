// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/skill-share-oracle.mjs
// A learned skill shared with the bot's team through the library as pinned Node's skill-share.ts does it: who gets it and
// who is skipped (a wider audience, a skill of their own), what a conversation that started before the share keeps and
// the one-time note it gets, a teammate's rewrite of the shared skill, its Undo and the share's Undo.
import assert from "node:assert/strict";
import { lstatSync, readdirSync, readFileSync, readlinkSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { createHash } from "node:crypto";
import { importUpstream } from "./upstream-source.mjs";

const given = process.env.OMB_DATA_DIR;
assert.ok(given, "set OMB_DATA_DIR to an empty temporary folder before the process starts");
const DATA = realpathSync(given);
const hide = (text) => text.split(DATA).join("<DATA>").split(given).join("<DATA>");

const skills = await importUpstream("server/skills.ts");
const { readSkillLibraryIndex } = await importUpstream("server/skill-library.ts");
const share = await importUpstream("server/skill-share.ts");

const md = (name, description, body = "") => `---\nname: ${name}\ndescription: ${description}\n---\n\n# ${name}\n${body}`;
const sha = (text) => createHash("sha256").update(text).digest("hex");
const tree = () => {
  const out = [];
  const walk = (dir) => {
    for (const name of readdirSync(dir).sort()) {
      const full = join(dir, name);
      const info = lstatSync(full);
      const path = full.replace(DATA, "<DATA>");
      if (info.isSymbolicLink()) out.push({ path, kind: "link", target: hide(readlinkSync(full)) });
      else if (info.isDirectory()) { out.push({ path, kind: "dir" }); if (name !== "link-removal") walk(full); }
      else if (!path.includes("/staged/")) out.push({ path, kind: "file", mode: info.mode & 0o777, text: hide(readFileSync(full, "utf8")) });
    }
  };
  walk(DATA);
  return out;
};

const team = { people: ["a@example.com", "@team.example"] };
const recap = md("recap-notes", "Use when writing meeting recaps.", "\n1. List who came.\n");
const recap2 = md("recap-notes", "Use when writing meeting recaps.", "\n1. List who came.\n2. Note decisions.\n");
const BOTS = [
  { id: "bot-a", name: "Ada", visibility: team },
  { id: "bot-b", name: "Bea", visibility: { people: ["b@team.example"] } },
  { id: "bot-c", name: "Cy" },
  { id: "bot-d", name: "Dee", section: "Sales", visibility: { people: ["a@example.com"] } },
  { id: "bot-e", name: "Eve", section: " ", visibility: { people: ["a@example.com"] } },
];
const OPS = [
  { op: "learn", bot: "bot-a", skillMd: recap },
  { op: "learn", bot: "bot-a", skillMd: md("with-refs", "Use with references."), references: [{ path: "references/more.md", content: "More.\n" }] },
  { op: "learn", bot: "bot-a", skillMd: md("quiet-one", "Use when quiet.") },
  { op: "disable", bot: "bot-a", name: "quiet-one" },
  { op: "import", bot: "bot-a", skillMd: md("brought-in", "Brought in from a folder.") },
  { op: "learn", bot: "bot-e", skillMd: md("recap-notes", "Eve's own recaps.") },
  { op: "learn", bot: "bot-a", skillMd: md("twin-notes", "Use for twin notes.") },
  { op: "learn", bot: "bot-b", skillMd: md("twin-notes", "Use for twin notes.") },
  { label: "share a version the receipt did not apply", op: "share", bot: "bot-a", name: "recap-notes", expect: "0".repeat(64), now: 1000 },
  { label: "share an imported skill", op: "share", bot: "bot-a", name: "brought-in", now: 1000 },
  { label: "share a switched-off skill", op: "share", bot: "bot-a", name: "quiet-one", now: 1000 },
  { label: "share a skill with references", op: "share", bot: "bot-a", name: "with-refs", now: 1000 },
  { label: "share an unknown skill", op: "share", bot: "bot-a", name: "ghost", now: 1000 },
  { label: "share the recap skill", op: "share", bot: "bot-a", name: "recap-notes", expect: sha(recap), audience: team, now: 2000 },
  { label: "share it again", op: "share", bot: "bot-a", name: "recap-notes", now: 2500 },
  { label: "share twin notes", op: "share", bot: "bot-a", name: "twin-notes", now: 3000 },
  { label: "share Bea's identical twin notes", op: "share", bot: "bot-b", name: "twin-notes", now: 3500 },
  { label: "Bea's share times", op: "times", bot: "bot-b" },
  { label: "a conversation started before the share", op: "conversation", bot: "bot-b", startedAt: 1500 },
  { label: "a conversation started after it", op: "conversation", bot: "bot-b", startedAt: 5000 },
  { label: "a new conversation", op: "conversation", bot: "bot-b" },
  { label: "the note for the older conversation", op: "note", bot: "bot-b", thread: "t-old", startedAt: 1500, private: [], commit: true },
  { label: "the note once it was given", op: "note", bot: "bot-b", thread: "t-old", startedAt: 1500, private: [] },
  { label: "the note hidden by a private skill", op: "note", bot: "bot-b", thread: "t-other", startedAt: 1500, private: ["recap-notes", "twin-notes"] },
  { label: "Bea may edit the shared skill", op: "editable", bot: "bot-b", name: "recap-notes" },
  { label: "Eve may not: she has her own", op: "editable", bot: "bot-e", name: "recap-notes" },
  { label: "Cy may not: not assigned", op: "editable", bot: "bot-c", name: "recap-notes" },
  { label: "a revision too short", op: "update", bot: "bot-b", name: "recap-notes", skillMd: recap2, expect: sha(recap).slice(0, 8), audience: team, now: 6000 },
  { label: "a revision of another version", op: "update", bot: "bot-b", name: "recap-notes", skillMd: recap2, expect: "a".repeat(12), audience: team, now: 6000 },
  { label: "a rewrite with another name", op: "update", bot: "bot-b", name: "recap-notes", skillMd: md("other-name", "Other."), expect: sha(recap).slice(0, 12), audience: team, now: 6000 },
  { label: "a rewrite that changes nothing", op: "update", bot: "bot-b", name: "recap-notes", skillMd: recap, expect: sha(recap).slice(0, 12), audience: team, now: 6000 },
  { label: "a rewrite of a skill Bea does not have", op: "update", bot: "bot-c", name: "recap-notes", skillMd: recap2, expect: sha(recap), now: 6000 },
  { op: "assign", bot: "bot-c", names: ["recap-notes"] },
  { label: "a rewrite while a wider bot has it", op: "update", bot: "bot-b", name: "recap-notes", skillMd: recap2, expect: sha(recap), now: 6000 },
  { op: "assign", bot: "bot-c", names: [] },
  { label: "Bea rewrites it for the team", op: "update", bot: "bot-b", name: "recap-notes", skillMd: recap2, expect: sha(recap).slice(0, 12).toUpperCase(), assignOnward: true, audience: team, now: 7000 },
  { label: "undo the rewrite", op: "undo", author: "bot-b", name: "recap-notes", action: "update", from: "Bea rewrites it for the team" },
  { label: "undo the rewrite again", op: "undo", author: "bot-b", name: "recap-notes", action: "update", from: "Bea rewrites it for the team" },
  { label: "undo an update without what it replaced", op: "undo", author: "bot-a", name: "recap-notes", action: "update", from: "share the recap skill" },
  { label: "undo the share", op: "undo", author: "bot-a", name: "recap-notes", action: "create", from: "share the recap skill" },
  { label: "undo it again", op: "undo", author: "bot-a", name: "recap-notes", action: "create", from: "share the recap skill" },
  { label: "the times after", op: "times", bot: "bot-b" },
];

const bots = BOTS.map((bot) => ({ ...bot }));
const steps = [];
for (const op of OPS) {
  const patches = [];
  const patchAssigned = (botId, assignedSkills) => {
    patches.push({ botId, assignedSkills });
    bots.find((bot) => bot.id === botId).assignedSkills = assignedSkills;
  };
  const bot = bots.find((one) => one.id === (op.bot ?? op.author));
  let answer = null;
  if (op.op === "learn") {
    const staged = skills.stageSkillWrite(op.bot, { action: "create", files: [{ path: "SKILL.md", content: op.skillMd }, ...(op.references ?? [])], source: "learn:conversation" });
    assert.ok(!("error" in staged), JSON.stringify(staged));
    assert.ok(!("error" in skills.applyStagedSkillWrite(op.bot, staged.id, {})));
  } else if (op.op === "disable") assert.ok(!("error" in skills.setSkillEnabled(op.bot, op.name, false)));
  else if (op.op === "import") {
    assert.ok(!("error" in skills.installSkill(op.bot, "Local folder", [{ path: "SKILL.md", content: op.skillMd }])));
    assert.ok(!("error" in skills.setSkillEnabled(op.bot, op.skillMd.match(/name: (.*)/)[1], true)));
  } else if (op.op === "assign") bot.assignedSkills = op.names;
  else if (op.op === "share") answer = share.shareLearnedSkill({ author: bot, bots, name: op.name, patchAssigned, expectSha256: op.expect, ...(op.audience ? { audience: op.audience } : {}), now: op.now });
  else if (op.op === "times") answer = share.sharedAssignmentTimes(op.bot);
  else if (op.op === "conversation") answer = share.conversationAssignedSkills(op.bot, bot.assignedSkills, op.startedAt) ?? null;
  else if (op.op === "note") {
    const note = share.prepareShareNote(op.bot, op.thread, bot.assignedSkills, op.startedAt, op.private);
    if (op.commit) note.commit();
    answer = { text: note.text };
  } else if (op.op === "editable") answer = share.sharedSkillEditable(op.bot, bot.assignedSkills, op.name);
  else if (op.op === "update") {
    const result = share.updateSharedLearnedSkill({ bot, bots, name: op.name, skillMd: op.skillMd, expectSha256: op.expect, patchAssigned, assignOnward: op.assignOnward, ...(op.audience ? { audience: op.audience } : {}), now: op.now });
    answer = result;
  } else if (op.op === "undo") {
    const from = steps.find((step) => step.label === op.from).answer;
    const record = from.share ?? from;
    answer = share.undoSharedLearnedSkill({ authorId: op.author, name: op.name, action: op.action, share: record, ...(from.previous && op.author === "bot-b" ? { previous: from.previous } : {}), bots, patchAssigned });
  }
  steps.push({ ...op, answer: answer === null ? null : JSON.parse(hide(JSON.stringify(answer))), patches, bots: JSON.parse(JSON.stringify(bots)), tree: tree() });
}
assert.ok(readSkillLibraryIndex());
process.stdout.write(`${JSON.stringify({ upstream: "pinned", bots: BOTS, steps }, null, 1)}\n`);
process.exit(0);
