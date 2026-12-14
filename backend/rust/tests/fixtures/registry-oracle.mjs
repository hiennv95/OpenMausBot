import { mkdirSync, readFileSync, unlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { stampDataFormat } from "../../../../server/data-format.ts";
import { readRegistryFolder } from "../../../../server/registry-folder.ts";
import { plainBots, seedFlipped } from "../../../../server/testing/flipped-folder.ts";

const root = process.argv[2];
const groups = [
  { id: "room", threadId: "r1", tasks: [{ threadId: "r1", title: "In order" }] },
  { id: "dm", threadId: "dm-thread", dm: true, memberIds: ["b1"] },
];
const observed = {};
const held = [];
function write(dir, file, value) {
  writeFileSync(join(dir, file), JSON.stringify(value));
}
function fixtures(name, seed) {
  const dir = join(root, name);
  mkdirSync(dir);
  seed(dir);
  const folder = readRegistryFolder(dir);
  observed[name] = {};
  for (const part of ["bots", "rooms"]) {
    try {
      observed[name][part] = { value: folder.records(part) };
    } catch (error) {
      const kind = error.code === "ENOENT" ? "missing"
        : error instanceof SyntaxError ? "json" : "database";
      observed[name][part] = { error: kind };
    }
  }
}

fixtures("legacy-json", (dir) => {
  write(dir, "bots.json", plainBots());
  write(dir, "groups.json", groups);
});
fixtures("legacy-optional-tasks", (dir) => {
  write(dir, "bots.json", [{ id: "legacy", label: "Optional tasks" }]);
});
fixtures("format-2-inline", (dir) => {
  stampDataFormat(dir, "registry fixture");
  write(dir, "bots.json", plainBots());
});
fixtures("format-2-shadow", (dir) => {
  stampDataFormat(dir, "registry fixture");
  seedFlipped(dir, { layout: "json", userVersion: 2, stripFiles: false, generationFile: false, groups });
  const db = new DatabaseSync(join(dir, "registry.db"));
  db.prepare("INSERT INTO threads(thread_id, owner_kind, owner_id, seq, record) VALUES (?, 'bot', 'b1', -1, ?)")
    .run("shadow-only", JSON.stringify({ threadId: "shadow-only", title: "Stale shadow" }));
  db.close();
});
fixtures("shadow-rows-disagree", (dir) => {
  seedFlipped(dir, { layout: "json", userVersion: 2, stripFiles: false, groups });
  write(dir, "bots.json", plainBots().map(({ tasks: _tasks, ...bot }) => ({ ...bot, name: "Current JSON", legacyField: "kept" })));
});
fixtures("corrupt-shadow-db", (dir) => {
  writeFileSync(join(dir, "registry.db"), "broken shadow database");
  write(dir, "bots.json", [{ id: "legacy", unknownField: true }]);
});
fixtures("row-backed", (dir) => {
  const bots = plainBots();
  bots[0].tasks.unshift({ threadId: "z-first", title: "First by sequence" });
  bots[0].tasks.push({ threadId: "deleted", deletedAt: 99 });
  seedFlipped(dir, { bots, groups });
});
fixtures("mixed-records", (dir) => {
  const inline = plainBots()[0];
  seedFlipped(dir, { groups });
  const records = JSON.parse(readFileSync(join(dir, "bots.json")));
  records[0] = { ...inline, tasks: [{ threadId: "inline-current" }] };
  records[1].tasks = [{ threadId: "inline-stale" }];
  write(dir, "bots.json", records);
});
fixtures("unfinished-flip", (dir) => {
  seedFlipped(dir, { layout: "flipping", userVersion: 2, groups });
  const bots = JSON.parse(readFileSync(join(dir, "bots.json")));
  delete bots[0].threadsIn;
  write(dir, "bots.json", bots.slice(0, 1));
});
fixtures("quoted-layout", (dir) => {
  seedFlipped(dir, { layout: "rows", userVersion: 2, groups, meta: { layout: JSON.stringify("rows") } });
  const bots = JSON.parse(readFileSync(join(dir, "bots.json"))).map(({ threadsIn: _threadsIn, ...bot }) => bot);
  write(dir, "bots.json", bots);
});
fixtures("version-only", (dir) => {
  seedFlipped(dir, { groups });
  const bots = JSON.parse(readFileSync(join(dir, "bots.json"))).map(({ threadsIn: _threadsIn, ...bot }) => bot);
  write(dir, "bots.json", bots);
  const db = new DatabaseSync(join(dir, "registry.db"));
  db.prepare("DELETE FROM registry_meta WHERE key = ?").run("layout");
  db.close();
});
fixtures("missing-required-db", (dir) => {
  seedFlipped(dir, { groups });
  unlinkSync(join(dir, "registry.db"));
});
fixtures("damaged-required-db", (dir) => {
  seedFlipped(dir, { groups });
  writeFileSync(join(dir, "registry.db"), "not a database");
});
fixtures("missing-or-damaged-json", (dir) => {
  writeFileSync(join(dir, "groups.json"), "[{");
});
fixtures("wal-uncheckpointed", (dir) => {
  seedFlipped(dir, { groups });
  const db = new DatabaseSync(join(dir, "registry.db"));
  held.push(db);
  db.exec("PRAGMA wal_autocheckpoint = 0");
  db.prepare("INSERT INTO threads(thread_id, owner_kind, owner_id, seq, record) VALUES (?, ?, ?, ?, ?)")
    .run("wal-only", "bot", "b1", -1, JSON.stringify({ threadId: "wal-only", title: "Recent commit" }));
});

console.log(JSON.stringify(observed));
process.stdin.resume();
process.stdin.once("end", () => held.forEach((db) => db.close()));
