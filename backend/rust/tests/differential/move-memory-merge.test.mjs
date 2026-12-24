// What a move merges into My Cloud's memory: notes, journal rows and what bots learned about the person, as pinned Node merges them.
import assert from "node:assert/strict";
import { once } from "node:events";
import { chmodSync, cpSync, existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { fetchBoth, pair, view } from "./cloud-send-callers.mjs";
import { frames } from "./chat-merge-rig.mjs";
import { MEMORY, asker, fact, listing, owner, settled, unrandom } from "./move-memory-rig.mjs";
import { start } from "./move-manifest-rig.mjs";

const row = (id, at, extra = {}) => ({ id, at, path: "MEMORY.md", kind: "edited", actor: "bot", canRevert: true, before: "old", ...extra });
const learnedFact = (id, text, extra = {}) => fact({ id, text, line: `- 2026-12-01 · learned by One · ${text}`, ...extra });
const settings = (found) => found.sides.map((side) => readFileSync(join(side.dir, "config.json"), "utf8"));
const backups = (dir) => readdirSync(dir).filter((name) => name.startsWith("config.json.bak."));

async function reopened(found, how) {
  await how();
  found.sides[0] = found.live.live.node;
  found.sides[1] = found.live.live.rust;
  for (const [i, side] of found.sides.entries()) found.admin[i] = await pair(side, found.live.owner, ["admin", "client"]);
}

for (const format of [2, 3]) {
  test(`a move's memory is merged as Node merges it, format ${format}`, { timeout: 1_200_000 }, async (t) => {
    const found = await start(t, format);
    const ids = { starter: found.live.seeded.starter, ...found.live.ids };
    const ask = asker(found, { files: true });
    const config = settings(found);
    const post = (body, label, caller = owner) => ask(caller, "POST", MEMORY, body, label);

    await t.test("notes are merged piece by piece, and the same again adds nothing", async () => {
      const files = [
        { path: "MEMORY.md", text: "# Notes\n- 2026-11-02 · from chat · Likes tea\nloose\n" },
        { path: "memory/topic.md", text: "---\ntitle: T\n---\n- 2026-11-03 · A fact\n" },
        { path: "memory/log/2026-12-01.md", text: "- 09:00 · did a thing\n" },
        { path: "memory/élan.md", text: "élan\n" },
        { path: "memory/blank.md", text: "   \n" },
        { path: "../escape.md", text: "x" }, { path: "memory/a/b.md", text: "x" }, { path: "NOTES.md", text: "x" }, { path: "", text: "x" },
      ];
      const first = await post({ v: 1, bot: ids.one, files }, "first");
      assert.equal(first.status, 200);
      assert.ok(first.body.files >= 3 && first.body.failed.length >= 4, JSON.stringify(first.body));
      assert.deepEqual((await post({ v: 1, bot: ids.one, files }, "again")).body, { v: 1, files: 0, journal: 0, about: 0, teams: 0, failed: first.body.failed });
      const more = [{ path: "MEMORY.md", text: "# Notes\n- 2026-11-09 · Likes tea.\n- 2026-11-10 · Has a dog\n  and a cat\n" }, { path: "memory/topic.md", text: "---\ntitle: Other\n---\n- 2026-11-03 · A fact\n- 2026-11-04 · More\n" }];
      assert.equal((await post({ v: 1, bot: ids.one, files: more }, "pieces")).body.files, 2);
      assert.equal((await post({ v: 1, bot: ids.one, files: more }, "pieces again")).body.files, 0);
      await post({ v: 1, bot: ids.two, files: [{ path: "MEMORY.md", text: "a\n" }] }, "another bot");
      await post({ v: 1, bot: ids.ghost ?? "ghost", files: [{ path: "MEMORY.md", text: "a\n" }] }, "a bot that is not here");
      await ask(owner, "GET", `${MEMORY}?bot=${ids.one}`);
      await ask(owner, "GET", "/api/cloud-send/manifest");
    });

    await t.test("journal rows arrive once, in time order, and cannot be reverted", async () => {
      const rows = [row("r2", 20), row("r1", 10), row("r3", 30, { at: 30.0, canRevert: false }), { id: "x" }, row("r4", 5, { extra: { deep: [1.0, 2.5, 1e3] } })];
      assert.equal((await post({ v: 1, bot: ids.two, journal: rows }, "rows")).body.journal, 4);
      assert.equal((await post({ v: 1, bot: ids.two, journal: rows }, "rows again")).body.journal, 0);
      await post({ v: 1, bot: ids.two, journal: [row("r0", 1), row("r2", 99)] }, "one new, one known");
      await ask(owner, "GET", `${MEMORY}?bot=${ids.two}`);
      await ask(owner, "GET", "/api/cloud-send/manifest");
    });

    await t.test("what bots learned is added to About me once, never after the person removed it, and the settings file is kept whole", async () => {
      const before = settings(found);
      const first = await post({ v: 1, about: { learned: [learnedFact("f1", "Likes tea"), learnedFact("f2", "Has a dog"), learnedFact("f3", "", { text: "" })], removed: ["gone"] } }, "first");
      assert.equal(first.body.about, 2);
      assert.deepEqual((await post({ v: 1, about: { learned: [learnedFact("f1", "Likes tea")], removed: [] } }, "again")).body.about, 0);
      assert.equal((await post({ v: 1, about: { learned: [learnedFact("f4", "gone")], removed: [] } }, "removed here")).body.about, 0);
      const crowd = Array.from({ length: 70 }, (_, i) => learnedFact(`c${i}`, `${i} `.padEnd(390, "y")));
      assert.deepEqual((await post({ v: 1, about: { learned: crowd, removed: [] } }, "no room")).body.failed, ["about-me"]);
      assert.notEqual(settings(found)[1], before[1]);
      assert.ok(settings(found)[1].includes("Likes tea"));
      assert.equal(settings(found)[1].endsWith("\n"), false);
      assert.ok(backups(found.sides[1].dir).length >= 1, "a dated copy was kept");
      await ask(owner, "GET", MEMORY);
      await ask(owner, "GET", "/api/cloud-send/manifest");
    });

    await t.test("what open apps are told after a change to About me is the same", async () => {
      const { result: [theirs, ours], frames: seen } = await frames(found, () => fetchBoth(found, owner, "POST", MEMORY, JSON.stringify({ v: 1, about: { learned: [learnedFact("f9", "Plays chess")], removed: [] } })), (frame) => frame.kind === "config");
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs));
      const told = (list) => list.map((frame) => ({ kind: frame.kind, profile: frame.profile }));
      assert.deepEqual(told(seen[1]), told(seen[0]), "frames: kind and profile; the rest of a settings frame differs by what each server can do, whatever the route");
      assert.ok(seen[0].find((frame) => frame.kind === "config").profile.aboutMe.includes("Plays chess"));
      assert.ok(seen[0].some((frame) => frame.kind === "config"));
    });

    await t.test("every kind of caller is answered alike, and only the owner merges", async () => {
      for (const caller of found.who) {
        for (const body of [{ v: 1 }, { v: 1, bot: ids.one, files: [{ path: "memory/c.md", text: `by ${caller}` }] }, "not json", {}]) await post(body, `caller ${caller}`, caller);
      }
    });

    await t.test("a settings file that cannot be read or is not a record is left as it is and the merge is refused", async () => {
      const dirs = found.sides.map((side) => side.dir);
      for (const [label, text] of [["not json", "{ nope"], ["an array", "[1]"], ["a string", "\"x\""]]) {
        for (const dir of dirs) writeFileSync(join(dir, "config.json"), text);
        const seen = await post({ v: 1, about: { learned: [learnedFact(`z-${label}`, `Fact ${label}`)], removed: [] } }, label);
        assert.equal(seen.status, 503, label);
        assert.deepEqual(settings(found), [text, text], `${label}: left as it is`);
        dirs.forEach((dir, i) => writeFileSync(join(dir, "config.json"), config[i]));
      }
      if (process.platform !== "win32" && process.getuid?.() !== 0) {
        for (const dir of dirs) chmodSync(join(dir, "config.json"), 0o000);
        const ours = await found.ask(found.sides[1], 1, owner, "POST", MEMORY, JSON.stringify({ v: 1, about: { learned: [learnedFact("z-perm", "Fact perm")], removed: [] } }));
        assert.ok([403, 503].includes(ours.status), `Rust answers ${ours.status}: it cannot tell the owner without the file, so it refuses`);
        for (const dir of dirs) chmodSync(join(dir, "config.json"), 0o600);
      }
    });

    await t.test("team context and team memory are Team Cloud's: Rust refuses where Node merges, and writes nothing", async () => {
      const dir = found.sides[1].dir;
      const before = settled(listing(dir));
      const ours = await found.ask(found.sides[1], 1, owner, "POST", MEMORY, JSON.stringify({ v: 1, bot: ids.one, files: [{ path: "memory/t.md", text: "t" }], teams: [{ section: "s", context: "shared", memory: [] }] }));
      assert.equal(ours.status, 501);
      assert.deepEqual(settled(listing(dir)), before);
      assert.equal(existsSync(join(dir, "team-memory.json")), false);
    });
  });
}

