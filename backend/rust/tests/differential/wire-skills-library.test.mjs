import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { readFile, readdir, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";
import { fixture, request } from "./bot-move-rest-harness.mjs";
import { SERVERS, callers, dirless, fetchBoth, view } from "./cloud-send-callers.mjs";

const json = (value) => JSON.stringify(value);
const sha256 = (text) => createHash("sha256").update(text).digest("hex");

const HOME = mkdtempSync(join(tmpdir(), "omb-skills-library-home-"));
process.env.OMB_TEST_HOME = HOME;
process.once("exit", () => rmSync(HOME, { recursive: true, force: true }));

const LIBRARY = { features: { skillsLibrary: true } };
const SKILLS = [["alpha", "Does alpha things"], ["beta", "Beta helper"], ["gamma", "Gamma, left off"]];

const ARRANGE = `
  const { ensureSections } = await import(${json(upstreamPath("server/section-context.ts"))});
  ensureSections(["Sales", "Support"]);
  const { installLibrarySkill } = await import(${json(upstreamPath("server/skill-library.ts"))});
  for (const [name, description] of ${json(SKILLS)}) {
    const instructions = "---\\nname: " + name + "\\ndescription: " + description + "\\n---\\n# " + name + "\\nBody of " + name + "\\n";
    const done = installLibrarySkill({ name, instructions, source: "local-import", reviewState: "approved" });
    if ("error" in done) throw new Error(done.error);
  }
  store.createTask(bots.one, "Side chat", false);
  store.patchBot(bots.one, { assignedSkills: ["alpha"] });
`;

/** A folder set aside is named after its skill and a random id. */
const ARCHIVE_ID = /\.[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\//;
const CLOCK = /"(importedAt|updatedAt|at|createdAt|enabledAt|disabledAt|archivedAt|renamedAt|startedAt|sharedAt)":\s?("[^"]*"|\d+)/g;

/** The moment a bot was last handed a skill: a skill name keyed to epoch milliseconds. */
const MOMENT = /"([a-z0-9-]+)":\s?\d{13}\b/g;

/**
 * Every file under the library and the bots' skill state of a data folder, with the moments in it replaced. The fixture
 * starts Node on a copy of the folder, whose links still point into the folder Rust runs on, so the list of links each
 * server keeps (`managed-links.json`) is the one file that cannot agree and is left out.
 */
async function onDisk(dir) {
  const out = {};
  const walk = async (rel) => {
    for (const entry of await readdir(join(dir, rel), { withFileTypes: true }).catch(() => [])) {
      const path = join(rel, entry.name);
      if (entry.isDirectory()) await walk(path);
      else if (!entry.isSymbolicLink() && entry.name !== "managed-links.json") out[path.replace(ARCHIVE_ID, ".<id>/")] = (await readFile(join(dir, path), "utf8")).replace(CLOCK, '"$1":"<x>"').replace(MOMENT, '"$1":"<x>"');
    }
  };
  await walk("skills-library");
  await walk("skill-state");
  return out;
}

const assigned = async (dir) => Object.fromEntries(JSON.parse(await readFile(join(dir, "bots.json"), "utf8")).map((bot) => [bot.id, bot.assignedSkills ?? null]));

/**
 * The records of bots.json. `mainThreadKept` and `threadsIn` are left out: Node's first save writes them for every bot,
 * Rust's only for the bot it saves.
 */
const records = (side) => readFile(join(side.dir, "bots.json"), "utf8")
  .then((text) => JSON.parse(text.replace(CLOCK, '"$1":"<x>"')).map(({ mainThreadKept: _kept, threadsIn: _in, ...bot }) => bot));

/** Two servers on one seeded library, each asked the same thing, with their answers, bot frames and files compared. */
async function rig(t, format, options = {}) {
  const live = await fixture(t, format, { names: ["one", "two"], arrange: ARRANGE, config: () => LIBRARY, rustEnv: { HOME }, ...options });
  const sides = () => [live.live.node, live.live.rust];
  const ask = (side, method, path, body) => request(side.url, path, {
    method, headers: { "content-type": "application/json", ...live.ownerHeaders(side.url) }, ...(body === undefined ? {} : { body: json(body) }),
  });
  const same = (side, value) => JSON.parse(JSON.stringify(dirless(side, value)).replace(CLOCK, '"$1":"<x>"'));
  const both = async (method, path, body) => {
    const mark = live.live.streams.map((stream) => stream.frames.length);
    const [theirs, ours] = await Promise.all(sides().map((side) => ask(side, method, path, body)));
    assert.deepEqual(same(live.live.rust, ours), same(live.live.node, theirs), `${method} ${path} ${json(body)}`);
    return { answer: theirs, mark };
  };
  /** The bot frames of one bot since `mark`, once each server has sent one. */
  const botFrames = async (mark, bot) => {
    const out = [];
    for (const [side, stream] of live.live.streams.entries()) {
      const sent = (frame) => frame.kind === "bot" && frame.bot.id === bot && stream.frames.indexOf(frame) >= mark[side];
      await stream.until(sent, 15_000);
      out.push(stream.frames.filter(sent).map(({ seq: _seq, ...frame }) => same(sides()[side], frame)));
    }
    return out;
  };
  const agree = async (label) => {
    assert.deepEqual(await assigned(live.live.rust.dir), await assigned(live.live.node.dir), `bots.json after ${label}`);
    assert.deepEqual(await records(live.live.rust), await records(live.live.node), `the bot records after ${label}`);
    assert.deepEqual(await onDisk(live.live.rust.dir), await onDisk(live.live.node.dir), `data folder after ${label}`);
  };
  return { live, ask, both, botFrames, agree, same };
}

for (const format of [2, 3]) {
  test(`skills library assignments, format ${format}: the same answers, bot records and frames as pinned Node`, { timeout: 900_000 }, async (t) => {
    const { live, ask, both, botFrames, agree } = await rig(t, format);
    const [one, two] = [live.ids.one, live.ids.two];

    let step = await both("PUT", `/api/bots/${one}/skills-library`, { skills: ["alpha", "beta"] });
    assert.equal(step.answer.status, 200);
    let [theirs, ours] = await botFrames(step.mark, one);
    assert.ok(theirs.length >= 1);
    assert.deepEqual(ours, theirs, "the bot frames of an assignment");
    await agree("an assignment");

    await both("PUT", `/api/bots/${two}/skills-library`, { skills: ["alpha", "gamma", "alpha"] });
    await both("PUT", `/api/bots/${one}/skills-library`, { skills: ["nothing"] });
    await both("PUT", `/api/bots/nobody/skills-library`, { skills: [] });
    await both("PUT", `/api/bots/${one}/skills-library`, { skills: "alpha" });
    await agree("assignments");

    step = await both("DELETE", `/api/bots/${one}/skills-library/beta`);
    assert.equal(step.answer.status, 200);
    [theirs, ours] = await botFrames(step.mark, one);
    assert.deepEqual(ours, theirs, "the bot frames of an unassignment");
    await both("DELETE", `/api/bots/${one}/skills-library/beta`);
    await both("DELETE", `/api/bots/nobody/skills-library/alpha`);
    await agree("an unassignment");

    const text = await readFile(join(live.live.node.dir, "skills-library", "skills", "alpha", "SKILL.md"), "utf8");
    step = await both("PATCH", "/api/skills-library/alpha", { rename: "alpha-two", sha256: sha256(text) });
    assert.equal(step.answer.status, 200);
    [theirs, ours] = await botFrames(step.mark, two);
    assert.deepEqual(ours, theirs, "the bot frames of a rename");
    await both("PATCH", "/api/skills-library/alpha-two", { rename: "gamma", sha256: sha256(text) });
    await both("PATCH", "/api/skills-library/alpha-two", { rename: "alpha-three", sha256: "0".repeat(64) });
    await agree("a rename");

    await live.reboot();
    await agree("a restart");
    const roster = async (side) => (await ask(side, "GET", "/api/bots?messages=0")).body.bots.map((bot) => [bot.id, bot.assignedSkills ?? null]);
    assert.deepEqual(await roster(live.live.rust), await roster(live.live.node), "the roster after a restart");

    assert.equal((await both("POST", "/api/move/freeze", { cloud: "https://omb-t-1.fly.dev" })).answer.status, 200);
    const frozen = await assigned(live.live.rust.dir);
    for (const [method, path, body] of [["PUT", `/api/bots/${two}/skills-library`, { skills: [] }], ["DELETE", `/api/bots/${two}/skills-library/gamma`], ["PATCH", "/api/skills-library/gamma", { enabled: false }]]) {
      assert.equal((await both(method, path, body)).answer.status, 409, `${method} ${path}`);
    }
    assert.deepEqual(await assigned(live.live.rust.dir), frozen, "a frozen server writes nothing");
  });
}

const skillMd = (name, description) => `---\nname: ${name}\ndescription: ${description}\n---\n# ${name}\nBody of ${name}\n`;
const clockless = (value) => JSON.parse(JSON.stringify(value).replace(CLOCK, '"$1":"<x>"'));
const DELTA = skillMd("delta", "Delta, imported later");
const TEMPLATE = { name: "tpl-one", description: "From a template", warnings: [], source: "template", text: skillMd("tpl-one", "From a template"), enabled: true };

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`skills library routes, format ${format}, ${server}: every caller is answered as pinned Node answers it`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one", "two"], config: (ids) => ({ ...config(ids), ...LIBRARY }), arrange: ARRANGE, rustEnv: { HOME } });
    const [node, rust] = found.sides;
    const [bot, other] = [found.live.ids.one, found.live.ids.two];
    const listed = (await found.ask(node, 0, "owner", "GET", "/api/bots?messages=0")).body;
    const record = (listed.bots ?? listed).find((one) => one.id === bot);
    const [main, side] = [record.threadId, record.tasks.find((task) => task.threadId !== record.threadId).threadId];
    const base = `/api/bots/${bot}/skills`;
    const text = (name) => readFile(join(node.dir, "skills-library", "skills", name, "SKILL.md"), "utf8");
    const SERVED = [
      ["GET", base], ["GET", `${base}?threadId=${main}`], ["GET", `${base}?threadId=${side}`], ["GET", `${base}?threadId=nothing`],
      ["GET", `${base}/alpha`], ["GET", `${base}/gamma`], ["GET", `${base}/none`], ["GET", `/api/bots/nobody/skills`], ["GET", `/api/bots/nobody/skills/alpha`],
      ["GET", "/api/skills-library"], ["GET", "/api/skills-library/alpha"], ["GET", "/api/skills-library/none"], ["GET", "/api/skills-library/Alpha"],
      ["POST", "/api/skills-library", json({ text: DELTA })], ["POST", "/api/skills-library", json({ text: DELTA })], ["POST", "/api/skills-library", "{}"],
      ["POST", "/api/skills-library", json({ text: "no front matter" })], ["POST", "/api/skills-library", "["],
      ["PATCH", "/api/skills-library/delta", json({ enabled: true })], ["PATCH", "/api/skills-library/delta", json({ enabled: false })],
      ["PATCH", "/api/skills-library/delta", json({ everyBot: true })], ["PATCH", "/api/skills-library/delta", json({ everyBot: false })],
      ["PATCH", "/api/skills-library/delta", json({ departments: ["Sales"] })], ["PATCH", "/api/skills-library/delta", json({ departments: ["Nowhere"] })],
      ["PATCH", "/api/skills-library/delta", json({ departments: [] })], ["PATCH", "/api/skills-library/delta", "{}"],
      ["PATCH", "/api/skills-library/delta", json({ enabled: true, everyBot: true })], ["PATCH", "/api/skills-library/delta", "["],
      ["PATCH", "/api/skills-library/none", json({ enabled: true })], ["PATCH", "/api/skills-library/delta", json({ rename: "delta-two" })],
      ["PATCH", "/api/skills-library/delta", json({ rename: "delta-two", sha256: sha256(DELTA) })],
      ["PATCH", "/api/skills-library/delta-two", json({ rename: "alpha", sha256: sha256(DELTA) })],
      ["PUT", `/api/bots/${bot}/skills-library`, json({ skills: ["alpha", "beta"] })], ["GET", base], ["GET", `${base}?threadId=${side}`],
      ["PUT", `/api/bots/${other}/skills-library`, json({ skills: ["gamma"] })], ["PUT", `/api/bots/${bot}/skills-library`, json({ skills: ["nothing"] })],
      ["PUT", `/api/bots/${bot}/skills-library`, json({ skills: "alpha" })], ["PUT", "/api/bots/nobody/skills-library", json({ skills: [] })],
      ["PUT", `/api/bots/${bot}/skills-library`, "{}"], ["GET", base],
      ["DELETE", `/api/bots/${bot}/skills-library/beta`], ["DELETE", `/api/bots/${bot}/skills-library/beta`], ["DELETE", "/api/bots/nobody/skills-library/alpha"],
      ["DELETE", `/api/bots/${bot}/skills-library/Beta`], ["GET", base],
      ["POST", `/api/bots/${bot}/skill-template`, json(TEMPLATE)], ["POST", `/api/bots/${bot}/skill-template`, json({ ...TEMPLATE, name: "other" })],
      ["POST", `/api/bots/${bot}/skill-template`, json({ ...TEMPLATE, enabled: "yes" })], ["POST", `/api/bots/nobody/skill-template`, json(TEMPLATE)],
      ["POST", `/api/bots/${bot}/skill-template`, "{}"], ["GET", base],
      ["PATCH", `${base}/tpl-one`, json({ enabled: false })], ["PATCH", `${base}/alpha`, json({ enabled: false })], ["PATCH", `${base}/alpha`, json({ enabled: true })],
      ["DELETE", `${base}/tpl-one`], ["DELETE", `${base}/alpha`], ["DELETE", `${base}/alpha`], ["GET", base], ["GET", "/api/skills-library"],
      ["PUT", `/api/skills-library`, "{}"], ["DELETE", `/api/skills-library/alpha`], ["POST", `/api/skills-library/alpha`, "{}"],
      ["GET", `/api/bots/${bot}/skills-library`], ["POST", `/api/bots/${bot}/skills-library`, "{}"], ["PATCH", `/api/bots/${bot}/skills-library/alpha`, "{}"],
      ["GET", `/api/bots/${bot}/skill-template`], ["PUT", `/api/bots/${bot}/skill-template`, "{}"],
      ["POST", `${base}/alpha/share`, "{}"], ["POST", `${base}/nothing/share`, "{}"], ["POST", `/api/bots/nobody/skills/alpha/share`, "{}"],
      ["POST", `/api/threads/${main}/share-skill`, "{}"], ["POST", `/api/threads/${main}/share-skill`, json({ requestId: "nothing" })],
      ["POST", `/api/threads/${main}/share-skill`, "["], ["GET", `${base}/alpha/share`], ["GET", `/api/threads/${main}/share-skill`],
    ];
    let compared = 0;
    let refusals = 0;
    const served = [];
    for (const caller of found.who) {
      for (const [method, path, body] of SERVED) {
        const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
        if (caller === "owner") served.push(theirs.status);
        assert.deepEqual(clockless(view(rust, ours)), clockless(view(node, theirs)), `${caller} ${method} ${path} ${body ?? ""}`);
        compared++;
        if (theirs.status === 401 || theirs.status === 403) refusals++;
      }
    }
    assert.ok(compared > 600 && refusals > 100, `${compared} compared, ${refusals} refused`);
    assert.ok(served.filter((status) => status >= 200 && status < 300).length >= 25, `the owner was served: ${served}`);
    assert.equal(served.includes(501), false, "nothing Node answers is refused with 501");
    assert.deepEqual(await onDisk(rust.dir), await onDisk(node.dir), "the same files");
    const before = await onDisk(rust.dir);
    const fetched = await found.ask(rust, 1, "owner", "POST", base, json({ source: "owner/repo" }));
    assert.equal(fetched.status, 501, "an import from the network is refused");
    assert.deepEqual(await onDisk(rust.dir), before, "and writes nothing");
    for (const method of ["POST", "DELETE"]) {
      const everyBot = await found.ask(rust, 1, "owner", method, `${base}/alpha/all-bots`);
      assert.equal(everyBot.status, 501, `${method} on all of the person's bots is refused`);
      assert.match(everyBot.body.error, /on all of a person's bots is not ported/);
    }
    assert.deepEqual(await onDisk(rust.dir), before, "and writes nothing");
    assert.deepEqual(await assigned(rust.dir), await assigned(node.dir), "the same assignments");
    assert.ok((await text("alpha")).length > 0);
  });
}

