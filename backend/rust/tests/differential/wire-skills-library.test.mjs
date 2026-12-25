import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { readFile, readdir } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";
import { fixture, request } from "./bot-move-rest-harness.mjs";
import { dirless } from "./cloud-send-callers.mjs";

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
const CLOCK = /"(importedAt|updatedAt|at|createdAt|enabledAt|disabledAt|archivedAt|renamedAt|startedAt)":("[^"]*"|\d+)/g;

/** Every file under the library and the bots' skill state of a data folder, with the moments in it replaced. */
async function onDisk(dir) {
  const out = {};
  const walk = async (rel) => {
    for (const entry of await readdir(join(dir, rel), { withFileTypes: true }).catch(() => [])) {
      const path = join(rel, entry.name);
      if (entry.isDirectory()) await walk(path);
      else if (!entry.isSymbolicLink()) out[path.replace(ARCHIVE_ID, ".<id>/")] = (await readFile(join(dir, path), "utf8")).replace(CLOCK, '"$1":"<x>"');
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
