import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { arch, platform, release, tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { importUpstream, launchVerificationServer, upstreamPath } from "../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../server/testing/cleanup.ts";

const [
  { parsePackageDocument },
  { writeShareFolder },
] = await Promise.all([
  importUpstream("shared/package-format.ts"),
  importUpstream("shared/share-folder.ts"),
]);

const folder = process.argv.includes("--folder");
const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL(
  folder ? "../target/contract-fixture/release/omb-backend" : "../target/release/omb-backend", import.meta.url,
));
const source = JSON.parse(await readFile(upstreamPath("shared/package-fixtures/full-team.v2.json")));
const exported = writeShareFolder(parsePackageDocument(source), "department");
const files = Object.fromEntries(Object.entries(exported).map(([path, value]) => [
  "exported/" + path, typeof value === "string" ? value : "data:image/png;base64," + Buffer.from(value).toString("base64"),
]));
const observations = 1_000;
const warmup = 50;
const root = await mkdtemp(join(tmpdir(), "omb-botmrr-bench-"));
const packageDir = join(root, "package");
const body = JSON.stringify(folder ? { path: packageDir } : { files });
const owner = folder ? randomBytes(32).toString("base64url") : null;
const headers = { "content-type": "application/json", ...(owner && { "x-openmausbot-desktop-owner": owner }) };
const request = async (url) => {
  const response = await fetch(url + "/api/share/import?preview=1", {
    method: "POST", headers, body, signal: AbortSignal.timeout(5_000),
  });
  assert.equal(response.status, 200);
  return response.json();
};

let upstream, child, stdout;
try {
  if (folder) {
    const seed = upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs");
    execFileSync(process.execPath, [seed, root, "seed-http", randomUUID()], {
      env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH },
      timeout: 15_000,
    });
    for (const [path, data] of Object.entries(exported)) {
      const file = join(packageDir, path);
      await mkdir(dirname(file), { recursive: true });
      await writeFile(file, data);
    }
  }
  upstream = await launchVerificationServer(owner ? { OMB_TEST_DESKTOP_OWNER_TOKEN: owner } : {});
  await writeFile(join(root, "environment-id"), randomUUID());
  child = spawn(binary, [], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", ...(folder && { OMB_CONTRACT_TASK_WRITES: "1" }) },
    stdio: [folder ? "pipe" : "ignore", "pipe", "inherit"],
  });
  if (owner) child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  stdout = createInterface({ input: child.stdout });
  const ready = once(stdout, "line", { signal: AbortSignal.timeout(5_000) });
  const [line] = await Promise.race([ready, once(child, "exit").then(() => assert.fail("Rust exited during startup"))]);
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const servers = { node: upstream.info.url, rust: line.split(" ").at(-1) };
  const expected = await request(servers.node);
  const results = { node: [], rust: [] };
  for (let index = 0; index < warmup + observations; index++) {
    for (const server of index % 2 ? ["rust", "node"] : ["node", "rust"]) {
      const start = performance.now();
      const observed = await request(servers[server]);
      const elapsed = performance.now() - start;
      assert.deepEqual(observed, expected);
      if (index >= warmup) results[server].push(elapsed);
    }
  }
  const summarize = (samples) => {
    samples.sort((a, b) => a - b);
    const p = (fraction) => samples[Math.ceil(fraction * observations) - 1];
    return { p50Ms: p(0.5), p95Ms: p(0.95), p99Ms: p(0.99), maxMs: p(1) };
  };
  const inputBytes = folder
    ? Object.values(exported).reduce((bytes, data) => bytes + Buffer.byteLength(data), 0)
    : Buffer.byteLength(body);
  console.log(JSON.stringify({
    platform: platform(), arch: arch(), release: release(), nodeVersion: process.version,
    source: folder ? "folder" : "upload", inputBytes, observations, warmup,
    node: summarize(results.node), rust: summarize(results.rust),
  }));
} finally {
  stdout?.close();
  try {
    await Promise.all([upstream?.close(), waitForExit(child, { signal: "SIGTERM" })]);
  } finally {
    await removeTempDir(root);
  }
}
