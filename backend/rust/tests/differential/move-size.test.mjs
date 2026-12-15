import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, symlink, writeFile } from "node:fs/promises";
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

async function copyFixtureFiles(root, bot, task) {
  const files = new Map([
    [`workspaces/${bot}/project/file.txt`, "portable"],
    [`task-workspaces/${bot}/${task}/out.txt`, "ok"],
    [`workspaces/${bot}/memory/note.md`, "carried separately"],
    [`workspaces/${bot}/MEMORY.md`, "carried separately"],
    [`task-workspaces/${bot}/${task}/.claude/skills/local.md`, "carried separately"],
    [`workspaces/${bot}/nested/.openmausbot-secrets/test.txt`, "fixture secret"],
    [`workspaces/${bot}/project/node_modules/dependency/index.js`, "dependency"],
    [`workspaces/${bot}/project/CON.txt`, "reserved name"],
    [`task-workspaces/${bot}/invalid folder/out.txt`, "invalid thread folder"],
    [`task-workspaces/${bot}/file.txt`, "outside thread folder"],
  ]);
  for (const [path, content] of files) {
    await mkdir(join(root, path, ".."), { recursive: true });
    await writeFile(join(root, path), content);
  }
  await symlink(join(root, "bots.json"), join(root, "workspaces", bot, "linked.txt"));
}

async function request(origin, path, options = {}) {
  const response = await fetch(origin + path, { ...options, signal: AbortSignal.timeout(10_000) });
  const body = await response.text();
  return { status: response.status, body: body ? JSON.parse(body) : null };
}

test("the desktop owner can estimate the same bot files and transcript rows in Rust and pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-move-size-fixture-"));
  let node;
  let rust;
  let lines;
  t.after(async () => {
    await waitForExit(rust, { signal: "SIGTERM" });
    lines?.close();
    await node?.close();
    await removeTempDir(root);
  });
  const { stdout } = await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-search", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  const seeded = JSON.parse(stdout.trim().split("\n").at(-1)).search;
  const [bot] = JSON.parse(await readFile(join(root, "bots.json"), "utf8"));
  await writeFile(join(root, "environment-id"), randomUUID());
  await copyFixtureFiles(root, bot.id, seeded.second);
  const owner = randomBytes(32).toString("base64url");
  node = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
    copyVerificationWorkspace(root, copy);
  });
  await copyFixtureFiles(node.info.dataDir, bot.id, seeded.second);
  rust = spawn(binary, [], {
    stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" },
  });
  rust.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  lines = createInterface({ input: rust.stdout });
  const [line] = await once(lines, "line", { signal: AbortSignal.timeout(10_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const rustOrigin = line.split(" ").at(-1);
  const ownerHeaders = (origin) => ({ origin, [ownerHeader]: owner });
  await waitFor(async () => (await request(rustOrigin, "/api/auth/session", { headers: ownerHeaders(rustOrigin) })).status === 200, 3_000);

  const path = `/api/bot-moves/${bot.id}/size`;
  const reference = await request(node.info.url, path, { headers: ownerHeaders(node.info.url) });
  assert.equal(reference.status, 200, JSON.stringify(reference));
  assert.ok(reference.body.conversations >= 2);
  assert.ok(reference.body.rows >= reference.body.conversations);
  assert.equal(reference.body.files, 2);
  assert.equal(reference.body.bytes, 10);
  for (const [method, target, status] of [
    ["GET", path, 200],
    ["POST", path, 405],
    ["GET", "/api/bot-moves/unknown-bot/size", 404],
  ]) {
    const theirs = await request(node.info.url, target, { method, headers: ownerHeaders(node.info.url) });
    assert.equal(theirs.status, status);
    assert.deepEqual(await request(rustOrigin, target, { method, headers: ownerHeaders(rustOrigin) }), theirs);
  }
  for (const origin of [node.info.url, rustOrigin]) {
    assert.equal((await request(origin, path)).status, 403);
    const renderer = { ...ownerHeaders(origin), "sec-fetch-site": "same-origin" };
    assert.equal((await request(origin, path, { headers: renderer })).status, 403);
  }
  assert.equal((await request(rustOrigin, path, { headers: { ...ownerHeaders(rustOrigin), origin: "https://example.invalid" } })).status, 403);
});