const OWN_SKILLS = `
  const { installSkill, setSkillEnabled } = await import(${json(upstreamPath("server/skills.ts"))});
  const folder = (name, body) => { const content = Buffer.from("---\\nname: " + name + "\\ndescription: " + name + " helper\\n---\\n# " + name + "\\n" + body + "\\n"); return [{ path: "SKILL.md", content, executable: false, kind: "file", size: content.length }]; };
  for (const [bot, name, body] of [["one", "plan-trip", "Same"], ["one", "write-memo", "Mine"], ["one", "unique-one", "Only here"], ["two", "plan-trip", "Same"], ["two", "write-memo", "Theirs"]]) {
    const done = installSkill(bots[bot], "Local folder", folder(name, body));
    if ("error" in done) throw new Error(done.error);
    if (name !== "unique-one") { const on = setSkillEnabled(bots[bot], name, true); if ("error" in on) throw new Error(on.error); }
  }
`;

const startupTrees = (live) => Promise.all([live.live.rust, live.live.node].map(async (side) => ({
  files: await onDisk(side.dir), assigned: await assigned(side.dir),
})));

for (const format of [2, 3]) {
  test(`skills library start-up, format ${format}: the sweep on boot and the rollback leave pinned Node's data tree`, { timeout: 900_000 }, async (t) => {
    const flags = { features: { skillsLibrary: true } };
    const live = await fixture(t, format, { names: ["one", "two"], arrange: OWN_SKILLS, config: () => flags, rustEnv: { HOME } });
    let [ours, theirs] = await startupTrees(live);
    assert.deepEqual(ours, theirs, "after the boot sweep");
    assert.ok(Object.keys(theirs.files).some((path) => path.startsWith(join("skills-library", "skills"))), "Node moved a skill into the library");
    assert.ok(Object.values(theirs.assigned).some((names) => names?.length), "and assigned it");

    flags.features = { skillsLibrary: false };
    await writeFile(join(live.root, "config.json"), JSON.stringify({ ...JSON.parse(await readFile(join(live.root, "config.json"), "utf8")), ...flags }));
    await live.reboot();
    [ours, theirs] = await startupTrees(live);
    assert.deepEqual(ours, theirs, "after the rollback sweep");
    assert.ok(Object.keys(theirs.files).some((path) => path.startsWith("skill-state") && path.includes("skills")), "Node put copies back");
  });
}