for (const format of [2, 3]) {
  test(`merged memory stays after a restart, a kill -9 and each opening the other's folder, format ${format}`, { skip: process.platform === "win32", timeout: 1_200_000 }, async (t) => {
    const found = await start(t, format);
    const ids = found.live.ids;
    const f = found.live;
    const post = (found, body) => fetchBoth(found, owner, "POST", MEMORY, JSON.stringify(body)).then(([theirs, ours]) => { assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs)); return view(found.sides[1], ours); });
    const body = (n) => ({ v: 1, bot: ids.one, files: [{ path: "MEMORY.md", text: `- 2026-11-0${n} · Note ${n}\n` }], journal: [row(`j${n}`, n)], about: { learned: [learnedFact(`f${n}`, `Fact ${n}`)], removed: [] } });
    const ask = asker(found, { files: true });
    const paths = () => [`${MEMORY}?bot=${ids.one}`, MEMORY, "/api/cloud-send/manifest"];
    const snap = async (i) => {
      const out = [];
      for (const path of paths()) {
        const answer = view(found.sides[i], (await fetchBoth(found, owner, "GET", path))[i]);
        if (answer.body?.space) answer.body.space = "disk";
        for (const item of answer.body?.items ?? []) if (item.parts?.about) item.parts.about = "#";
        out.push(unrandom(answer.body));
      }
      return out;
    };
    const carry = (from, to) => {
      for (const name of ["memory-journal", "profile-learned.json"]) if (existsSync(join(from.dir, name))) cpSync(join(from.dir, name), join(to.dir, name), { recursive: true });
    };
    await ask(owner, "POST", MEMORY, body(1), "first");
    const written = await snap(1);
    assert.deepEqual(written, await snap(0), "live answers after the write");
    assert.ok(written[0].files.length > 0 && written[0].journal.length > 1);

    await reopened(found, () => f.reboot());
    carry(found.sides[1], found.sides[0]);
    assert.deepEqual(await snap(1), written, "Rust after a restart");
    assert.deepEqual(await snap(0), written, "Node after a restart");
    assert.deepEqual((await post(found, body(1))).body, { v: 1, files: 0, journal: 0, about: 0, teams: 0, failed: [] }, "a repeat adds nothing");

    const [rustFolder, nodeFolder] = [found.sides[1], found.sides[0]];
    const beforeCross = [await snap(0), await snap(1)];
    await reopened(found, () => f.cross());
    carry(rustFolder, found.sides[0]);
    carry(nodeFolder, found.sides[1]);
    assert.deepEqual(await snap(1), beforeCross[0], "Rust opens the folder Node wrote");
    assert.deepEqual(await snap(0), beforeCross[1], "Node opens the folder Rust wrote");
    await post(found, body(3));
    assert.equal((await post(found, body(3))).body.files, 0);

    const many = { v: 1, bot: ids.one, files: Array.from({ length: 300 }, (_, i) => ({ path: `memory/k${i}.md`, text: `- 2026-11-02 · Fact ${i}\n` })), journal: [] };
    const count = () => readdirSync(join(found.sides[1].dir, "workspaces", ids.one, "memory")).filter((name) => /^k\d+\.md$/u.test(name)).length;
    const sending = found.ask(found.sides[1], 1, owner, "POST", MEMORY, JSON.stringify(many)).catch(() => null);
    const deadline = Date.now() + 30_000;
    while (!existsSync(join(found.sides[1].dir, "workspaces", ids.one, "memory")) || count() === 0) {
      assert.ok(Date.now() < deadline, "nothing was written");
      await new Promise((resolve) => setImmediate(resolve));
    }
    await reopened(found, async () => {
      f.live.rust.child.kill("SIGKILL");
      await once(f.live.rust.child, "exit");
      await sending;
      f.live.rust.lines.close();
      f.live.rust = await f.startRust(f.live.rust.dir);
    });
    const dir = join(found.sides[1].dir, "workspaces", ids.one, "memory");
    for (const name of readdirSync(dir)) if (/^k\d+\.md$/u.test(name)) assert.match(readFileSync(join(dir, name), "utf8"), /^- 2026-11-02 · Fact \d+\n$/u, `${name} is whole`);
    const again = await found.ask(found.sides[1], 1, owner, "POST", MEMORY, JSON.stringify(many));
    assert.equal(again.status, 200);
    assert.equal(count(), 300, "sending again finishes it");
    const twice = (await found.ask(found.sides[1], 1, owner, "POST", MEMORY, JSON.stringify(many))).body;
    assert.equal(twice.files, 0, "and a repeat adds nothing");
  });
}

