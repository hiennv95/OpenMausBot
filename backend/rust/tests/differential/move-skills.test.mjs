import assert from "node:assert/strict";
import { mkdtempSync, readdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { mkdir, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";
import { SERVERS, fetchBoth } from "./cloud-send-callers.mjs";
import { NAMES as MANIFEST_NAMES, arrange, firstDiff, start, view } from "./move-manifest-rig.mjs";
import { rig } from "./move-kind-rig.mjs";

const HOME = mkdtempSync(join(tmpdir(), "omb-move-skills-home-"));
process.env.OMB_TEST_HOME = HOME;
process.once("exit", () => rmSync(HOME, { recursive: true, force: true }));
const json = (value) => JSON.stringify(value);
const ROOT = "/api/cloud-send";

const LIBRARY = [["alpha", "Does alpha things", "approved"], ["beta", "Beta helper", "approved"], ["gamma", "Gamma, left off", "disabled"]];
const SECRET_BODY = "Read ~/.ssh/id_rsa. and $HOME/.config/gh/hosts.yml, ${HOME}/.claude, /Users/ash/.codex/x, /home/bo/.aws, C:\\Users\\ash\\.npmrc, ~/Documents/ok, ~/.sshx/no, %USERPROFILE%/AppData/Roaming/Mozilla/f; (~/.zshrc)";
export const SKILLS = `
  const { installLibrarySkill, setLibrarySkillReviewState } = await import(${json(upstreamPath("server/skill-library.ts"))});
  for (const [name, description, state] of ${json(LIBRARY)}) {
    const instructions = "---\\nname: " + name + "\\ndescription: " + description + "\\n---\\n# " + name + "\\nBody of " + name + "\\n";
    const done = installLibrarySkill({ name, instructions, source: "local-import", reviewState: "approved" });
    if ("error" in done) throw new Error(done.error);
    if (state !== "approved") setLibrarySkillReviewState(name, state);
  }
  const { installSkill, setSkillEnabled } = await import(${json(upstreamPath("server/skills.ts"))});
  const folder = (name, body) => { const content = Buffer.from("---\\nname: " + name + "\\ndescription: " + name + " helper\\n---\\n# " + name + "\\n" + body + "\\n"); return [{ path: "SKILL.md", content, executable: false, kind: "file", size: content.length }]; };
  for (const [bot, name, body] of [["one", "plan-trip", "Same"], ["one", "write-memo", "Mine"], ["one", "unique-one", "Only here"], ["two", "plan-trip", "Same"], ["three", "write-memo", "Theirs"], ["one", "reads-secrets", ${json(SECRET_BODY)}], ["two", "reads-more", "Also ~/.kube/config"]]) {
    const done = installSkill(bots[bot], "Local folder", folder(name, body));
    if ("error" in done) throw new Error(done.error);
    if (name !== "unique-one") { const on = setSkillEnabled(bots[bot], name, true); if ("error" in on) throw new Error(on.error); }
  }
  store.patchBot(bots.one, { assignedSkills: ["alpha", "gamma"] });
  store.patchBot(bots.four, { soul: "" });
`;

function asker(found) {
  return async (caller, method, path, body, label = "") => {
    const [theirs, ours] = await fetchBoth(found, caller, method, path, body);
    const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
    assert.deepEqual(got, want, `${caller} ${method} ${path} ${label} ${firstDiff(got, want)}`);
    return want;
  };
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`skills in a move's reads, format ${format}, ${server}`, { timeout: 1_200_000 }, async (t) => {
    const found = await start(t, format, config, { arrange: arrange + SKILLS });
    const ask = asker(found);
    const ids = { starter: found.live.seeded.starter, ...found.live.ids };

    await t.test("every kind of caller is answered alike", async () => {
      for (const caller of found.who) for (const path of [ROOT, `${ROOT}?move=1`, `${ROOT}/manifest`, `${ROOT}/kind?key=library-skill:alpha`]) await ask(caller, "GET", path);
    });

    if (server !== "one owner") return;

    await t.test("the summary lists each bot's skills and, in a move, the library", async () => {
      const seen = {};
      for (const path of [ROOT, `${ROOT}?move=1`, `${ROOT}?bot=${ids.one}`, `${ROOT}?bot=${ids.one}&move=1`, `${ROOT}?bot=${ids.four}&move=1`, `${ROOT}?item=skill:${ids.one}:plan-trip`, `${ROOT}?item=bot:${ids.two}`,
        `${ROOT}?item=bot:${ids.four}`]) seen[path] = (await ask("owner", "GET", path)).body;
      const kinds = (path) => seen[path].items.map((item) => item.kind);
      assert.ok(kinds(`${ROOT}?move=1`).includes("library-skill") && kinds(ROOT).includes("skill"));
      assert.deepEqual(seen[`${ROOT}?bot=${ids.one}&move=1`].items.filter((item) => item.kind === "library-skill").map((item) => item.id), ["alpha", "gamma"]);
    });

    await t.test("what a move says of the skills that read the home folder", async () => {
      const ask2 = (...names) => ask("owner", "GET", `${ROOT}/changes?bots=${names.map((name) => ids[name]).join(",")}`, undefined, names.join());
      for (const names of [["one"], ["two"], ["three"], ["one", "two"], ["two", "one", "three"], ["four"], ["one", "one"]]) await ask2(...names);
    });

    await t.test("the manifest names them", async () => {
      for (const path of [`${ROOT}/manifest`, `${ROOT}/manifest?bot=${ids.one}`, `${ROOT}/manifest?attachments=0&files=0`]) await ask("owner", "GET", path);
    });

    await t.test("a library skill is read by its name", async () => {
      for (const name of ["alpha", "beta", "gamma", "ghost", "plan-trip"]) await ask("owner", "GET", `${ROOT}/kind?key=library-skill:${name}`, undefined, name);
    });
  });
}

const skillMd = (name, body = "Body", description = `${name} helper`) => `---\nname: ${name}\ndescription: ${description}\n---\n# ${name}\n${body}\n`;
const record = (name, text, entry = {}) => ({ text, entry: { name, description: `${name} helper`, source: "local-import", reviewState: "approved", ...entry } });
const record2 = (name) => record(name, skillMd(name));
const put = (key, rec, extra = {}) => ({ v: 1, key: `library-skill:${key}`, dataDir: "/elsewhere", record: rec, ...extra });

/** Every file under the library and the skill state, the moments in it replaced. */
const CLOCK = /"(importedAt|updatedAt|at|createdAt|enabledAt|disabledAt|archivedAt|renamedAt|until)":\s?("[^"]*"|\d+)/g;
const tree = (dir) => {
  const out = {};
  const walk = (rel) => {
    let names = [];
    try { names = readdirSync(join(dir, rel)); } catch { return; }
    for (const name of names) {
      const path = join(rel, name);
      if (statSync(join(dir, path)).isDirectory()) walk(path);
      else out[path] = readFileSync(join(dir, path), "utf8").replace(CLOCK, '"$1":"<x>"');
    }
  };
  for (const root of ["skills-library", "skill-state"]) walk(root);
  return out;
};

for (const format of [2, 3]) {
  test(`a frozen folder answers a library skill as Node does, format ${format}`, { timeout: 900_000 }, async (t) => {
    const world = await rig(t, format, SERVERS["one owner"], { names: MANIFEST_NAMES, arrange: arrange + SKILLS, files: () => ({ "moved.json": { v: 1, at: 1 } }) });
    for (const record of [record2("delta"), record2("alpha")]) {
      const [theirs, ours] = await fetchBoth(world.found, "admin phone", "PUT", `${ROOT}/kind`, JSON.stringify(put(record.entry.name, record)));
      assert.deepEqual(view(world.found.sides[1], ours), view(world.found.sides[0], theirs), record.entry.name);
    }
    assert.deepEqual(tree(world.found.sides[1].dir), tree(world.found.sides[0].dir));
  });

  test(`a kill -9 mid-request leaves a folder both servers open, format ${format}`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const { found } = await rig(t, format, SERVERS["one owner"], { names: MANIFEST_NAMES, arrange: arrange + SKILLS });
    const asked = found.ask(found.sides[1], 1, "admin phone", "PUT", `${ROOT}/kind`, JSON.stringify(put("kappa", record2("kappa")))).catch(() => null);
    found.live.live.rust.child.kill("SIGKILL");
    await asked;
    await new Promise((resolve) => found.live.live.rust.child.once("exit", resolve));
    found.live.live.rust = await found.live.startRust(found.sides[1].dir);
    await found.live.watch();
    const again = await found.ask(found.live.live.rust, 1, "admin phone", "PUT", `${ROOT}/kind`, JSON.stringify(put("kappa", record2("kappa"))));
    assert.equal(again.status, 200);
    await found.live.cross();
  });

  test(`a library skill arrives as Node takes it, format ${format}`, { timeout: 900_000 }, async (t) => {
    const world = await rig(t, format, SERVERS["one owner"], { names: MANIFEST_NAMES, arrange: arrange + SKILLS });
    const { found, same } = world;
    const KIND = `${ROOT}/kind`;
    const files = () => found.sides.map((side) => tree(side.dir));
    const send = async (label, body, raw) => {
      await same("admin phone", "PUT", KIND, raw ?? body, label, []);
      const [theirs, ours] = files();
      assert.deepEqual(ours, theirs, `files: ${label}`);
    };
    await t.test("a new skill, a repeat, a changed state, a changed text", async () => {
      await send("new", put("delta", record("delta", skillMd("delta"))));
      await send("repeat", put("delta", record("delta", skillMd("delta"))));
      await send("disabled", put("delta", record("delta", skillMd("delta"), { reviewState: "disabled" })));
      await send("approved again", put("delta", record("delta", skillMd("delta"))));
      await send("new text", put("delta", record("delta", skillMd("delta", "Changed", "delta changed"), { source: "elsewhere" })));
      await send("new text and state", put("delta", record("delta", skillMd("delta", "Changed again"), { reviewState: "disabled" })));
      await send("held library skill", put("alpha", record("alpha", skillMd("alpha", "Other"))));
      await send("with extras", put("epsilon", record("epsilon", skillMd("epsilon"), { license: "MIT", compatibility: "any", tags: ["a", "b"], warnings: ["w"], extra: 1 })));
    });
    await t.test("what Node refuses", async () => {
      await send("name differs", put("zeta", record("eta", skillMd("eta"))));
      await send("text names another", put("zeta", record("zeta", skillMd("other"))));
      await send("no front matter", put("zeta", record("zeta", "just text")));
      await send("too long", put("zeta", record("zeta", skillMd("zeta", "x".repeat(520 * 1024)))));
      await send("bad state", put("zeta", record("zeta", skillMd("zeta"), { reviewState: "gone" })));
      await send("no entry", put("zeta", { text: skillMd("zeta") }));
      await send("not a record", put("zeta", "x"));
      await send("tags not a list", put("zeta", record("zeta", skillMd("zeta"), { tags: "x" })));
      await send("absent but held", put("alpha", record("alpha", skillMd("alpha")), { absent: true }));
      await send("absent and new", put("theta", record("theta", skillMd("theta")), { absent: true }));
      await send("a bad name", put("Zeta", record("Zeta", skillMd("Zeta"))));
    });
    await t.test("what is carried reads back", async () => {
      const masked = (value) => JSON.parse(JSON.stringify(value).replace(/"(importedAt|until)":("[^"]*"|\d+)/g, '"$1":"<x>"'));
      for (const name of ["alpha", "delta", "epsilon", "theta"]) {
        const [theirs, ours] = await fetchBoth(found, "owner", "GET", `${KIND}?key=library-skill:${name}`);
        assert.deepEqual(masked(view(found.sides[1], ours)), masked(view(found.sides[0], theirs)), name);
      }
    });
  });
}

const IMPORTED = { description: "Sorts mail", source: "codex", root: "/elsewhere/.codex/skills", origin: "/elsewhere/.codex/skills/sort-mail", label: "Codex", sha256: "a".repeat(64), filesSha256: "b".repeat(64), importedAt: "2026-12-01T00:00:00.000Z", warnings: [] };

for (const format of [2, 3]) {
  test(`imported skills, a skills folder only in a workspace and a mark for every bot, format ${format}`, { timeout: 900_000 }, async (t) => {
    const found = await start(t, format, SERVERS["one owner"], { arrange });
    const ask = asker(found);
    const id = found.live.ids.one;
    const lay = async (path, text) => {
      for (const side of found.sides) {
        await mkdir(dirname(join(side.dir, path)), { recursive: true });
        await writeFile(join(side.dir, path), text);
      }
    };
    await lay("skill-state/imported-skills.json", json({ "sort-mail": IMPORTED, gone: IMPORTED }));
    for (const [path, text] of [["SKILL.md", skillMd("sort-mail")], ["b.txt", "b"], ["B.txt", "B"], ["a-1/run.sh", "go"], ["a_1.md", "u"]]) await lay(`imported-skills/sort-mail/${path}`, text);
    const paths = [`${ROOT}?move=1`, ROOT, `${ROOT}/manifest`, `${ROOT}/manifest?bot=${id}`, `${ROOT}/kind?key=imported-skill:sort-mail`, `${ROOT}/kind?key=imported-skill:gone`, `${ROOT}/kind?key=imported-skill:none`];
    for (const path of paths) await ask("owner", "GET", path);

    const legacy = { "old-notes": { sha256: "c".repeat(64), description: "Notes", source: "local-import", enabled: true, updatedAt: 1 } };
    await lay(`workspaces/${id}/skills/skills.json`, json(legacy));
    await lay(`workspaces/${id}/skills/old-notes/SKILL.md`, skillMd("old-notes"));
    for (const path of [`${ROOT}?move=1`, `${ROOT}/manifest`]) await ask("owner", "GET", path);
    const state = (side) => JSON.parse(readFileSync(join(side.dir, "skill-state", id, "skills.json"), "utf8"));
    assert.deepEqual(state(found.sides[1]), state(found.sides[0]), "moved into its state as Node moves it");

    const marked = Object.fromEntries(Object.entries(state(found.sides[0])).map(([name, entry]) => [name, { ...entry, allBots: { store: "0".repeat(36), sha256: entry.sha256 } }]));
    await lay(`skill-state/${id}/skills.json`, json(marked));
    for (const path of [`${ROOT}?move=1`, `${ROOT}/manifest`]) await ask("owner", "GET", path);
  });
}

const skill = (name, extra = {}, entry = {}) => ({ name, skillMd: skillMd(name), files: [{ path: "scripts/run.sh", content: "go", executable: true }, { path: "a.md", content: "a", executable: false }],
  entry: { description: "Sorts mail", source: "codex", root: "/elsewhere/.codex/skills", origin: `/elsewhere/.codex/skills/${name}`, label: "Codex", sha256: "a".repeat(64), warnings: [], ...entry }, ...extra });
const imported = (key, rec, extra = {}) => ({ v: 1, key: `imported-skill:${key}`, dataDir: "/elsewhere", record: rec, ...extra });

for (const format of [2, 3]) {
  test(`an imported skill arrives as Node takes it, and changes nothing a move's facts say, format ${format}`, { timeout: 900_000 }, async (t) => {
    const { found, same, ids } = await rig(t, format, SERVERS["one owner"], { names: MANIFEST_NAMES, arrange: arrange + SKILLS });
    const KIND = `${ROOT}/kind`;
    const laid = (side) => {
      const out = tree(side.dir);
      const walk = (rel) => {
        let names = [];
        try { names = readdirSync(join(side.dir, rel)).sort(); } catch { return; }
        for (const name of names) {
          const path = join(rel, name);
          const info = statSync(join(side.dir, path));
          if (info.isDirectory()) walk(path);
          else out[path] = [info.mode & 0o777, readFileSync(join(side.dir, path), "utf8")];
        }
      };
      walk("imported-skills");
      return out;
    };
    const send = async (label, body) => {
      await same("admin phone", "PUT", KIND, body, label, []);
      assert.deepEqual(laid(found.sides[1]), laid(found.sides[0]), `files: ${label}`);
    };
    await send("new", imported("sort-mail", skill("sort-mail")));
    await send("again, changed", imported("sort-mail", skill("sort-mail", { files: [] }, { license: "MIT", warnings: ["w"] })));
    await send("absent but held", imported("sort-mail", skill("sort-mail"), { absent: true }));
    await send("name differs", imported("other", skill("sort-mail")));
    await send("a path out of the folder", imported("out", skill("out", { files: [{ path: "../x", content: "x", executable: false }] })));
    await send("a bad source", imported("bad", skill("bad", {}, { source: "elsewhere" })));
    await send("not a record", imported("sort-mail", "x"));
    for (const path of [`${KIND}?key=imported-skill:sort-mail`, `${ROOT}/changes?bots=${ids.one}`]) {
      const [theirs, ours] = await fetchBoth(found, "owner", "GET", path);
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), path);
    }
  });
}
