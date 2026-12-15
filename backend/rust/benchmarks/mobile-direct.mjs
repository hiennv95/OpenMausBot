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
import { MAX_DEVICES } from "../../../companion/src/devices.ts";
import { credentialHash, keyId, psk } from "../../../companion/src/e2e/credentials.ts";
import { TRANSPORT_DIRECT } from "../../../companion/src/e2e/noise.ts";
import { dial } from "../../../companion/src/e2e/phone.ts";
import { http, json } from "../../../companion/test/e2e/rig.ts";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../server/testing/cleanup.ts";
import { pairReferencePhone, REFERENCE_PHONE_APP } from "../../../verification/fixtures/mobile-direct.mjs";
import { rssSnapshot, treeRss } from "./process-rss.mjs";

const { values } = parseArgs({
  options: {
    runs: { type: "string", default: "5" }, reads: { type: "string", default: "1000" },
    tasks: { type: "string", default: "2" }, devices: { type: "string", default: "1" },
    pairing: { type: "string", default: "encrypted" },
    "rust-before": { type: "string" },
    default: { type: "boolean", default: false },
  },
});
const runs = Number(values.runs);
const reads = Number(values.reads);
const tasks = Number(values.tasks);
const pairedDevices = Number(values.devices);
assert.ok(Number.isSafeInteger(runs) && runs >= 1 && runs <= 20);
assert.ok(Number.isSafeInteger(reads) && reads >= 10 && reads <= 10_000 && reads % 10 === 0);
assert.ok(Number.isSafeInteger(tasks) && tasks >= 2 && tasks <= 500);
assert.ok(Number.isSafeInteger(pairedDevices) && pairedDevices >= 1 && pairedDevices <= MAX_DEVICES);
assert.ok(values.pairing === "encrypted" || values.pairing === "legacy");
const legacy = values.pairing === "legacy";
const readsPerConnection = 10;
const sampleIntervalMs = 25;
const backendBudgetBytes = 30_000_000;
const snapshotPath = "/api/bots?messages=200&tail=20";
const binary = values.default
  ? process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../target/release/omb-backend", import.meta.url))
  : process.env.OMB_RUST_CONTRACT_BIN ?? fileURLToPath(new URL("../target/contract-fixture/release/omb-backend", import.meta.url));
const seed = upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs");
const companionSeed = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
const referenceRevision = (await readFile(new URL("../../../verification/upstream.lock", import.meta.url), "utf8")).trim();