test("skills library start-up: a rename record that cannot be read is logged and the server still starts", { timeout: 900_000 }, async (t) => {
  const arrange = `${OWN_SKILLS}
    const { mkdirSync, writeFileSync } = await import("node:fs");
    const { join } = await import("node:path");
    mkdirSync(join(process.env.OMB_DATA_DIR, "skills-library", "rename-recovery"), { recursive: true });
    writeFileSync(join(process.env.OMB_DATA_DIR, "skills-library", "rename-recovery", "intent.json"), "not json");
  `;
  const live = await fixture(t, 3, { names: ["one", "two"], arrange, config: () => LIBRARY, rustEnv: { HOME } });
  const [ours, theirs] = await startupTrees(live);
  assert.deepEqual(ours, theirs, "nothing moved");
  assert.equal((await request(live.live.rust.url, "/api/bots?messages=0", { headers: live.ownerHeaders(live.live.rust.url) })).status, 200);
});

for (const mode of ["ask", "auto", "off"]) {
  test(`sharing a learned skill, mode ${mode}: the Skills page's Share leaves pinned Node's answers, assignments and frames`, { timeout: 600_000 }, async (t) => {
    const arrange = `${ARRANGE}
      for (const [bot, name] of ${json([["one", "learned-a"], ["one", "learned-b"], ["two", "learned-c"]])}) {
        const instructions = "---\\nname: " + name + "\\ndescription: " + name + " helper\\n---\\n# " + name + "\\n";
        const done = installLibrarySkill({ name, instructions, source: "learn:conversation", reviewState: "approved" });
        if ("error" in done) throw new Error(done.error);
        store.patchBot(bots[bot], { assignedSkills: [...(store.bot(bots[bot]).assignedSkills ?? []), name] });
      }
    `;
    const { live, ask, both, botFrames, agree, same } = await rig(t, 3, { arrange, config: () => ({ features: { skillsLibrary: true, shareLearnedSkills: mode } }) });
    const [one, two] = [live.ids.one, live.ids.two];
    const listing = async (bot) => (await ask(live.live.rust, "GET", `/api/bots/${bot}/skills`)).body;

    let step = await both("POST", `/api/bots/${one}/skills/learned-a/share`, {});
    assert.equal(step.answer.status, mode === "off" ? 404 : 200, JSON.stringify(step.answer.body));
    if (mode !== "off") {
      const [theirs, ours] = await botFrames(step.mark, two);
      assert.deepEqual(ours, theirs, "the bot frames of a share");
    }
    await agree("a share");
    await both("POST", `/api/bots/${one}/skills/learned-a/share`, {});
    await both("POST", `/api/bots/${one}/skills/learned-a/share`, "[");
    await both("POST", `/api/bots/${one}/skills/nothing/share`, {});
    await both("POST", `/api/bots/nobody/skills/learned-a/share`, {});
    await both("POST", `/api/bots/${two}/skills/learned-c/share`, {});
    await both("POST", `/api/bots/${one}/skills/learned-b/share`, {});
    await agree("shares");
    for (const bot of [one, two]) {
      const [a, b] = await Promise.all([live.live.node, live.live.rust].map((side) => ask(side, "GET", `/api/bots/${bot}/skills`).then(({ body }) => same(side, body))));
      assert.deepEqual(b, a, "the listing after a share");
    }
    assert.ok((await listing(two)).skills.length > 0);
    for (const path of [`/api/threads/${(await ask(live.live.node, "GET", "/api/bots?messages=0")).body.bots[0].threadId}/share-skill`]) {
      await both("POST", path, { requestId: "nothing" });
      await both("POST", path, {});
      await both("POST", path, "[");
    }
  });
}

