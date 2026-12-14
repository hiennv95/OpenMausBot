import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, truncate, writeFile } from "node:fs/promises";
import { arch, platform, release, tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { launchVerificationServer } from "../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../server/testing/cleanup.ts";
import { rssSnapshot, treeRss } from "./process-rss.mjs";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../target/release/omb-backend", import.meta.url));
const bytes = 32 * 1024 * 1024;
const pairs = 5;
const readsPerRun = 5;

async function measure(kind, url, pid) {
  async function rss() {
    const sample = treeRss(await rssSnapshot(), [pid]);
    assert.ok(sample, `missing process RSS for ${kind}`);
    return sample.bytes;
  }
  const baselineBytes = await rss();
  let peakBytes = baselineBytes;
  let rssSamples = 0;
  let sampledAt = performance.now();
  let maxSampleGapMs = 0;
  let running = true;
  const samples = (async () => {
    while (running) {
      peakBytes = Math.max(peakBytes, await rss());
      const now = performance.now();
      maxSampleGapMs = Math.max(maxSampleGapMs, now - sampledAt);
      sampledAt = now;
      rssSamples++;
    }
  })();
  samples.catch(() => {});

  const reads = [];
  try {
    for (let read = 0; read < readsPerRun; read++) {
      const start = performance.now();
      const reply = await fetch(url + "/large.bin", { signal: AbortSignal.timeout(10_000) });
      const headersMs = performance.now() - start;
      assert.equal(reply.status, 200);
      let count = 0;
      for await (const chunk of reply.body) count += chunk.length;
      assert.equal(count, bytes);
      reads.push({ headersMs, transferMs: performance.now() - start });
    }
  } finally {
    running = false;
    await samples;
  }
  return { kind, baselineBytes, peakBytes, rssSamples, maxSampleGapMs, reads };
}

async function runNode(dir) {
  const node = await launchVerificationServer({}, undefined, undefined, undefined, undefined, undefined, [], undefined, dir);
  try {
    return await measure("node", node.info.url, node.info.pid);
  } finally {
    await node.close();
  }
}

async function runRust(dir) {
  const child = spawn(binary, [], { env: { OMB_STATIC_DIR: dir }, stdio: ["ignore", "pipe", "inherit"] });
  const output = createInterface({ input: child.stdout });
  const deadline = AbortSignal.timeout(10_000);
  try {
    const address = await Promise.race([
      once(output, "line", { signal: deadline }).then(([line]) => line),
      once(child, "exit", { signal: deadline }).then(([code, signal]) => assert.fail(`Rust exited: ${code ?? signal}`)),
    ]);
    const match = /^openmausbot server on (http:\/\/127\.0\.0\.1:[1-9]\d*)$/.exec(address);
    assert.ok(match, address);
    return await measure("rust", match[1], child.pid);
  } finally {
    output.close();
    await waitForExit(child, { signal: "SIGTERM" });
  }
}

function median(values) {
  return values.toSorted((left, right) => left - right)[Math.floor(values.length / 2)];
}

const dir = await mkdtemp(join(tmpdir(), "omb-static-benchmark-"));
try {
  await writeFile(join(dir, "index.html"), "<html></html>");
  const asset = join(dir, "large.bin");
  await writeFile(asset, "OpenMausBot static streaming fixture");
  await truncate(asset, bytes);
  const runs = [];
  for (let pair = 0; pair < pairs; pair++) {
    if (pair % 2 === 0) runs.push([await runNode(dir), await runRust(dir)]);
    else runs.push([await runRust(dir), await runNode(dir)]);
  }
  const summary = Object.fromEntries(["node", "rust"].map((kind) => {
    const ownRuns = runs.flat().filter((run) => run.kind === kind);
    const reads = ownRuns.flatMap((run) => run.reads);
    return [kind, {
      headersMedianMs: median(reads.map((read) => read.headersMs)),
      transferMedianMs: median(reads.map((read) => read.transferMs)),
      highestSampledRssBytes: Math.max(...ownRuns.map((run) => run.peakBytes)),
      maxSampleGapMs: Math.max(...ownRuns.map((run) => run.maxSampleGapMs)),
    }];
  }));
  console.log(JSON.stringify({
    platform: platform(), arch: arch(), release: release(), node: process.version, bytes, readsPerRun, summary, runs,
  }, null, 2));
} finally {
  await removeTempDir(dir);
}
