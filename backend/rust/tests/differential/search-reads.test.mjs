import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const WORKSPACE_FILES = [
  "data-format.json", "bots.json", "groups.json", "messages.db", "messages.db-wal", "registry.db", "registry.db-wal",
];
const EMPTY_FILE = createHash("sha256").digest("hex");

async function digests(dir) {
  const result = {};
  for (const name of WORKSPACE_FILES) {
    result[name] = await readFile(join(dir, name)).then(
      (bytes) => createHash("sha256").update(bytes).digest("hex"),
      (error) => {
        if (error.code === "ENOENT") return null;
        throw error;
      },
    );
  }
  return result;
}

async function startRust(t, dir, owner) {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1" } });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  const [line] = await once(stdout, "line", { signal: AbortSignal.timeout(10_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const rust = { child, url: line.split(" ").at(-1) };
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  await waitFor(async () => (await get(rust, "/api/auth/session", {
    origin: rust.url, "sec-fetch-site": "same-origin", [ownerHeader]: owner,
  })).status === 200, 3_000);
  return rust;
}

async function get(server, path, headers) {
  const response = await fetch(server.url + path, { headers, signal: AbortSignal.timeout(10_000) });
  const payload = await response.text();
  return { status: response.status, body: payload ? JSON.parse(payload) : null };
}

const search = (params) => `/api/search?${new URLSearchParams(params)}`;

test("the default backend answers conversation search exactly as pinned Node does", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-search-reads-"));
  t.after(() => removeTempDir(root));
  const { stdout } = await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-search", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  const seeded = JSON.parse(stdout.trim().split("\n").at(-1)).search;
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const desktop = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  const node = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
    copyVerificationWorkspace(root, copy);
  });
  t.after(() => node.close());
  const reference = { url: node.info.url };
  const before = await digests(root);
  const rust = await startRust(t, root, owner);

  const queries = [
    "needle", "quick", "QUICK", "qui", "brown fox", "\"quoted\"", "50%", "off_now", "o_f", "_", "%", "\\", "\"", ")", "*",
    "term*", "AND", "fox AND dog", "fox OR dog", "NEAR(x y)", "東京", "天気", "검색", "straße", "STRASSE", "école",
    "istanbul", "i̇stanbul", "οδυσσευς", "ΟΔΥΣΣΕΥΣ", "🐁", "mouse 🐭", "kelvin", "", "   ", "spaced needle", "spaced   needle",
    "needle\tend", "needle in the middle", "x".repeat(4000), "needle ".repeat(500), "zzzz-no-match", "WebSearch", "websearch",
    "output", "screen needle", "Search Helper", "room", "branch needle", "branch needle original", "bulk", " needle﻿",
  ];
  const paths = [
    ...queries.map((q) => search({ q })),
    ...["0", "1", "2", "2.5", "99.5", "100", "101", "abc", "", " 5 ", "0x10", "-1", "Infinity", "1e1"]
      .map((limit) => search({ q: "needle", limit })),
    ...[seeded.main, seeded.second, seeded.room, seeded.roomThread, ` ${seeded.second} `, "", "   ", "unknown-thread"]
      .flatMap((threadId) => [search({ q: "needle", threadId }), search({ q: "", threadId })]),
    search({ q: "bulk", threadId: seeded.second, limit: "101" }),
    "/api/search", "/api/search?q=needle&q=quick&limit=3&limit=50", "/api/search?q=%E0%A4%A&limit=5", "/api/search?q=+needle+",
    "/api/search?Q=needle", "/api/search?q=%25", "/api/search?q=%5F",
  ];
  let nonEmpty = 0;
  const seen = { offPath: false, group: false, from: false, task: false };
  for (const path of paths) {
    const [ours, theirs] = [await get(rust, path, desktop), await get(reference, path, desktop)];
    assert.deepEqual(ours, theirs, path);
    for (const hit of theirs.body?.hits ?? []) {
      seen.offPath ||= hit.onActivePath === false;
      seen.group ||= "groupId" in hit;
      seen.from ||= "from" in hit;
      seen.task ||= "task" in hit;
    }
    if (theirs.body?.hits?.length) nonEmpty++;
  }
  assert.ok(nonEmpty >= 30, `only ${nonEmpty} queries found anything`);
  assert.deepEqual(seen, { offPath: true, group: true, from: true, task: true });

  for (const [headers, refused] of [
    [{}, false],
    [{ "sec-fetch-site": "same-origin" }, true],
    [{ "sec-fetch-site": "same-origin", [ownerHeader]: "wrong-owner-token" }, true],
    [{ "sec-fetch-site": "cross-site", origin: "https://example.com", [ownerHeader]: owner }, true],
    [{ origin: "https://example.com" }, true],
  ]) {
    const path = search({ q: "needle" });
    const [ours, theirs] = [await get(rust, path, headers), await get(reference, path, headers)];
    assert.equal(theirs.status !== 200, refused, JSON.stringify(headers));
    assert.deepEqual(ours, theirs, JSON.stringify(headers));
  }

  await waitForExit(rust.child, { signal: "SIGTERM" });
  assert.equal(rust.child.exitCode, 0);
  const after = await digests(root);
  for (const name of WORKSPACE_FILES) {
    const initializedWal = name.endsWith("-wal") && before[name] === null && after[name] === EMPTY_FILE;
    assert.ok(initializedWal || before[name] === after[name], `${name} changed while Rust only searched it`);
  }
});