/** Node's own code seeds a receipt (a change that applied on its own) and an open batch card, as a turn would have left them. */
const CARDS = `
  const { stageSkillWrite, applySkillWriteWithReceipt } = await import(${json(upstreamPath("server/skills.ts"))});
  const { skillCardCopy, skillRequestData, previousSkillVersion } = await import(${json(upstreamPath("server/skill-request-card.ts"))});
  const { learnSource } = await import(${json(upstreamPath("server/skill-learn.ts"))});
  const { stageSkillBatch } = await import(${json(upstreamPath("server/skill-batch.ts"))});
  const md = (name) => "---\\nname: " + name + "\\ndescription: " + name + " helper\\n---\\n# " + name + "\\nUse " + name + ".\\n";
  const from = (botId) => { const bot = store.bot(botId); return { botId, name: bot.name, color: bot.color }; };
  function receipt(botId, threadId, name, action = "create", target) {
    const staged = stageSkillWrite(botId, { action, targetName: target, files: [{ path: "SKILL.md", content: md(name) }], gist: name + " gist", source: learnSource("conversation") });
    if ("error" in staged) throw new Error(staged.error);
    const previous = previousSkillVersion(botId, staged);
    const done = applySkillWriteWithReceipt(botId, staged, () => {
      const copy = skillCardCopy(staged);
      const payload = skillRequestData({ botId, threadId, staged, applied: true, previous });
      store.appendMessage(threadId, { role: "bot", kind: "options", from: from(botId), card: {
        title: "Skill \\"" + staged.name + "\\" " + (action === "create" ? "enabled" : "updated"), subtitle: copy.subtitle, options: [], answered: "allow", autoApplied: true,
        requestId: payload.requestId, tool: copy.tool, skillRequest: payload } });
    });
    if ("error" in done) throw new Error(done.error);
  }
  const { createSkillsLibraryHost } = await import(${json(upstreamPath("server/host/skills-library.ts"))});
  function appendSkillRequestCard(args) {
    const copy = skillCardCopy(args.staged);
    const payload = skillRequestData(args), requestId = payload.requestId;
    const renamed = args.staged.action === "rename";
    store.appendMessage(args.threadId, { role: "bot", kind: "options", from: from(args.botId), card: {
      title: renamed ? "Skill \\"" + args.staged.from + "\\" renamed to \\"" + args.staged.name + "\\"" : "Skill \\"" + args.staged.name + "\\" updated", subtitle: copy.subtitle, options: [],
      answered: "allow", autoApplied: true, requestId, tool: copy.tool, skillRequest: payload } });
    return { requestId, summary: "renamed" };
  }
  const host = createSkillsLibraryHost({ store, cfg: { features: { skillsLibrary: true, shareLearnedSkills: "ask" } }, appendSkillRequestCard });
  async function batch(botId, threadId, names) {
    const done = await stageSkillBatch({ botId, threadId, value: { skills: names.map((name) => ({ action: "create", skill_md: md(name), source: "conversation", gist: name + " gist" })) }, direct: null,
      prepare: async (item) => item, editable: () => false, applyDirect: () => ({}),
      appendCard: (card) => {
        store.appendMessage(threadId, { role: "bot", kind: "options", from: from(botId), card: { title: "Apply " + names.length + " skills?", subtitle: "Review them", options: ["Apply", "Deny"], requestId: card.batchId, tool: "stage_skill", skillBatch: card } });
        return { requestId: card.batchId, summary: "Apply" };
      } });
    if (done.status !== 201) throw new Error(JSON.stringify(done));
  }
`;

