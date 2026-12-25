import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { importUpstream, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { readFile, readdir } from "node:fs/promises";
import { fixture, request } from "./bot-move-rest-harness.mjs";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { both as rigBoth, bot as rigBot, call } from "./agents-rig.mjs";

const run = promisify(execFile);
import { SERVERS, callers, dirless, fetchBoth, view } from "./cloud-send-callers.mjs";

const json = (value) => JSON.stringify(value);

// Both servers see one home folder, where no personal skills are kept.
const HOME = mkdtempSync(join(tmpdir(), "omb-skills-home-"));
process.env.OMB_TEST_HOME = HOME;
process.once("exit", () => rmSync(HOME, { recursive: true, force: true }));

const ARRANGE = `
  const { installSkill } = await import(${json(upstreamPath("server/skills.ts"))});
  const folder = (name, description) => { const content = Buffer.from("---\\nname: " + name + "\\ndescription: " + description + "\\n---\\n# " + name + "\\nBody of " + name + "\\n"); return [{ path: "SKILL.md", content, executable: false, kind: "file", size: content.length }]; };
  for (const [name, description] of [["alpha", "Does alpha things"], ["beta", "Beta helper"], ["gamma", "Gamma, left off"]]) {
    const done = installSkill(bots.one, "Local folder", folder(name, description));
    if ("error" in done) throw new Error(done.error);
  }
  store.createTask(bots.one, "Side chat", false);
`;

/** The moment each server took an uploaded folder in. */
const timeless = (answer) => JSON.parse(JSON.stringify(answer).replace(/(\\?"importedAt\\?":\\?")[^"\\]*/g, "$1<x>"));
const UPLOAD = { files: [{ path: "SKILL.md", base64: Buffer.from("---\nname: uploaded\ndescription: From a folder\n---\n# Uploaded\n").toString("base64"), executable: false }] };

/** Pinned Node's answers are the standard; where Rust answers differently it must say so with 501. */
const refused = ({ status }) => status === 401 || status === 403;

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`skills routes, format ${format}, ${server}: every caller is answered as pinned Node answers it`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one", "two"], config, arrange: ARRANGE, rustEnv: { HOME } });
    const [node, rust] = found.sides;
    const bot = found.live.ids.one;
    const base = `/api/bots/${bot}/skills`;
    const listed = (await found.ask(node, 0, "owner", "GET", "/api/bots?messages=0")).body;
    const record = (listed.bots ?? listed).find((one) => one.id === bot);
    const [main, side] = [record.threadId, record.tasks[0].threadId];
    // Turning on links a skill into the bot's folder, which each server must do in its own folder, so both do it here.
    for (const name of ["alpha", "beta"]) {
      const [theirs, ours] = await fetchBoth(found, "owner", "PATCH", `${base}/${name}`, json({ enabled: true }));
      assert.equal(theirs.status, 200);
      assert.deepEqual(view(rust, ours), view(node, theirs), `turning on ${name}`);
    }
    const SERVED = [
      ["GET", base], ["GET", `${base}?threadId=${main}`], ["GET", `${base}?threadId=${side}`], ["GET", `${base}?threadId=nothing`],
      ["GET", `${base}/alpha`], ["GET", `${base}/gamma`], ["GET", `${base}/none`], ["GET", `${base}/Alpha`],
      ["GET", `/api/bots/nobody/skills`], ["GET", `/api/bots/nobody/skills/alpha`], ["GET", "/api/skills"], ["POST", "/api/skills", "{}"],
      ["PATCH", `${base}/gamma`, json({ enabled: true })], ["PATCH", `${base}/gamma`, json({ enabled: false })], ["PATCH", `${base}/gamma`, "{}"],
      ["PATCH", `${base}/gamma`, "["], ["PATCH", `${base}/none`, json({ enabled: true })], ["PATCH", `/api/bots/nobody/skills/alpha`, json({ enabled: true })],
      ["DELETE", `${base}/beta`], ["DELETE", `${base}/beta`], ["DELETE", `${base}/none`], ["DELETE", `/api/bots/nobody/skills/alpha`],
      ["GET", base], ["GET", `/api/bots/${found.live.ids.two}/skills`],
      ["POST", `${base}?from=folder`, json({ files: [] })], ["POST", base, "{}"],
      ["POST", `${base}/alpha/share`, "{}"], ["POST", `/api/threads/${main}/share-skill`, "{}"], ["POST", `/api/threads/${main}/share-skill`, json({ requestId: "x" })],
      ["POST", `/api/bots/${bot}/skill-template`, "{}"], ["GET", "/api/skills-library"], ["POST", "/api/skills-library", "{}"],
      ["GET", "/api/skills-library/alpha"], ["PATCH", "/api/skills-library/alpha", "{}"], ["PUT", `/api/bots/${bot}/skills-library`, "{}"],
      ["DELETE", `/api/bots/${bot}/skills-library/alpha`, undefined],
      ["PUT", base, "{}"], ["DELETE", base], ["POST", `${base}/alpha`, "{}"], ["PUT", `${base}/alpha`, "{}"],
      ["POST", `${base}?from=folder`, json({ files: [] })], ["POST", `${base}?from=folder`, json(UPLOAD)], ["POST", `${base}?from=folder`, json(UPLOAD)],
      ["POST", `${base}/alpha/all-bots`, "{}"], ["DELETE", `${base}/alpha/all-bots`],
      ["GET", base],
    ];
    // The first two are in the Skills routes' own mount, so they say 501; the rest are routes this server does not serve at all.
    const UNPORTED = [
      ["POST", base, json({ source: "owner/repo" })],
      ["GET", "/api/workspace-skills"], ["POST", "/api/workspace-skills/create", "{}"],
    ];
    let compared = 0;
    let refusals = 0;
    for (const caller of found.who) {
      for (const [method, path, body] of SERVED) {
        const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
        assert.deepEqual(timeless(view(rust, ours)), timeless(view(node, theirs)), `${caller} ${method} ${path}`);
        compared++;
        if (refused(theirs)) refusals++;
      }
      for (const [method, path, body] of UNPORTED) {
        const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
        // A refusal Node gives this caller is Rust's too; past the gate Rust may refuse whole with 501 instead of Node's own answer.
        const gateRefusal = refused(theirs) && JSON.stringify(view(rust, ours)) === JSON.stringify(view(node, theirs));
        if (gateRefusal) refusals++;
        else if (ours.status === 501) assert.match(JSON.parse(ours.bytes.toString()).error, /not ported to the Rust backend/, `${caller} ${method} ${path}`);
        else if (path === base) assert.deepEqual(view(rust, ours), view(node, theirs), `${caller} ${method} ${path} ${body}`);
        else assert.ok(ours.status >= 400, `${caller} ${method} ${path}: a route nothing serves is never answered as served`);
        compared++;
      }
    }
    assert.ok(compared > 250 && refusals > 40, `${compared} compared, ${refusals} refused`);
  });
}

