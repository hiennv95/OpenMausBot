import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { SERVERS, callers, fetchBoth, view } from "./cloud-send-callers.mjs";

const MEMORY = "/api/cloud-send/memory";
const owner = "admin phone";
const NAMES = ["one", "two"];
const fact = (extra = {}) => ({ id: "fact-1", text: "likes tea", line: "- likes tea", botId: "bot-1", botName: "One", at: 5, ...extra });

/** The files of a data folder, by name: what a refused merge must leave as it was. */
function listing(dir) {
  const out = {};
  const walk = (path, prefix) => {
    for (const entry of readdirSync(path, { withFileTypes: true })) {
      const name = `${prefix}${entry.name}`;
      if (["messages.db", "registry.db"].some((db) => name.startsWith(db)) || name.startsWith("tmp")) continue;
      if (entry.isDirectory()) walk(join(path, entry.name), `${name}/`);
      else if (/^(MEMORY\.md|memory|team-memory|profile-learned|section-contexts)/u.test(entry.name) || name.includes("memory-journal")) out[name] = readFileSync(join(path, entry.name), "utf8");
    }
  };
  walk(dir, "");
  return out;
}

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`a move's memory, when none is kept, format ${format}, ${server}`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: NAMES, config });
    const ids = found.live.ids;
    const ask = async (caller, method, path, body, label = "") => {
      const raw = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
      const [theirs, ours] = await fetchBoth(found, caller, method, path, raw);
      const [want, got] = [view(found.sides[0], theirs), view(found.sides[1], ours)];
      assert.deepEqual(got, want, `${caller} ${method} ${path} ${raw?.slice(0, 100) ?? ""} ${label}`);
      assert.deepEqual(listing(found.sides[1].dir), listing(found.sides[0].dir), `memory files after ${method} ${path} ${label}`);
      return want;
    };

    await t.test("every kind of caller is answered alike, on every method", async () => {
      for (const caller of found.who) {
        for (const path of [MEMORY, `${MEMORY}?bot=${ids.one}`, `${MEMORY}?bot=ghost`, `${MEMORY}?bot=`]) await ask(caller, "GET", path);
        for (const body of [{ v: 1 }, {}, "not json"]) await ask(caller, "POST", MEMORY, body);
        for (const method of ["PUT", "PATCH", "DELETE"]) await ask(caller, method, MEMORY, "{}");
      }
    });

    if (server !== "one owner") return;

    await t.test("a read says nothing is kept, and a bot is named by an id that is its own", async () => {
      assert.deepEqual((await ask(owner, "GET", MEMORY)).body, { v: 1, about: { learned: [], removed: [] }, teams: [] });
      assert.deepEqual((await ask(owner, "GET", `${MEMORY}?bot=${ids.two}`)).body, { v: 1, files: [], journal: [] });
      for (const bot of ["ghost", "", "a b", "é", "x".repeat(128), "x".repeat(129), `${ids.one}%20`, `${ids.one}&bot=ghost`]) await ask(owner, "GET", `${MEMORY}?bot=${encodeURIComponent(bot)}`);
      await ask(owner, "GET", `${MEMORY}?bot=${ids.one}&bot=ghost`);
      await ask(owner, "GET", `${MEMORY}?bot=ghost&bot=${ids.one}`);
    });

    await t.test("a merge is taken or refused as the schema says; one that adds nothing changes nothing", async () => {
      const bad = [
        {}, [], null, "x", 1, { v: 2 }, { v: "1" }, { v: 1, bot: "" }, { v: 1, bot: "a b" }, { v: 1, bot: 5 }, { v: 1, bot: "x".repeat(129) }, { v: 1, files: "x" }, { v: 1, files: [1] },
        { v: 1, files: [{ path: "p" }] }, { v: 1, files: [{ text: "t" }] }, { v: 1, files: [{ path: "p".repeat(301), text: "t" }] }, { v: 1, files: [{ path: "p", text: "t".repeat(512 * 1024 + 1) }] },
        { v: 1, files: Array(2001).fill({ path: "p", text: "t" }) }, { v: 1, journal: [1] }, { v: 1, journal: [[]] }, { v: 1, journal: [null] }, { v: 1, journal: Array(501).fill({}) },
        { v: 1, about: {} }, { v: 1, about: { learned: [] } }, { v: 1, about: { removed: [] } }, { v: 1, about: { learned: [{}], removed: [] } }, { v: 1, about: { learned: [fact({ id: 5 })], removed: [] } },
        { v: 1, about: { learned: [fact({ id: "i".repeat(101) })], removed: [] } }, { v: 1, about: { learned: [fact({ text: "t".repeat(401) })], removed: [] } }, { v: 1, about: { learned: [fact({ line: "l".repeat(601) })], removed: [] } },
        { v: 1, about: { learned: [fact({ botId: "b".repeat(129) })], removed: [] } }, { v: 1, about: { learned: [fact({ botName: "n".repeat(201) })], removed: [] } }, { v: 1, about: { learned: [fact({ at: "5" })], removed: [] } },
        { v: 1, about: { learned: [fact({ at: null })], removed: [] } }, { v: 1, about: { learned: [], removed: [5] } }, { v: 1, about: { learned: [], removed: ["r".repeat(401)] } },
        { v: 1, about: { learned: Array(501).fill(fact()), removed: [] } }, { v: 1, about: { learned: [], removed: Array(1001).fill("r") } }, { v: 1, teams: "x" }, { v: 1, teams: [1] },
        { v: 1, teams: [{ section: "s", memory: [] }] }, { v: 1, teams: [{ section: "s", context: undefined, memory: [] }] }, { v: 1, teams: [{ section: "s", context: 5, memory: [] }] },
        { v: 1, teams: [{ section: "s", context: null }] }, { v: 1, teams: [{ section: "s".repeat(61), context: null, memory: [] }] }, { v: 1, teams: [{ section: "s", context: "c".repeat(24_001), memory: [] }] },
        { v: 1, teams: [{ section: "s", context: null, memory: "x" }] }, { v: 1, teams: [{ section: "s", context: null, memory: Array(2001).fill(1) }] }, { v: 1, teams: Array(201).fill({ section: "s", context: null, memory: [] }) },
        { v: 1, bot: "ghost" }, { v: 1, bot: "ghost", files: [{ path: "p", text: "t" }] },
      ];
      for (const body of bad) await ask(owner, "POST", MEMORY, body, "schema");
      for (const raw of ["", "not json", "{", JSON.stringify({ v: 1, pad: "x".repeat(16 * 1024 * 1024) })]) await ask(owner, "POST", MEMORY, raw, "raw");
      const nothing = [
        { v: 1 }, { v: 1, extra: 1 }, { v: 1, bot: ids.one }, { v: 1, bot: ids.one, files: [], journal: [] }, { v: 1, files: [], journal: [] }, { v: 1, about: { learned: [], removed: [] } },
        { v: 1, teams: [] }, { v: 1, bot: ids.two, files: [], journal: [], about: { learned: [], removed: [] }, teams: [] },
      ];
      for (const body of nothing) {
        const seen = await ask(owner, "POST", MEMORY, body, "nothing");
        assert.deepEqual(seen.body, { v: 1, files: 0, journal: 0, about: 0, teams: 0, failed: [] }, JSON.stringify(body));
      }
    });

    await t.test("a merge that would add anything, or read what is kept, is refused whole by Rust, which writes nothing", async () => {
      const dir = found.sides[1].dir;
      const before = listing(dir);
      const adds = [
        { v: 1, bot: ids.one, files: [{ path: "MEMORY.md", text: "- a note" }] }, { v: 1, bot: ids.one, journal: [{ id: "j1", at: 1 }] },
        { v: 1, about: { learned: [fact()], removed: [] } }, { v: 1, about: { learned: [], removed: ["gone"] } }, { v: 1, teams: [{ section: "s", context: "shared", memory: [] }] },
        { v: 1, teams: [{ section: "", context: null, memory: [] }] },
      ];
      // Sent to Rust alone: Node would merge them, and the two folders would no longer be alike.
      for (const body of adds) {
        const ours = await found.ask(found.sides[1], 1, owner, "POST", MEMORY, JSON.stringify(body));
        assert.equal(ours.status, 501, JSON.stringify(body).slice(0, 80));
        assert.match(ours.body.error, /not available on this server yet/u);
      }
      assert.deepEqual(listing(dir), before, "nothing was written");
      assert.equal(existsSync(join(dir, "workspaces", ids.one, "MEMORY.md")), false);
    });

    await t.test("what is kept is refused whole by Rust on a read, and the other bots' reads are as Node's", async () => {
      const dir = found.sides[1].dir;
      mkdirSync(join(dir, "workspaces", ids.one), { recursive: true });
      writeFileSync(join(dir, "workspaces", ids.one, "MEMORY.md"), "- a kept note\n");
      let [theirs, ours] = await fetchBoth(found, owner, "GET", `${MEMORY}?bot=${ids.one}`);
      assert.equal(ours.status, 501);
      assert.equal(theirs.status, 200, "Node reports it");
      [theirs, ours] = await fetchBoth(found, owner, "GET", `${MEMORY}?bot=${ids.two}`);
      assert.deepEqual(view(found.sides[1], ours), view(found.sides[0], theirs), "a bot with no memory");
      rmSync(join(dir, "workspaces", ids.one, "MEMORY.md"));
      mkdirSync(join(dir, "memory-journal"), { recursive: true });
      writeFileSync(join(dir, "memory-journal", `${ids.two}.ndjson`), "");
      [theirs, ours] = await fetchBoth(found, owner, "GET", `${MEMORY}?bot=${ids.two}`);
      assert.equal(ours.status, 501);
      rmSync(join(dir, "memory-journal"), { recursive: true });
      for (const name of ["profile-learned.json", "team-memory.json", "section-contexts.json"]) {
        writeFileSync(join(dir, name), "{}");
        [theirs, ours] = await fetchBoth(found, owner, "GET", MEMORY);
        assert.equal(ours.status, 501, name);
        [theirs, ours] = await fetchBoth(found, owner, "POST", MEMORY, JSON.stringify({ v: 1, about: { learned: [], removed: [] } }));
        assert.equal(ours.status, name === "profile-learned.json" ? 501 : 200, name);
        rmSync(join(dir, name));
      }
    });
  });
}