const DISPATCH = { HOME, OMB_CLAUDE_DISPATCH: "1" };

/** The card messages of a thread, as one server shows them. */
const cardsOf = async (ask, side, bot) => {
  const found = (await ask(side, "GET", "/api/bots?messages=0")).body.bots.find((one) => one.id === bot);
  const page = await ask(side, "GET", `/api/threads/${found.threadId}/messages?limit=100`);
  return { thread: found.threadId, cards: page.body.messages.filter((message) => message.card?.skillBatch || message.card?.skillRequest) };
};

for (const [format, language] of [[2], [3], [2, "de"]]) {
  test(`a batch card answered by the person, format ${format}${language ? `, in ${language}` : ""}: decisions, review bindings and settled answers as pinned Node`, { timeout: 600_000 }, async (t) => {
    const arrange = `${ARRANGE}${CARDS}
      const threadId = store.bot(bots.one).threadId;
      await batch(bots.one, threadId, ["b-one", "b-two", "b-three"]);
      await batch(bots.one, threadId, ["c-one", "c-two"]);
      await batch(bots.one, threadId, ["d-one", "d-two"]);
      await batch(bots.one, threadId, ["e-one", "e-two"]);
      receipt(bots.one, threadId, "r-one");
    `;
    const { live, ask, both, agree, same } = await rig(t, format, { arrange, config: () => (language ? { language } : {}), rustEnv: DISPATCH });
    const one = live.ids.one;
    const { thread, cards } = await cardsOf(ask, live.live.node, one);
    const batches = cards.filter((message) => message.card.skillBatch);
    assert.equal(batches.length, 4);
    const respond = (card, body) => both("POST", `/api/threads/${thread}/respond`, { requestId: card.requestId, ...body });
    const [first, second, third, fourth] = batches.map((message) => message.card);
    const shas = (card, keep = () => true) => Object.fromEntries(card.skillBatch.items.filter(keep).map((item) => [item.stagedId, item.sha256]));
    const ids = first.skillBatch.items.map((item) => item.stagedId);

    assert.equal((await respond(first, { behavior: "allow" })).answer.status, 409, "approving needs the reviewed copy");
    assert.equal((await respond(first, { behavior: "answer" })).answer.status, 400);
    assert.equal((await respond(first, { behavior: "allow", skillDecisions: { nothing: "allow" } })).answer.status, 400);
    assert.equal((await respond(first, { behavior: "allow", skillDecisions: { [ids[0]]: "maybe" } })).answer.status, 400);
    assert.equal((await respond(first, { behavior: "deny", skillDecisions: { [ids[0]]: "allow" } })).answer.status, 400);
    assert.equal((await respond(first, { behavior: "allow", skillDecisions: { [ids[0]]: "allow" }, reviewedSha256ByStage: { [ids[0]]: "0".repeat(64) } })).answer.status, 409);
    await agree("answers that were refused");
    const partial = await respond(first, { behavior: "allow", skillDecisions: { [ids[0]]: "allow", [ids[1]]: "deny" }, reviewedSha256ByStage: shas(first, (item) => item.stagedId === ids[0]) });
    assert.equal(partial.answer.status, 200, JSON.stringify(partial.answer.body));
    await agree("a partial answer");
    await respond(first, { behavior: "allow", skillDecisions: { [ids[2]]: "deny" } });
    await respond(first, { behavior: "allow", reviewedSha256ByStage: shas(first) });
    await agree("the rest");
    const allowed = await respond(second, { behavior: "allow", reviewedSha256ByStage: shas(second) });
    assert.equal(allowed.answer.status, 200);
    await respond(second, { behavior: "deny" });
    const denied = await respond(third, { behavior: "deny" });
    assert.equal(denied.answer.body.outcome, "rejected");
    await respond(third, { behavior: "allow", reviewedSha256ByStage: shas(third) });
    await agree("allow and deny of whole batches");
    await respond(fourth, { behavior: "allow", reviewedSha256: "0".repeat(64) });
    await respond({ requestId: "nothing" }, { behavior: "allow" });
    await both("POST", `/api/bots/${one}/respond`, { requestId: second.requestId, behavior: "deny", threadId: thread });
    await agree("the answers at the end");
    for (const side of [live.live.node, live.live.rust]) assert.ok((await cardsOf(ask, side, one)).cards.length >= 5);
    const [theirs, ours] = await Promise.all([live.live.node, live.live.rust].map(async (side) => same(side, (await cardsOf(ask, side, one)).cards.map((message) => message.card))));
    assert.deepEqual(ours, theirs, "the cards after the answers");
    const page = (side) => ask(side, "GET", `/api/bots/${one}/skills`).then(({ body }) => same(side, body));
    assert.deepEqual(await page(live.live.rust), await page(live.live.node), "the Skills page");
  });
}