/** Every file of a bot's skill state, read from a data folder, with the moments in it replaced. */
async function onDisk(dir, bot) {
  const out = {};
  const walk = async (rel) => {
    for (const entry of await readdir(join(dir, rel), { withFileTypes: true }).catch(() => [])) {
      const path = join(rel, entry.name);
      if (entry.isDirectory()) await walk(path);
      else out[path] = (await readFile(join(dir, path), "utf8")).replace(/"(importedAt|updatedAt|at|createdAt|enabledAt|disabledAt)":("[^"]*"|\d+)/g, '"$1":"<x>"');
    }
  };
  await walk(join("skill-state", bot));
  return out;
}

for (const format of [2, 3]) {
  test(`skills writes, format ${format}: the same files, each server opens the other's folder, frozen, restarted and deleted`, { timeout: 900_000 }, async (t) => {
    const live = await fixture(t, format, { names: ["one", "two"], arrange: ARRANGE, rustEnv: { HOME } });
    const [one, two] = [live.ids.one, live.ids.two];
    const ask = (side, method, path, body) => request(side.url, path, {
      method, headers: { "content-type": "application/json", ...live.ownerHeaders(side.url) }, ...(body === undefined ? {} : { body: json(body) }),
    });
    const same = (side, answer) => JSON.parse(JSON.stringify(dirless(side, answer)).replace(/"(importedAt|updatedAt)":"[^"]*"/g, '"$1":"<x>"'));
    const both = async (method, path, body) => {
      const [theirs, ours] = await Promise.all([live.live.node, live.live.rust].map((side) => ask(side, method, path, body)));
      assert.deepEqual(same(live.live.rust, ours), same(live.live.node, theirs), `${method} ${path}`);
      return theirs;
    };
    const dirs = () => [live.live.node.dir, live.live.rust.dir];
    // The fixture starts Node on a copy of the folder, which leaves the links it copied pointing into the folder Rust runs on, so
    // after the first restart the list of links each server keeps is the one thing that cannot agree.
    let copied = false;
    const states = async (bot) => {
      const [theirs, ours] = await Promise.all(dirs().map((dir) => onDisk(dir, bot)));
      if (copied) for (const files of [theirs, ours]) for (const path of Object.keys(files)) if (path.endsWith("managed-links.json")) delete files[path];
      assert.deepEqual(ours, theirs, "the same files");
      return theirs;
    };
    const base = `/api/bots/${one}/skills`;
    await both("PATCH", `${base}/alpha`, { enabled: true });
    await both("PATCH", `${base}/beta`, { enabled: true });
    await both("PATCH", `${base}/gamma`, { enabled: true });
    await both("PATCH", `${base}/alpha`, { enabled: false });
    await states(one);
    const listing = async (side) => same(side, await ask(side, "GET", base));
    await live.reboot();
    copied = true;
    assert.deepEqual(await listing(live.live.rust), await listing(live.live.node), "after a restart");
    await both("PATCH", `${base}/alpha`, { enabled: true });
    await states(one);
    await live.cross();
    assert.deepEqual(await listing(live.live.rust), await listing(live.live.node), "each opens the folder the other wrote");
    const frozen = await states(one);
    assert.equal((await both("POST", "/api/move/freeze", { cloud: "https://omb-t-1.fly.dev" })).status, 200);
    for (const [method, path, body] of [["PATCH", `${base}/alpha`, { enabled: false }], ["DELETE", `${base}/beta`]]) {
      assert.equal((await both(method, path, body)).status, 409, `${method} ${path}`);
    }
    assert.deepEqual(await states(one), frozen, "a frozen server writes nothing");
    await both("DELETE", "/api/move/freeze", {});
    await both("DELETE", `${base}/beta`);
    assert.deepEqual(Object.keys(await states(one)).filter((path) => path.includes("beta")), []);
    assert.equal((await both("DELETE", `/api/bots/${one}`)).status, 200);
    for (const dir of dirs()) assert.deepEqual(await onDisk(dir, one), {}, "the deleted bot's skills are gone");
    assert.deepEqual(await states(two), {});
  });
}

const SKILL_MD = "---\nname: weekly-report\ndescription: Writes the weekly report\n---\n# Weekly report\nUse the template.\n";
const TIMES = new Set(["at", "createdAt", "updatedAt", "importedAt"]);
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
/** Moments replaced, and each generated id by the order it first appears in, so two servers compare. */
const normalized = () => {
  const seen = new Map();
  const walk = (value) => {
    if (Array.isArray(value)) return value.map(walk);
    if (value && typeof value === "object") {
      return Object.fromEntries(Object.entries(value).map(([key, inner]) => [key, TIMES.has(key) && typeof inner === "number" ? "<ms>" : walk(inner)]));
    }
    return typeof value === "string"
      ? value.replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, "<time>").replace(UUID, (id) => (seen.has(id) ? seen : seen.set(id, `<id${seen.size}>`)).get(id))
      : value;
  };
  return walk;
};

const LANGUAGES = [
  ["", {}],
  [" in German", { config: { language: "de" } }],
  [" in Japanese, whose pack lacks some lines", { config: { language: "ja" } }],
  [" in Dutch, which the server has no pack for", { config: { language: "nl" } }],
  [" in the one language the apps heard", { files: { "person-languages.json": JSON.stringify({ version: 1, people: { "this-computer": { language: "pt-br", at: 1 } } }) } }],
];
let englishCards;
for (const [label, language] of LANGUAGES) test(`skills_list and skill_manage${label}: the same answers, cards and person's answer as pinned Node`, { timeout: 600_000 }, async (t) => {
  const { node, rust } = await rigBoth(t, { bots: [rigBot("asker")], ...language }, async (rigged) => {
    const { bot, thread } = rigged.ids.asker;
    const walk = normalized();
    const out = { steps: [] };
    const step = async (label, value) => out.steps.push([label, walk(await value)]);
    const messages = async () => (await call(rigged.server, "GET", `/api/threads/${thread}/messages?limit=50`)).body;
    // A skill the person put there, which the bot may not switch on its own.
    await run(process.execPath, ["--input-type=module", "--eval", `
      const { installSkill } = await import(${json(upstreamPath("server/skills.ts"))});
      const content = Buffer.from("---\\nname: alpha\\ndescription: Does alpha things\\n---\\n# alpha\\nBody\\n");
      const done = installSkill(${json(bot)}, "Local folder", [{ path: "SKILL.md", content, executable: false, kind: "file", size: content.length }]);
      if ("error" in done) throw new Error(done.error);
    `], { env: { HOME: rigged.dir, OMB_DATA_DIR: rigged.dir, PATH: process.env.PATH }, timeout: 30_000 });
    await step("list", rigged.tools("skills_list"));
    await step("list searched", rigged.tools("skills_list", { query: "report" }));
    await step("create", rigged.tools("skill_manage", { action: "create", skill_md: SKILL_MD, gist: "weekly report", source: "conversation" }));
    await step("list after create", rigged.tools("skills_list"));
    await step("disable", rigged.tools("skill_manage", { action: "disable", skill_name: "weekly-report" }));
    await step("enable alpha", rigged.tools("skill_manage", { action: "enable", skill_name: "alpha" }));
    await step("delete alpha", rigged.tools("skill_manage", { action: "delete", skill_name: "alpha" }));
    await step("disable of nothing", rigged.tools("skill_manage", { action: "disable", skill_name: "nothing-here" }));
    await step("bad action", rigged.tools("skill_manage", { action: "explode" }));
    await step("batch", rigged.tools("skill_manage", { action: "batch", skills: [{ action: "create", skill_md: SKILL_MD, source: "conversation" }, { action: "create", skill_md: SKILL_MD.replace("weekly-report", "daily-note"), source: "conversation" }] }));
    await step("cards", messages());
    const cards = (await messages()).messages.filter((message) => message.card?.skillRequest);
    out.switches = cards.filter((message) => ["enable", "disable", "delete"].includes(message.card.skillRequest.action)).length;
    for (const message of cards) {
      const answer = (behavior, reviewedSha256) => call(rigged.server, "POST", `/api/bots/${bot}/respond`, { requestId: message.card.requestId, behavior, reviewedSha256 }).then(({ status, body }) => ({ status, body }));
      const switched = ["enable", "disable", "delete"].includes(message.card.skillRequest.action);
      const sha = message.card.skillRequest.sha256;
      const answers = [await answer("allow", sha), await answer("deny"), await answer("allow", "0".repeat(64))];
      if (switched) await step(`answer ${message.card.skillRequest.action}`, answers);
      else await step(`answer ${message.card.skillRequest.action} receipt`, answers);
    }
    await step("after answer", messages());
    await step("page", call(rigged.server, "GET", `/api/bots/${bot}/skills`).then(({ status, body }) => ({ status, body })));
    const undo = (body) => call(rigged.server, "POST", `/api/threads/${thread}/undo`, body).then(({ status, body }) => ({ status, body }));
    const receipts = async () => (await messages()).messages.filter((message) => message.card?.skillRequest?.stagedId);
    await step("undo without a request", undo(undefined));
    await step("undo of nothing", undo({ requestId: "nothing" }));
    await step("update", rigged.tools("skill_manage", { action: "update", skill_name: "weekly-report", skill_md: SKILL_MD.replace("template", "new template"), gist: "newer" }));
    await step("patch", rigged.tools("skill_manage", { action: "patch", skill_name: "weekly-report", old_string: "new template", new_string: "patched template" }));
    await step("patch of nothing", rigged.tools("skill_manage", { action: "patch", skill_name: "weekly-report", old_string: "absent text", new_string: "x" }));
    const written = await receipts();
    await step("receipts", { count: written.length, actions: written.map((message) => message.card.skillRequest.action) });
    const [newest, older] = [written.at(-1), written.at(-2)];
    await step("undo of an older change", undo({ requestId: older.card.requestId }));
    await step("undo of the newest", undo({ requestId: newest.card.requestId }));
    await step("undo again", undo({ requestId: newest.card.requestId }));
    for (const message of written.slice(0, -2)) await step(`undo ${message.card.skillRequest.action}`, undo({ requestId: message.card.requestId }));
    await step("after undo", Promise.all([messages(), call(rigged.server, "GET", `/api/bots/${bot}/skills`).then(({ status, body }) => ({ status, body }))]));
    return out;
  });
  assert.ok(node.switches >= 3, "three switch cards were answered");
  const cardsSaid = JSON.stringify(node.steps.find(([name]) => name === "cards"));
  englishCards ??= cardsSaid;
  if (["de", "ja", "pt-br"].includes(language.config?.language) || language.files) assert.notEqual(cardsSaid, englishCards, "the cards are in the language");
  else assert.equal(cardsSaid, englishCards);
  const said = (label) => node.steps.find(([name]) => name === label)[1];
  assert.equal(said("undo of the newest").status, 200);
  assert.equal(said("undo of an older change").status, 409);
  assert.equal(said("undo again").body.alreadyUndone, true);
  for (const [index, [label, value]] of node.steps.entries()) assert.deepEqual(rust.steps[index], [label, value], label);
});

test("skill switches cut off by kill -9 leave whole files, and both servers open the folder", { timeout: 300_000 }, async (t) => {
  const live = await fixture(t, 3, { names: ["one"], arrange: ARRANGE, rustEnv: { HOME } });
  const bot = live.ids.one;
  const rust = live.live.rust;
  const headers = { "content-type": "application/json", ...live.ownerHeaders(rust.url) };
  let answered = 0;
  const sent = Array.from({ length: 80 }, (_, index) => fetch(`${rust.url}/api/bots/${bot}/skills/${["alpha", "beta", "gamma"][index % 3]}`, {
    method: "PATCH", headers, body: json({ enabled: index % 2 === 0 }),
  }).then(() => { answered++; }, () => {}));
  const { waitFor } = await import("../../../../companion/test/e2e/wait.ts");
  await waitFor(() => answered >= 5, 20_000);
  rust.child.kill("SIGKILL");
  await Promise.all(sent);
  const stateDir = join(rust.dir, "skill-state", bot);
  const names = (await readdir(stateDir, { recursive: true, withFileTypes: true })).filter((entry) => entry.isFile() && entry.name.endsWith(".json"));
  assert.ok(names.length > 0);
  for (const entry of names) JSON.parse(await readFile(join(entry.parentPath, entry.name), "utf8"));
  const state = (body) => body.skills.map((skill) => [skill.name, skill.enabled]).sort();
  const asked = async (side) => state((await request(side.url, `/api/bots/${bot}/skills`, { headers: live.ownerHeaders(side.url) })).body);
  await live.cross();
  const theirs = await asked(live.live.node);
  const again = await live.startRust(rust.dir);
  try {
    assert.deepEqual(await asked(again), theirs, "both servers read the killed folder the same way");
    assert.equal(theirs.length, 3);
  } finally {
    again.child.kill("SIGTERM");
    await new Promise((resolve) => again.child.once("exit", resolve));
  }
});

for (const format of [2, 3]) {
  test(`workspace backup, format ${format}: the switched skills' state is in it, as on pinned Node`, { timeout: 900_000 }, async (t) => {
    const { stageWorkspaceBackup } = await importUpstream("server/workspace-backup.ts");
    const found = await callers(t, format, { names: ["one"], config: () => ({}), arrange: ARRANGE, rustEnv: { HOME } });
    const bot = found.live.ids.one;
    const PASSWORD = "correct horse battery";
    for (const [name, enabled] of [["alpha", true], ["beta", true], ["alpha", false]]) {
      await Promise.all(found.sides.map((side, i) => found.ask(side, i, "owner", "PATCH", `/api/bots/${bot}/skills/${name}`, json({ enabled }))));
    }
    const tree = async (side, i) => {
      const made = await found.ask(side, i, "owner", "POST", "/api/workspace-backup/export", json({ password: PASSWORD, clientState: {} }));
      assert.equal(made.status, 200, JSON.stringify(made.body));
      const file = await fetch(side.url + `/api/workspace-backup/download/${made.body.id}`, { headers: found.headers("owner", i) });
      const holder = mkdtempSync(join(tmpdir(), "omb-backup-skills-"));
      t.after(() => rmSync(holder, { recursive: true, force: true }));
      const archive = join(holder, "in.ombbackup");
      writeFileSync(archive, Buffer.from(await file.arrayBuffer()));
      const staged = await stageWorkspaceBackup(holder, archive, { password: PASSWORD, currentAppVersion: "9.9.9" });
      const files = await onDisk(join(holder, ".backups", staged.id, "staged", "data"), bot);
      for (const path of Object.keys(files)) if (path.endsWith("managed-links.json")) delete files[path];
      return files;
    };
    const [theirs, ours] = await Promise.all(found.sides.map((side, i) => tree(side, i)));
    assert.deepEqual(ours, theirs);
    assert.ok(Object.keys(theirs).some((path) => path.endsWith("skills.json") && theirs[path].includes("beta")), Object.keys(theirs).join());
  });
}