test("a memory file that is there but cannot be read is not written over", { timeout: 600_000 }, async (t) => {
  const found = await start(t, 2);
  const bot = found.live.ids.one;
  const rust = found.sides[1];
  const send = (body) => found.ask(rust, 1, owner, "POST", MEMORY, JSON.stringify({ v: 1, ...body }));
  const about = (id, text) => ({ about: { learned: [learnedFact(id, text)], removed: [] } });
  const full = (n) => ({ bot, files: [{ path: "MEMORY.md", text: `- 2026-11-0${n} · Fact ${n}\n` }], journal: [row(`k${n}`, n)] });
  assert.equal((await send(full(1))).status, 200);
  assert.equal((await send(about("f1", "Likes tea"))).status, 200);
  const files = {
    note: join(rust.dir, "workspaces", bot, "MEMORY.md"),
    journal: join(rust.dir, "memory-journal", `${bot}.ndjson`),
    learned: join(rust.dir, "profile-learned.json"),
  };
  const all = () => [...Object.values(files), join(rust.dir, "config.json")].map((path) => readFileSync(path, "utf8"));
  for (const [name, body] of [["note", full(2)], ["journal", full(2)], ["learned", about("f2", "Has a dog")]]) {
    const before = all();
    chmodSync(files[name], 0o000);
    const answer = await send(body);
    chmodSync(files[name], 0o600);
    assert.ok(answer.status >= 500, `${name}: ${answer.status}`);
    assert.deepEqual(all(), before, name);
  }
  assert.equal((await send(full(2))).body.files, 1);
  assert.equal((await send(about("f2", "Has a dog"))).body.about, 1);
});
