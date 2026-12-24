import { mkdtemp, readFile, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { importUpstream } from "./upstream-source.mjs";

const { createLaunchTimings } = await importUpstream("server/perf/launch-timings.ts");

const NOW = Date.parse("2026-12-24T12:00:00.000Z");
const START = NOW - 30_000;
const UPTIME_S = 3_600;
const COUNTS = { bots: 3, threads: 5 };
const LAUNCH_ID = "launch-0001";
const main = (extra = {}) => ({
  from: "main", launchId: LAUNCH_ID, processStart: START, appVersion: "1.2.3", platform: "darwin", arch: "arm64",
  marks: { codeStart: 1.4, ready: 120, splashShown: 300, serverForked: 400, serverListening: 900, windowNavigated: 1_000, windowShown: 1_500, pageResponse: 5, serverStarted: 7, bogus: 1 },
  spans: { keychain: 80.6, lease: 12, serverBoot: 9 },
  children: [{ name: "ps", ms: 30, n: 2 }, { name: "rm", ms: 10 }, { name: "ps", ms: 5 }, { name: "git", ms: 700_000 }, { name: "sysctl", ms: 40, n: 0 }],
  net: { accounts: { n: 2, ms: 300 }, cloud: { n: 0, ms: 5 }, nowhere: { n: 1, ms: 1 } },
  ...extra,
});
const page = (extra = {}) => ({ from: "page", timeOrigin: START + 1_000 + 20, marks: { pageResponse: 10, firstPaint: 40, chatDrawn: 400.4, lastLongTaskEnd: 700_000 }, net: { updates: { n: 1, ms: 50 } }, ...extra });

/** [label, steps]: each step is a part to note, "flush", or "reopen" (a new instance over the same file). */
const SCENARIOS = [
  ["page then main", [page(), main()]],
  ["main then page", [main(), page(), page()]],
  ["hidden main alone", [main({ hidden: true, appVersion: "v1", platform: "plan9", arch: "mips" })]],
  ["another launch id", [main({ launchId: "someone-else" }), page()]],
  ["a page from another load", [main(), page({ timeOrigin: START + 60_000 }), "flush"]],
  ["main waits, then the server stops", [main(), "flush", page()]],
  ["not a part", [null, "x", { from: "main" }, { from: "main", launchId: "short", processStart: START }, { from: "page", timeOrigin: 5 }]],
  ["the same launch after a restart", [main({ hidden: true }), "reopen", main({ hidden: true })]],
  ["a later launch is cold or warm", [main({ hidden: true }), "reopen", main({ hidden: true, processStart: START + 10_000 })]],
];

const root = await realpath(await mkdtemp(join(tmpdir(), "omb-launch-oracle-")));
try {
  const results = [];
  for (const [index, [label, steps]] of SCENARIOS.entries()) {
    const file = join(root, `launch-${index}.json`);
    const open = () => createLaunchTimings({ file, now: () => NOW, uptimeS: () => UPTIME_S, counts: () => COUNTS, server: () => null, launchId: LAUNCH_ID, settleMs: 3_600_000 });
    let timings = open();
    const answers = [];
    for (const step of steps) {
      if (step === "flush") { timings.flush(); answers.push("flushed"); continue; }
      if (step === "reopen") { timings = open(); answers.push("reopened"); continue; }
      answers.push(timings.note(step));
    }
    timings.flush();
    let saved = null;
    try { saved = JSON.parse(await readFile(file, "utf8")); } catch {}
    results.push({ label, steps, answers, saved });
  }
  process.stdout.write(JSON.stringify({ reference: "verification/upstream.lock", now: NOW, uptimeS: UPTIME_S, counts: COUNTS, launchId: LAUNCH_ID, results }, null, 1) + "\n");
} finally {
  await rm(root, { recursive: true, force: true });
}
