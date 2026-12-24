// Run: OMB_DATA_DIR=$(mktemp -d) node verification/with-upstream.mjs node --experimental-strip-types verification/memory-search-oracle.mjs
import assert from "node:assert/strict";
import { mkdirSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

assert.ok(process.env.OMB_DATA_DIR, "set OMB_DATA_DIR to an empty temporary folder before the process starts");

const { searchMemoryFiles, workspaceDir, ensureWorkspace } = await importUpstream("server/workspace.ts");

/** [bot, path, text, mtime seconds] */
const FILES = [
  ["bot-a", "MEMORY.md", [
    "# Memory",
    "- 2026-01-02 · from setup · drinks oolong tea every morning",
    "- 2026-01-03 · travelling in Lisbon this week · until 2020-01-01",
    "- 2026-01-04 · ~~lives in Porto~~ · superseded 2026-02-01",
    "- 2026-02-01 · lives in Braga · updated 2026-02-01",
    "Hand-written fact about the garden",
    "",
  ].join("\n"), 1_700_000_000],
  ["bot-a", "memory/projects.md", "# Projects\n- 2026-01-05 · garden shed project with cedar wood\n- 2026-01-06 · 我喜欢喝绿茶 every morning\n", 1_700_000_100],
  ["bot-a", "memory/archive.md", "# Archive\n- 2025-12-01 · ~~old garden plan~~ · superseded 2026-01-01\n- 2025-12-02 · gone fact · expired 2026-01-01\n", 1_700_000_200],
  ["bot-a", "memory/log/2026-01-07.md", "# 2026-01-07\n\n- 09:00 · Wrote about tea and the garden shed\n", 1_700_000_300],
  ["bot-b", "MEMORY.md", "# Memory\n- 2026-01-02 · secret word banana\n- 2026-01-03 · drinks oolong tea too\n", 1_700_000_000],
];

function put(bot, path, text, mtime) {
  const file = join(workspaceDir(bot), path);
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, text);
  utimesSync(file, mtime, mtime);
}

for (const bot of ["bot-a", "bot-b", "bot-c"]) ensureWorkspace(bot);
for (const [bot, path, text, mtime] of FILES) put(bot, path, text, mtime);

/** [label, bot, query, limit] or an action: ["PUT", bot, path, text, mtime] / ["RM", bot, path]. */
const STEPS = [
  ["tea", "bot-a", "tea", 12],
  ["oolong only for each bot", "bot-b", "oolong", 12],
  ["banana stays in bot-b", "bot-a", "banana", 12],
  ["expired is not indexed", "bot-a", "Lisbon", 12],
  ["superseded is not indexed", "bot-a", "Porto", 12],
  ["current replaces it", "bot-a", "Braga", 12],
  ["archive keeps struck entries", "bot-a", "old garden plan", 12],
  ["garden everywhere", "bot-a", "garden", 12],
  ["limit", "bot-a", "garden", 2],
  ["hand-written", "bot-a", "hand-written", 12],
  ["cjk word", "bot-a", "绿茶", 12],
  ["cjk sentence", "bot-a", "喜欢", 12],
  ["operators are words", "bot-a", "garden AND NOT shed*", 12],
  ["stop words only", "bot-a", "the and", 12],
  ["quote marks", "bot-a", "\"cedar\"", 12],
  ["seed is not indexed", "bot-c", "memory", 12],
  ["nothing", "bot-a", "zebra", 12],
  ["PUT", "bot-a", "memory/projects.md", "# Projects\n- 2026-01-05 · greenhouse project with glass\n", 1_700_000_400],
  ["after change old words gone", "bot-a", "cedar", 12],
  ["after change new words", "bot-a", "greenhouse", 12],
  ["RM", "bot-a", "memory/log/2026-01-07.md"],
  ["after removal", "bot-a", "shed", 12],
  ["PUT", "bot-a", "memory/notes.md", "fresh topic about kites", 1_700_000_500],
  ["new topic", "bot-a", "kites", 12],
  ["PUT", "bot-a", "memory/not a topic.txt", "kites in a stray file", 1_700_000_600],
  ["stray files are not memory", "bot-a", "stray", 12],
];

const steps = [];
for (const step of STEPS) {
  if (step[0] === "PUT") {
    put(step[1], step[2], step[3], step[4]);
    steps.push({ action: step });
  } else if (step[0] === "RM") {
    rmSync(join(workspaceDir(step[1]), step[2]));
    steps.push({ action: step });
  } else {
    const [label, bot, query, limit] = step;
    steps.push({ label, bot, query, limit, hits: searchMemoryFiles(bot, query, limit) });
  }
}

process.stdout.write(`${JSON.stringify({ upstream: "pinned", files: FILES, steps }, null, 2)}\n`);
process.exit(0);
