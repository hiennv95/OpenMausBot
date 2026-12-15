import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { removeTempDir, waitForExit } from "../../../server/testing/cleanup.ts";

assert.equal(process.platform, "darwin", "This workload uses macOS time -l to report peak RSS");
const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../target/release/omb-backend", import.meta.url));
const picture = `data:image/png;base64,${Buffer.concat([
  Buffer.from("89504e470d0a1a0a", "hex"), Buffer.alloc(1160, 0x61),
]).toString("base64")}`;
const teams = Array.from({ length: 1000 }, (_, i) => {
  const slug = `sample-${i}`;
  return { slug, name: slug, summary: "Offline fixture", category: "Tests",
    manifest: `teams/${slug}/team.mausteam.json`, readme: `teams/${slug}/README.md`,
    members: 1, skills: [], avatars: [{ key: "guide", name: "Guide", color: "blue", picture }] };
});
const catalog = JSON.stringify({ format: "openmaus.catalog", version: 1, teams });
const expected = teams.map((team) => ({ ...team, requires: { apps: [] } }));
const previews = teams.slice(0, 2).map(({ slug, manifest }) => ({
  slug, manifest, wire: { format: "openmaus.team", version: 2, team: {
    name: slug, members: Array.from({ length: 200 }, (_, i) => ({
      key: `member-${i}`, name: `Member ${i}`, title: "", description: "x".repeat(4_000), appearance: { color: "cyan" },
    })),
  } },
}));
const root = await mkdtemp(join(tmpdir(), "omb-catalog-rss-"));
let timed;
let daemon;
try {
  const path = join(root, "catalog.json");
  await writeFile(join(root, "environment-id"), randomUUID());
  await writeFile(path, catalog);
  for (const { slug, manifest, wire } of previews) {
    await mkdir(join(root, "teams", slug), { recursive: true });
    await writeFile(join(root, manifest), JSON.stringify(wire));
  }
  timed = spawn("/usr/bin/time", ["-l", binary], {
    detached: true,
    env: { HOME: root, OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", OMB_COMMUNITY_CATALOG: path },
    stdio: ["ignore", "pipe", "pipe"],
  });
  const errors = [];
  timed.stderr.setEncoding("utf8").on("data", (chunk) => errors.push(chunk));
  const exited = once(timed, "close");
  const lines = createInterface({ input: timed.stdout });
  const [ready] = await Promise.race([
    once(lines, "line", { signal: AbortSignal.timeout(5_000) }),
    exited.then(() => assert.fail(errors.join(""))),
  ]);
  assert.match(ready, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const base = ready.split(" ").at(-1);
  const request = async (path) => {
    const response = await fetch(base + path, { signal: AbortSignal.timeout(5_000) });
    assert.equal(response.status, 200);
    return response.json();
  };
  daemon = (await request("/api/health")).pid;
  assert.ok(Number.isSafeInteger(daemon) && daemon > 0);
  await Promise.all(Array.from({ length: 4 }, async () => {
    for (let i = 0; i < 20; i++) {
      const observed = await request("/api/team-library/catalog");
      assert.deepEqual(observed.teams, expected);
    }
  }));
  await Promise.all(previews.map(async ({ slug, wire }) => {
    assert.deepEqual(await request(`/api/team-library/teams/${slug}`), wire);
  }));
  process.kill(daemon, "SIGTERM");
  daemon = undefined;
  const [code] = await exited;
  const metrics = errors.join("");
  assert.equal(code, 0, metrics);
  const peakRssBytes = Number(/^\s*(\d+)\s+maximum resident set size$/m.exec(metrics)?.[1]);
  assert.ok(Number.isSafeInteger(peakRssBytes) && peakRssBytes > 0, metrics);
  console.log(JSON.stringify({
    templates: teams.length, inputBytes: Buffer.byteLength(catalog), concurrentReaders: 4, catalogRequests: 80,
    concurrentPreviews: previews.length, previewInputBytes: previews.map(({ wire }) => Buffer.byteLength(JSON.stringify(wire))), peakRssBytes,
  }));
} finally {
  await closeCatalog();
}

async function closeCatalog() {
  try {
    if (timed?.pid && timed.exitCode === null && timed.signalCode === null) {
      try {
        process.kill(daemon ?? -timed.pid, "SIGTERM");
      } catch (error) {
        if (error.code !== "ESRCH") throw error;
      }
    }
  } finally {
    await waitForExit(timed);
    await removeTempDir(root);
  }
}