for (const format of [2, 3]) {
  for (const mode of ["ask", "off"]) {
    test(`sharing from a receipt and undoing it, format ${format}, mode ${mode}: the receipts of a conversation and of a room as pinned Node`, { timeout: 600_000 }, async (t) => {
      const arrange = `${ARRANGE}${CARDS}
        const threadId = store.bot(bots.one).threadId;
        for (const name of ["s-one", "s-two", "s-three"]) receipt(bots.one, threadId, name);
        store.patchBot(bots.one, { visibility: { people: ["a@example.com", "b@example.com"] } });
        store.patchBot(bots.two, { visibility: { people: ["a@example.com"] } });
        const room = store.createGroup("Room", [bots.one, bots.two], false, undefined, { id: "room-1", threadId: "room-thread-1" });
        store.patchGroup(room.id, { audienceFloor: { people: ["a@example.com"] } });
        receipt(bots.one, room.threadId, "s-room");
        receipt(bots.one, threadId, "s-four");
        const shared = host.shareFromBot(bots.one, "s-four");
        if ("error" in shared) throw new Error(shared.error);
        const renamed = host.harnessRename(store.bot(bots.one), threadId, "s-four", "s-fourth", shared.sha256.slice(0, 12), "level");
        if (renamed[0] !== 201) throw new Error(JSON.stringify(renamed));
      `;
      const { live, ask, both, agree, same } = await rig(t, format, { arrange, config: () => ({ features: { skillsLibrary: true, shareLearnedSkills: mode } }) });
      const one = live.ids.one;
      const main = await cardsOf(ask, live.live.node, one);
      const room = (await ask(live.live.node, "GET", "/api/threads/room-thread-1/messages?limit=100")).body.messages.filter((message) => message.card?.skillRequest);
      assert.equal(main.cards.length, 5);
      assert.equal(room.length, 1);
      const [first, second, third] = main.cards.map((message) => message.card.requestId);
      const renamed = main.cards.at(-1).card.requestId;
      assert.equal(main.cards.at(-1).card.skillRequest.action, "rename");
      const share = (thread, requestId) => both("POST", `/api/threads/${thread}/share-skill`, requestId === undefined ? {} : { requestId });
      const undo = (thread, requestId) => both("POST", `/api/threads/${thread}/undo`, { requestId });

      await share(main.thread);
      await share(main.thread, "nothing");
      const shared = await share(main.thread, first);
      assert.equal(shared.answer.status, mode === "off" ? 404 : 200, JSON.stringify(shared.answer.body));
      await agree("a share from a receipt");
      await share(main.thread, first);
      await share("room-thread-1", first);
      const inRoom = await share("room-thread-1", room[0].card.requestId);
      if (mode === "ask") assert.equal(inRoom.answer.body.shared.skipped.length, 1, "the room's audience leaves a teammate out");
      await agree("a share from a room");
      const undone = await undo(main.thread, first);
      assert.equal(undone.answer.status, mode === "ask" ? 200 : 409);
      await undo(main.thread, first);
      await share(main.thread, first);
      await undo("room-thread-1", room[0].card.requestId);
      await undo(main.thread, second);
      await share(main.thread, second);
      await agree("undo");
      await share(main.thread, third);
      await both("POST", `/api/bots/${one}/skills/s-three/share`, {});
      await agree("a share of a skill already shared");
      const rolledBack = await undo(main.thread, renamed);
      assert.equal(rolledBack.answer.status, 200, JSON.stringify(rolledBack.answer.body));
      await undo(main.thread, renamed);
      await agree("undoing a rename");
      const everything = async (side) => same(side, {
        main: (await cardsOf(ask, side, one)).cards.map((message) => message.card),
        room: (await ask(side, "GET", "/api/threads/room-thread-1/messages?limit=100")).body.messages.map((message) => message.card).filter(Boolean),
        page: (await ask(side, "GET", `/api/bots/${one}/skills`)).body,
        library: (await ask(side, "GET", "/api/skills-library")).body,
      });
      assert.deepEqual(await everything(live.live.rust), await everything(live.live.node), "cards, the Skills page and the library afterwards");
    });
  }
}
