import assert from "node:assert/strict";
import { mkdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { fetchBoth } from "./cloud-send-callers.mjs";
import { start } from "./move-manifest-rig.mjs";
import { MANIFEST, MEMORY, asker, link, put } from "./move-memory-rig.mjs";

const DAY = 86_400;
const SEED = "# Memory\n\nDurable notes this bot keeps between tasks. The first 200 lines\nload at the start of every session — keep this file short and curated.\nLonger notes belong in memory/<topic>.md files, read on demand.\n";
const NOTES = [
  "# About\n",
  "- 2026-11-02 · from chat · Likes tea, no sugar\n",
  "- 2026-11-03 · from chat · ~~Lives in Hue~~ · superseded 2026-11-09\n",
  "- 2026-11-09 · Lives in Da Nang · until 2027-01-01\n  a second line of the entry\n",
  "A hand-written line\n",
  "```\n- 2026-11-10 · inside a fence\n```\n",
].join("");
const journalRow = (index, extra = {}) => JSON.stringify({ id: `row-${index}`, at: 1_700_000_000_000 + index, botId: "ignored", path: "MEMORY.md", actor: "bot", via: "turn", kind: "edited", beforeHash: "a", afterHash: "b", before: `before ${index}`, diff: "--- a", added: 1, removed: 0, canRevert: true, ...extra });

/** A fixture whose bots hold every shape of memory Node lists, with the same modification times on both sides. */
function seed(found, ids) {
  const base = 1_800_000_000;
  const bot = (name) => `workspaces/${ids[name]}`;
  put(found, `${bot("one")}/MEMORY.md`, NOTES, base);
  put(found, `${bot("one")}/memory/topic-a.md`, "---\ntitle: A\n---\n- 2026-11-02 · a fact\n", base + 10);
  put(found, `${bot("one")}/memory/Topic-B.md`, "bee\n", base + 10);
  put(found, `${bot("one")}/memory/élan.md`, "élan\n", base + 10);
  put(found, `${bot("one")}/memory/zeta.md`, "zeta\n", base + 3 * DAY);
  put(found, `${bot("one")}/memory/blank.md`, "  \n\n", base + 5);
  put(found, `${bot("one")}/memory/notes.txt`, "not markdown", base);
  put(found, `${bot("one")}/memory/log/2026-12-01.md`, "- 09:00 · log one\n", base + 1);
  put(found, `${bot("one")}/memory/log/2026-12-02.md`, "- 09:00 · log two\n", base + 2);
  put(found, `${bot("one")}/memory/threads/t1.md`, "- 2026-11-02 · a thread's notes\n", base + 2);
  mkdirSync(join(found.sides[0].dir, bot("one"), "memory", "folder.md"), { recursive: true });
  mkdirSync(join(found.sides[1].dir, bot("one"), "memory", "folder.md"), { recursive: true });
  link(found, `${bot("one")}/memory/link.md`, "zeta.md");
  put(found, `${bot("two")}/MEMORY.md`, SEED, base);
  put(found, `${bot("three")}/MEMORY.md`, " \n\t\n", base);
  put(found, `${bot("four")}/MEMORY.md`, "kept by a bot nobody wrote to\n", base);
  put(found, `memory-journal/${ids.one}.ndjson`, [journalRow(1), "not json", journalRow(3), JSON.stringify({ id: 5, at: 1 }), journalRow(2), "", journalRow(4, { threadId: "t-1", revertUnavailableReason: "why" })].join("\n") + "\n");
  put(found, "profile-learned.json", JSON.stringify({
    learned: [
      { id: "f1", text: "Likes tea", line: "- 2026-11-01 · learned by One · Likes tea", botId: "b", botName: "One", at: 1, extra: "kept" },
      { id: "f2", text: "Likes tea.", line: "l", botId: "b", botName: "One", at: 2 },
      { id: "f3", text: "No at", line: "l", botId: "b", botName: "One" },
      { id: "f4", text: "  - Has a dog  ", line: "l", botId: "b", botName: "One", at: 3.5 },
      { id: "f5", text: "", line: "l", botId: "b", botName: "One", at: 4 },
      null,
    ],
    removed: ["gone one", 7, "gone two", "gone one"],
    forgotten: ["a passage"],
  }, null, 2));
}

for (const format of [2, 3]) {
  test(`what a move reads of memory, format ${format}`, { timeout: 1_200_000 }, async (t) => {
    const found = await start(t, format);
    const ask = asker(found);
    const ids = { starter: found.live.seeded.starter, ...found.live.ids };

    await t.test("with nothing kept, every caller is answered as Node answers", async () => {
      for (const caller of found.who) for (const path of [MEMORY, `${MEMORY}?bot=${ids.one}`, `${MEMORY}?bot=ghost`, MANIFEST]) await ask(caller, "GET", path);
    });

    seed(found, ids);

    await t.test("a bot's notes, topics and logs are listed as Node lists them, newest first", async () => {
      const seen = await ask("owner", "GET", `${MEMORY}?bot=${ids.one}`);
      assert.deepEqual(seen.body.files.slice(0, 2).map((file) => file.path), ["MEMORY.md", "memory/zeta.md"]);
      assert.ok(seen.body.files.length >= 7, `${seen.body.files.length} files`);
      assert.ok(!seen.body.files.some((file) => /blank|notes\.txt|link|folder|threads/u.test(file.path)), "a blank file, a file that is not a note, a link, a folder and a thread's notes are not listed");
      assert.ok(seen.body.journal.length >= 3 && seen.body.journal.every((row) => !("before" in row)), "a journal row has no `before`");
    });

    await t.test("a bot whose notes are only what it started with, or blank, has no files", async () => {
      for (const bot of ["two", "three", "four", "five", "starter"]) await ask("owner", "GET", `${MEMORY}?bot=${ids[bot]}`);
    });

    await t.test("what bots learned about the person is read as Node reads it", async () => {
      const seen = await ask("owner", "GET", MEMORY);
      assert.equal(seen.body.about.learned.length, 4, "a fact without its parts is left out");
      assert.deepEqual(seen.body.about.removed, ["gone one", "gone two", "gone one"]);
      assert.deepEqual(seen.body.teams, []);
    });

    await t.test("every kind of caller is answered alike, on what is kept", async () => {
      for (const caller of found.who) for (const path of [MEMORY, `${MEMORY}?bot=${ids.one}`, `${MEMORY}?bot=${ids.two}`, MANIFEST, `${MANIFEST}?bot=${ids.one}`, `${MANIFEST}?files=0&attachments=0`]) await ask(caller, "GET", path);
    });

    await t.test("the manifest carries each file's hash and pieces, the journal's ids, and what was learned and removed", async () => {
      const seen = await ask("owner", "GET", MANIFEST);
      assert.ok(seen.body.memory.length >= 7, `${seen.body.memory.length} files`);
      assert.ok(seen.body.memory.every((file) => file.lines.every((line) => /^[0-9a-f]{12}$/u.test(line))));
      assert.deepEqual(seen.body.journal.map((row) => row.bot), [ids.one]);
      assert.ok(seen.body.journal[0].ids.length >= 3);
      assert.deepEqual(seen.body.learned, ["Has a dog", "Likes tea"]);
      assert.deepEqual(seen.body.forgotten, ["gone one", "gone two"]);
    });

    await t.test("a move of some bots carries the notes of those bots", async () => {
      for (const chosen of [[ids.one], [ids.two, ids.one], [ids.starter], ["ghost"]]) {
        const tokens = [];
        for (const [index, side] of found.sides.entries()) tokens.push((await found.ask(side, index, "owner", "POST", "/api/cloud-send/scope", JSON.stringify({ v: 1, bots: chosen }))).body.scope);
        const [theirs, ours] = await Promise.all(found.sides.map((side, index) => found.ask(side, index, "owner", "GET", `${MANIFEST}?scope=${tokens[index]}`)));
        const strip = (answer) => ({ ...answer, body: { ...answer.body, space: undefined } });
        assert.deepEqual(strip(ours).body.memory, strip(theirs).body.memory, `scope of ${chosen.length}`);
        assert.deepEqual(strip(ours).body.journal, strip(theirs).body.journal, `scope of ${chosen.length}`);
      }
    });

    await t.test("a note kept through a link, a journal or learned facts that cannot be read are as Node reads them", async () => {
      rmSync(join(found.sides[0].dir, `workspaces/${ids.four}/MEMORY.md`));
      rmSync(join(found.sides[1].dir, `workspaces/${ids.four}/MEMORY.md`));
      put(found, `workspaces/${ids.five}/real.md`, "- 2026-11-02 · a note kept behind a link\n");
      link(found, `workspaces/${ids.four}/MEMORY.md`, `../${ids.five}/real.md`);
      await ask("owner", "GET", `${MEMORY}?bot=${ids.four}`);
      await ask("owner", "GET", MANIFEST);
      put(found, `memory-journal/${ids.two}.ndjson`, "{");
      put(found, "profile-learned.json", "{");
      await ask("owner", "GET", `${MEMORY}?bot=${ids.two}`);
      await ask("owner", "GET", MEMORY);
      await ask("owner", "GET", MANIFEST);
      put(found, "profile-learned.json", JSON.stringify({ learned: "x", removed: {} }));
      await ask("owner", "GET", MEMORY);
    });

    await t.test("the journal's newest 500 rows are read, newest first", async () => {
      put(found, `memory-journal/${ids.three}.ndjson`, Array.from({ length: 620 }, (_, index) => journalRow(index)).join("\n") + "\n");
      const seen = await ask("owner", "GET", `${MEMORY}?bot=${ids.three}`);
      assert.equal(seen.body.journal.length, 500);
      assert.equal(seen.body.journal[0].id, "row-619");
      const manifest = await ask("owner", "GET", MANIFEST);
      assert.equal(manifest.body.journal.find((row) => row.bot === ids.three).ids.length, 500);
    });

    await t.test("team context and team memory are Team Cloud's: Rust refuses where Node reports them", async () => {
      for (const name of ["team-memory.json", "section-contexts.json"]) {
        put(found, name, name === "team-memory.json" ? JSON.stringify({ v: 1, entries: [{ section: "", kind: "fact", name: "x", text: "y" }] }) : JSON.stringify({ v: 1, contexts: { Sales: { text: "context", updatedAt: 1 } } }));
        for (const path of [MEMORY, MANIFEST]) {
          const [theirs, ours] = await fetchBoth(found, "owner", "GET", path);
          assert.equal(theirs.status, 200, `Node reports it: ${name} ${path}`);
          assert.equal(ours.status, 501, `${name} ${path}`);
          assert.match(JSON.parse(ours.bytes.toString()).error, /not available on this server yet/u);
        }
        for (const side of found.sides) rmSync(join(side.dir, name));
      }
    });
  });
}