async function launchRust(scope, template, owner, executable) {
  const directory = await mkdtemp(join(tmpdir(), "omb-mobile-rss-rust-"));
  let child;
  scope.after(async () => {
    await waitForExit(child, { signal: "SIGTERM" });
    await removeTempDir(directory);
  });
  copyVerificationWorkspace(template, directory);
  await writeFile(join(directory, "environment-id"), randomUUID());
  const companionDir = join(directory, "companion");
  const { stdout } = await promisify(execFile)(process.execPath, [companionSeed, "seed-fleet", String(pairedDevices), values.pairing], {
    env: { HOME: directory, OMB_COMPANION_DIR: companionDir },
    timeout: 10_000,
  });
  const { key, token, device } = JSON.parse(stdout);
  const remoteStatic = Buffer.from(key, "base64url");
  child = spawn(executable, [], {
    env: values.default
      ? { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: directory, OMB_COMPANION_DIR: companionDir }
      : {
        OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: directory, OMB_CONTRACT_TASK_WRITES: "1",
        OMB_CONTRACT_COMPANION_DIR: companionDir,
      },
    stdio: ["pipe", "pipe", "inherit"],
  });
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const lines = createInterface({ input: child.stdout });
  try {
    const [announcement] = await Promise.race([
      once(lines, "line", { signal: AbortSignal.timeout(10_000) }),
      once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
    ]);
    assert.match(announcement, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
    const url = announcement.split(" ").at(-1);
    return {
      pid: child.pid,
      phone: {
        token, device: { id: device },
        readDevices: async () => JSON.parse(await readFile(join(companionDir, "devices.json"), "utf8")).devices,
        connect: (bearer) => dial({
          url: url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
          remoteStatic, psk: psk(credentialHash(bearer), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
        }),
      },
    };
  } finally {
    lines.close();
  }
}

async function assertDeviceState(phone, encrypted) {
  const devices = await phone.readDevices();
  assert.equal(devices.length, pairedDevices);
  const measured = devices.find((device) => device.id === phone.device.id);
  assert.ok(measured, "the measured device must remain registered");
  assert.equal(measured.e2eAt > 0, encrypted, "the measured device must start in the requested state and ratchet after connecting");
  assert.equal(devices.filter((device) => device.e2eAt > 0).length, pairedDevices - Number(!encrypted));
}

function latency(samples) {
  const sorted = samples.toSorted((a, b) => a - b);
  const rank = (fraction) => sorted[Math.ceil(sorted.length * fraction) - 1];
  return {
    samples: sorted.length,
    p50: rank(0.5),
    ...(sorted.length >= 20 ? { p95: rank(0.95) } : {}),
    ...(sorted.length >= 100 ? { p99: rank(0.99) } : {}),
    ...(sorted.length >= 1000 ? { p999: rank(0.999) } : {}),
    max: sorted.at(-1),
  };
}

async function benchmark(kind, template, checkSnapshot) {
  const cleanup = [];
  const scope = { after: (fn) => cleanup.push(fn) };
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  try {
    let harness;
    if (kind === "node") {
      const server = await launchVerificationServer({
        OMB_VERIFY_LOOPBACK_ONLY: "1",
        OMB_TEST_DESKTOP_OWNER_TOKEN: owner,
        OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken,
      }, AbortSignal.timeout(25_000), undefined, undefined, undefined, undefined, [], undefined, undefined,
      (_config, target) => copyVerificationWorkspace(template, target));
      scope.after(() => server.close());
      harness = server.info;
    } else {
      harness = await launchRust(scope, template, owner, kind === "before" ? values["rust-before"] : binary);
    }
    const phone = harness.phone ?? await pairReferencePhone(scope, harness.url, companionToken, { deviceCount: pairedDevices, legacy });
    if (kind === "node") {
      phone.readDevices = async () => {
        const response = await phone.control("/state");
        assert.equal(response.status, 200);
        const state = await response.json();
        assert.equal(state.pairing, null);
        return state.devices;
      };
    }
    await assertDeviceState(phone, !legacy);
    const roots = phone.pid === undefined ? [harness.pid] : [harness.pid, phone.pid];
    const readLatency = [];
    const connectLatency = [];
    let peak;
    let peakWithDriverRssBytes = 0;
    let maxSampleGapMs = 0;
    let sampledAt;
    let samples = 0;
    let sampling = true;
    const collect = async () => {
      const table = await rssSnapshot();
      const combined = treeRss(table, roots);
      assert.ok(combined, "Every required backend process must be present in every sample");
      const driver = table.find(([pid]) => pid === process.pid);
      assert.ok(driver, "reference phone driver must be present in every sample");
      peakWithDriverRssBytes = Math.max(peakWithDriverRssBytes, combined.bytes + driver[2] * 1024);
      const now = performance.now();
      if (sampledAt !== undefined) maxSampleGapMs = Math.max(maxSampleGapMs, now - sampledAt);
      sampledAt = now;
      samples++;
      if (!peak || combined.bytes > peak.bytes) {
        peak = {
          ...combined,
          harness: treeRss(table, [harness.pid]),
          companion: phone.pid === undefined ? null : treeRss(table, [phone.pid]),
        };
      }
    };
    await collect();
    const sampler = (async () => {
      while (sampling) {
        await delay(sampleIntervalMs);
        if (sampling) await collect();
      }
    })();
    sampler.catch(() => {});
    const started = performance.now();
    let elapsedMs;
    let firstReadAfterConnectMs;
    try {
      for (let offset = 0; offset < reads; offset += readsPerConnection) {
        const connecting = performance.now();
        const session = await phone.connect(phone.token);
        connectLatency.push(performance.now() - connecting);
        const connectionDeadline = setTimeout(() => session.shutdown(), 5_000);
        try {
          for (let index = 0; index < readsPerConnection; index++) {
            const sent = performance.now();
            const response = await http(session, "GET", snapshotPath, { token: phone.token });
            assert.equal(response.status, 200, response.body.toString());
            const { cursor, ...body } = json(response);
            const received = performance.now();
            readLatency.push(received - sent);
            firstReadAfterConnectMs ??= received - connecting;
            assert.match(cursor, /^[\w-]+:\d+$/);
            checkSnapshot(body);
          }
        } finally {
          clearTimeout(connectionDeadline);
          session.shutdown();
        }
      }
      elapsedMs = performance.now() - started;
    } finally {
      sampling = false;
      await sampler;
    }
    await collect();
    await assertDeviceState(phone, true);
    return {
      reads: readLatency.length, connections: connectLatency.length, elapsedMs,
      readsPerSecond: reads * 1000 / elapsedMs,
      readLatencyMs: latency(readLatency), connectLatencyMs: latency(connectLatency),
      firstConnectMs: connectLatency[0], firstReadAfterConnectMs,
      ...(connectLatency.length > 1 ? { reconnectLatencyMs: latency(connectLatency.slice(1)) } : {}),
      rss: {
        samples, maxSampleGapMs, peak, peakWithDriverRssBytes,
        withinBackendBudget: peak.bytes <= backendBudgetBytes,
      },
    };
  } finally {
    await closeFixtures(cleanup);
  }
}

async function closeFixtures(cleanup) {
  const failures = [];
  for (const close of cleanup.reverse()) {
    try {
      await close();
    } catch (error) {
      failures.push(error);
    }
  }
  if (failures.length) throw new AggregateError(failures, "mobile benchmark fixture cleanup failed");
}

const loadAtStart = loadavg();
const pairs = [];
const reference = values["rust-before"] ? "before" : "node";
for (let index = 0; index < runs; index++) {
  const template = await mkdtemp(join(tmpdir(), "omb-mobile-rss-seed-"));
  try {
    await promisify(execFile)(process.execPath, [seed, template, "seed-http", randomUUID(), String(tasks - 2)], {
      env: { HOME: template, OMB_DATA_DIR: template, OMB_THREAD_ROWS: "off" }, timeout: 15_000,
    });
    let expected;
    const pair = { order: index % 2 === 0 ? [reference, "rust"] : ["rust", reference] };
    for (const kind of pair.order) {
      pair[kind] = await benchmark(kind, template, (body) => {
        assert.ok(body.bots[0]?.messages.some((row) => row.text === "Persisted reply"));
        assert.equal(body.bots[0].tasks.length, tasks);
        expected ??= body;
        assert.deepEqual(body, expected);
      });
    }
    pairs.push(pair);
  } finally {
    await removeTempDir(template);
  }
}
console.log(JSON.stringify({
  workload: "Paired reference phone snapshot reads over direct Noise",
  reference, rustBuild: values.default ? "default" : "contract-fixture", tasks, pairedDevices, pairing: values.pairing,
  referenceRevision, platform: platform(), arch: arch(), release: release(), node: process.version,
  logicalCores: cpus().length, physicalMemoryBytes: totalmem(), loadAtStart, loadAtEnd: loadavg(),
  readsPerConnection, backendBudgetBytes, sampleIntervalMs, pairs,
}, null, 2));
