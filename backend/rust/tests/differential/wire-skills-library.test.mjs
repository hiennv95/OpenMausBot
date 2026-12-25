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

/** Every file under the library and the bots' skill state of a data folder, with the moments in it replaced. */
async function onDisk(dir) {
  const out = {};
  const walk = async (rel) => {
    for (const entry of await readdir(join(dir, rel), { withFileTypes: true }).catch(() => [])) {
      const path = join(rel, entry.name);
      if (entry.isDirectory()) await walk(path);
      else if (!entry.isSymbolicLink()) out[path.replace(ARCHIVE_ID, ".<id>/")] = (await readFile(join(dir, path), "utf8")).replace(CLOCK, '"$1":"<x>"').replace(MOMENT, '"$1":"<x>"');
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

/**
 * The fixture starts Node on a copy of the folder, whose links still point into the folder Rust runs on, so the list of links
 * each server keeps (`managed-links.json`) is the one file that cannot agree after a start.
 */
const startupTrees = (live) => Promise.all([live.live.rust, live.live.node].map(async (side) => {
  const files = await onDisk(side.dir);
  for (const path of Object.keys(files)) if (path.endsWith("managed-links.json")) delete files[path];
  return { files, assigned: await assigned(side.dir) };
}));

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
