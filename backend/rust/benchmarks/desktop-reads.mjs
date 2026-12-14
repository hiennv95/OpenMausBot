import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readFile, writeFile } from "node:fs/promises";
import { arch, cpus, loadavg, platform, release, tmpdir, totalmem } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { parseArgs, promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../server/testing/cleanup.ts";
import { openSse } from "../../../server/testing/sse.ts";

const run = promisify(execFile);
const { values } = parseArgs({
  options: {
    runs: { type: "string", default: "5" }, reads: { type: "string", default: "2000" },
    tasks: { type: "string", default: "160" }, clients: { type: "string", default: "8" },
    streams: { type: "string", default: "4" },
  },
});
const runs = Number(values.runs);
const reads = Number(values.reads);
const tasks = Number(values.tasks);
const clients = Number(values.clients);
const streams = Number(values.streams);
assert.ok(Number.isSafeInteger(runs) && runs >= 1 && runs <= 20);
assert.ok(Number.isSafeInteger(reads) && reads >= 100 && reads <= 100_000);
assert.ok(Number.isSafeInteger(tasks) && tasks >= 2 && tasks <= 500);
assert.ok(Number.isSafeInteger(clients) && clients >= 1 && clients <= 64);
assert.ok(Number.isSafeInteger(streams) && streams >= 0 && streams <= 15);
const sampleIntervalMs = 25;
const backendBudgetBytes = 30_000_000;
const ownerHeader = "x-openmausbot-desktop-owner";
const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../target/release/omb-backend", import.meta.url));
const seed = upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs");
const referenceRevision = (await readFile(new URL("../../../verification/upstream.lock", import.meta.url), "utf8")).trim();

async function processTable() {
  const { stdout } = await run("ps", ["-axo", "pid=,ppid=,rss=,time="], { timeout: 2_000 });
  return stdout.trim().split("\n").map((line) => {
    const fields = line.trim().match(/^(\d+)\s+(\d+)\s+(\d+)\s+(?:(\d+)-)?(?:(\d+):)?(\d+):(\d+(?:\.\d+)?)$/);
    assert.ok(fields, `unexpected ps row ${line}`);
    const [, pid, ppid, rss, days = 0, hours = 0, minutes, seconds] = fields;
    const cpu = Number(days) * 86_400 + Number(hours) * 3_600 + Number(minutes) * 60 + Number(seconds);
    return { pid: Number(pid), ppid: Number(ppid), rssBytes: Number(rss) * 1024, cpuSeconds: cpu };
  });
}

function tree(table, root) {
  const children = new Map();
  for (const row of table) children.set(row.ppid, [...(children.get(row.ppid) ?? []), row]);
  const first = table.find((row) => row.pid === root);
  if (!first) return null;
  const pending = [first];
  let rssBytes = 0, cpuSeconds = 0;
  for (const row of pending) {
    rssBytes += row.rssBytes;
    cpuSeconds += row.cpuSeconds;
    pending.push(...(children.get(row.pid) ?? []));
  }
  return { rssBytes, cpuSeconds, processes: pending.length };
}

function percentiles(samples) {
  const sorted = [...samples].sort((a, b) => a - b);
  const at = (p) => sorted[Math.min(sorted.length - 1, Math.ceil(p * sorted.length) - 1)];
  return { count: sorted.length, p50: at(0.5), p95: at(0.95), p99: at(0.99), p999: at(0.999), max: sorted.at(-1) };
}

async function launchRust(template, owner) {
  const directory = await mkdtemp(join(tmpdir(), "omb-desktop-reads-rust-"));
  copyVerificationWorkspace(template, directory);
  await writeFile(join(directory, "environment-id"), randomUUID());
  const child = spawn("/usr/bin/time", ["-l", binary], {
    env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: directory, HOME: directory }, stdio: ["pipe", "pipe", "pipe"],
  });
  let timeReport = "";
  child.stderr.on("data", (chunk) => { timeReport += chunk; });
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const lines = createInterface({ input: child.stdout });
  const [announcement] = await Promise.race([
    once(lines, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  assert.match(announcement, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const url = announcement.split(" ").at(-1);
  for (let attempt = 0; ; attempt++) {
    const session = await fetch(`${url}/api/auth/session`, {
      headers: { "sec-fetch-site": "same-origin", [ownerHeader]: owner }, signal: AbortSignal.timeout(2_000),
    });
    await session.arrayBuffer();
    if (session.status === 200) break;
    assert.ok(attempt < 100, "Rust never accepted the owner credential");
    await delay(20);
  }
  const backend = (await processTable()).find((row) => row.ppid === child.pid);
  assert.ok(backend, "the backend runs under /usr/bin/time");
  const result = {
    url, pid: child.pid,
    kernelPeakBytes: null,
    close: async () => {
      lines.close();
      const exited = once(child, "exit");
      process.kill(backend.pid, "SIGTERM");
      const [code] = await exited;
      assert.equal(code, 0, timeReport);
      const peak = /(\d+)\s+maximum resident set size/.exec(timeReport);
      assert.ok(peak, `no kernel peak in ${timeReport}`);
      result.kernelPeakBytes = Number(peak[1]);
      await removeTempDir(directory);
    },
  };
  return result;
}

async function launchNode(template, owner) {
  const server = await launchVerificationServer({
    OMB_VERIFY_LOOPBACK_ONLY: "1", OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
  }, AbortSignal.timeout(25_000), undefined, undefined, undefined, undefined, [], undefined, undefined,
  (_config, target) => copyVerificationWorkspace(template, target));
  return { url: server.info.url, pid: server.info.pid, close: () => server.close() };
}

async function holdStream(url, headers, cursor) {
  const stream = await openSse(`${url}/api/events?window=1&frames=thread&since=${encodeURIComponent(cursor)}`, headers);
  await stream.until((frame) => frame.kind === "hello", 10_000);
  return stream;
}

async function benchmark(kind, template, check) {
  const stage = (name) => console.error(`${kind}: ${name}`);
  stage("launch");
  const owner = randomBytes(32).toString("base64url");
  const launched = performance.now();
  const server = kind === "node" ? await launchNode(template, owner) : await launchRust(template, owner);
  const readyMs = performance.now() - launched;
  stage("ready");
  const headers = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  let measured;
  try {
    const firstSent = performance.now();
    const first = await fetch(`${server.url}/api/bots?messages=50`, { headers, signal: AbortSignal.timeout(10_000) });
    const firstByteMs = performance.now() - firstSent;
    assert.equal(first.status, 200);
    const { cursor, ...snapshot } = await first.json();
    const threads = snapshot.bots.flatMap((bot) => bot.tasks.map((task) => task.threadId));
    assert.equal(threads.length, tasks);
    const paths = ["/api/bots?messages=50", "/api/bots?messages=200&tail=20", ...threads.slice(0, 8).map((t) => `/api/threads/${t}/messages`)];
    const reference = {};
    for (const path of paths) {
      const response = await fetch(server.url + path, { headers, signal: AbortSignal.timeout(10_000) });
      assert.equal(response.status, 200, path);
      const { cursor: _c, ...body } = await response.json();
      reference[path] = body;
    }
    check(reference);
    stage("verified");

    stage("sampling");
    const before = tree(await processTable(), server.pid);
    assert.ok(before);
    let peak = before;
    let samples = 1, maxGapMs = 0, sampledAt = performance.now(), sampling = true;
    const sampler = (async () => {
      while (sampling) {
        await delay(sampleIntervalMs);
        const now = tree(await processTable(), server.pid);
        assert.ok(now, "the backend must stay alive in every sample");
        if (now.rssBytes > peak.rssBytes) peak = now;
        const at = performance.now();
        maxGapMs = Math.max(maxGapMs, at - sampledAt);
        sampledAt = at;
        samples++;
      }
    })();
    const held = await Promise.all(Array.from({ length: streams }, () => holdStream(server.url, headers, cursor)));
    stage("streams held");
    const latency = [];
    let next = 0;
    const started = performance.now();
    await Promise.all(Array.from({ length: clients }, async () => {
      while (next < reads) {
        const index = next++;
        const path = index % 5 < 3 ? paths[index % 2] : paths[2 + (index % (paths.length - 2))];
        const sent = performance.now();
        const response = await fetch(server.url + path, { headers, signal: AbortSignal.timeout(10_000) });
        const body = await response.arrayBuffer();
        latency.push(performance.now() - sent);
        assert.equal(response.status, 200, path);
        assert.ok(body.byteLength > 0);
      }
    }));
    const elapsedMs = performance.now() - started;
    sampling = false;
    await sampler;
    const after = tree(await processTable(), server.pid);
    for (const stream of held) stream.close();
    measured = {
      readyMs, firstByteMs, reads: latency.length, elapsedMs, readsPerSecond: latency.length * 1000 / elapsedMs,
      latencyMs: percentiles(latency),
      cpuSecondsDuringReads: after.cpuSeconds - before.cpuSeconds,
      rss: { samples, maxSampleGapMs: maxGapMs, peakBytes: peak.rssBytes, processes: peak.processes, withinBackendBudget: peak.rssBytes <= backendBudgetBytes },
    };
    return measured;
  } finally {
    await server.close();
    if (measured && server.kernelPeakBytes !== undefined) measured.rss.kernelPeakBytes = server.kernelPeakBytes;
  }
}

const loadAtStart = loadavg();
const pairs = [];
for (let index = 0; index < runs; index++) {
  const template = await mkdtemp(join(tmpdir(), "omb-desktop-reads-seed-"));
  try {
    console.error("seed");
    await run(process.execPath, [seed, template, "seed-http", randomUUID(), String(tasks - 2)], {
      env: { HOME: template, OMB_DATA_DIR: template, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
    });
    let expected;
    const pair = { order: index % 2 === 0 ? ["node", "rust"] : ["rust", "node"] };
    for (const kind of pair.order) {
      pair[kind] = await benchmark(kind, template, (bodies) => {
        expected ??= bodies;
        assert.deepEqual(bodies, expected, `${kind} responses differ from the first backend measured`);
      });
    }
    pairs.push(pair);
  } finally {
    await removeTempDir(template);
  }
}

const median = (values) => [...values].sort((a, b) => a - b)[Math.floor(values.length / 2)];
const summary = {};
for (const kind of ["node", "rust"]) {
  const of = (pick) => median(pairs.map((pair) => pick(pair[kind])));
  summary[kind] = {
    readyMs: of((r) => r.readyMs), firstByteMs: of((r) => r.firstByteMs), readsPerSecond: of((r) => r.readsPerSecond),
    p50: of((r) => r.latencyMs.p50), p95: of((r) => r.latencyMs.p95), p99: of((r) => r.latencyMs.p99),
    p999: of((r) => r.latencyMs.p999), max: of((r) => r.latencyMs.max),
    cpuSeconds: of((r) => r.cpuSecondsDuringReads), peakRssBytes: Math.max(...pairs.map((pair) => pair[kind].rss.peakBytes)),
    kernelPeakBytes: kind === "rust" ? Math.max(...pairs.map((pair) => pair.rust.rss.kernelPeakBytes)) : null,
  };
}
const metrics = {
  readyMs: (r) => r.readyMs, firstByteMs: (r) => r.firstByteMs, p50: (r) => r.latencyMs.p50,
  p95: (r) => r.latencyMs.p95, p99: (r) => r.latencyMs.p99, p999: (r) => r.latencyMs.p999,
  max: (r) => r.latencyMs.max, cpuSeconds: (r) => r.cpuSecondsDuringReads,
  inverseThroughput: (r) => 1000 / r.readsPerSecond,
};
const bootstrapSeed = 0x0bad5eed;
function bootstrapMedianInterval(differences) {
  let state = bootstrapSeed;
  const random = () => (state = (Math.imul(state, 1664525) + 1013904223) >>> 0) / 2 ** 32;
  const medians = Array.from({ length: 10_000 }, () =>
    median(Array.from({ length: differences.length }, () => differences[Math.floor(random() * differences.length)])));
  medians.sort((a, b) => a - b);
  return [medians[249], medians[9_749]];
}
const comparison = Object.fromEntries(Object.entries(metrics).map(([name, pick]) => {
  const differences = pairs.map((pair) => pick(pair.rust) - pick(pair.node));
  const [low, high] = bootstrapMedianInterval(differences);
  const verdict = pairs.length < 5 ? "inconclusive: fewer than five pairs"
    : low > 0 ? "confirmed regression"
      : high < 0 ? "confirmed improvement"
        : "inconclusive: interval includes zero; rerun to classify as noise";
  return [name, { medianRustMinusNode: median(differences), ci95: [low, high], verdict }];
}));
const gate = {
  rule: "Predefined before measurement: paired Rust minus Node differences on the same host and data, alternating order; a metric regresses when the 95% bootstrap interval of the median difference lies above zero; inconclusive metrics stay unverified; Rust's peak sampled process-tree RSS (including the /usr/bin/time wrapper) and the kernel's maximum resident set size must both stay at or below 30,000,000 bytes.",
  confirmedRegressions: Object.keys(comparison).filter((name) => comparison[name].verdict === "confirmed regression"),
  unverified: Object.keys(comparison).filter((name) => comparison[name].verdict.startsWith("inconclusive")),
  rustPeakWithinBudget: Math.max(summary.rust.peakRssBytes, summary.rust.kernelPeakBytes) <= backendBudgetBytes,
};
console.log(JSON.stringify({
  workload: `Desktop owner reads: ${clients} concurrent clients, ${reads} reads (60% snapshots, 40% transcripts) with ${streams} held SSE streams on ${tasks} conversations`,
  referenceRevision, binary, platform: platform(), arch: arch(), release: release(), node: process.version,
  logicalCores: cpus().length, physicalMemoryBytes: totalmem(), loadAtStart, loadAtEnd: loadavg(),
  sampleIntervalMs, backendBudgetBytes, bootstrapSeed, summary, comparison, gate, pairs,
}, null, 2));
