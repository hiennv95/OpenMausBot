import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdir, mkdtemp, writeFile } from "node:fs/promises";
import { arch, platform, release, tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { verificationServerArgs, verificationServerEnvironment } from "../../../scripts/control-omb.ts";
import { upstreamPath } from "../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../server/testing/cleanup.ts";
import { freePortBlock } from "../../../server/testing/ports.ts";
import { rssSnapshot, treeRss } from "./process-rss.mjs";

const { values } = parseArgs({ options: { runs: { type: "string", default: "5" } } });
const runs = Number(values.runs);
assert.ok(Number.isSafeInteger(runs) && runs > 0 && runs <= 100);
const rust = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../target/release/omb-backend", import.meta.url));
const blocker = fileURLToPath(new URL("../../../scripts/testing/bench-launch-block.cjs", import.meta.url));
const idleMs = 500;
const sampleIntervalMs = 25;

async function benchmark(kind, environmentId) {
  const dir = await mkdtemp(join(tmpdir(), "omb-loopback-bench-"));
  let child;
  let sampling;
  let sampleDone = false;
  try {
    await mkdir(join(dir, "tmp"));
    await writeFile(join(dir, "environment-id"), environmentId + "\n", { mode: 0o600 });
    const port = await freePortBlock([0, 1]);
    const env = verificationServerEnvironment({}, dir, port);
    delete env.NODE_COMPILE_CACHE;
    env.OMB_DESKTOP_PARENT = "1";
    const start = performance.now();
    child = kind === "node"
      ? spawn(process.execPath, ["--require", blocker, ...verificationServerArgs(env, upstreamPath("."))], { cwd: upstreamPath("."), env, stdio: ["ignore", "ignore", "pipe"] })
      : spawn(rust, [], { env, stdio: ["ignore", "ignore", "pipe"] });
    let stderr = "";
    let spawnError;
    child.once("error", (error) => { spawnError = error; });
    child.stderr.on("data", (chunk) => { stderr = (stderr + chunk).slice(-3_000); });
    let peakTreeRssBytes = 0;
    let peakProcesses = 0;
    let samples = 0;
    sampling = (async () => {
      while (!sampleDone) {
        const sample = treeRss(await rssSnapshot(), [child.pid]);
        if (sample) {
          peakTreeRssBytes = Math.max(peakTreeRssBytes, sample.bytes);
          peakProcesses = Math.max(peakProcesses, sample.processes);
          samples++;
        }
        if (!sampleDone) await delay(sampleIntervalMs);
      }
    })();
    sampling.catch(() => {});
    let startupMs;
    while (performance.now() - start < 30_000) {
      if (spawnError) throw spawnError;
      if (child.exitCode !== null || child.signalCode !== null) throw new Error(`${kind} exited: ${stderr}`);
      const response = await fetch(`http://127.0.0.1:${port}/api/health`, { signal: AbortSignal.timeout(500) }).catch(() => null);
      const body = await response?.json().catch(() => null);
      if (response?.ok && body?.app === "openmausbot" && body.pid === child.pid) {
        startupMs = performance.now() - start;
        break;
      }
      await delay(10);
    }
    assert.ok(startupMs !== undefined, `${kind} did not answer health: ${stderr}`);
    await delay(idleMs);
    sampleDone = true;
    await sampling;
    assert.ok(samples > 0);
    return { startupMs, peakTreeRssBytes, peakProcesses, samples };
  } finally {
    sampleDone = true;
    await sampling?.catch(() => {});
    await waitForExit(child, { signal: "SIGTERM" });
    await removeTempDir(dir);
  }
}

const pairs = [];
for (let index = 0; index < runs; index++) {
  const pair = {};
  const environmentId = randomUUID();
  for (const kind of index % 2 === 0 ? ["node", "rust"] : ["rust", "node"]) {
    pair[kind] = await benchmark(kind, environmentId);
  }
  pairs.push(pair);
}
console.log(JSON.stringify({
  workload: "Cold process start through verified loopback health and 500 ms idle",
  platform: platform(), arch: arch(), release: release(), node: process.version,
  sampleIntervalMs, idleMs, pairs,
}, null, 2));
