import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readdir, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import assert from "node:assert/strict";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const run = promisify(execFile);
const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
// macOS Seatbelt profile language (sandbox-exec, verified on macOS 27.2.1): loopback stays reachable, every other
// outbound connection is refused by the kernel.
const LOOPBACK_ONLY = `(version 1)
(allow default)
(deny network-outbound)
(allow network-outbound (remote ip "localhost:*"))
(allow network-outbound (remote unix-socket))`;

async function outboundRefused(host) {
  const probe = `require("node:net").connect({ host: ${JSON.stringify(host)}, port: 443 })
    .on("connect", () => process.exit(0)).on("error", (error) => { console.log(error.code); process.exit(3); });`;
  return run("sandbox-exec", ["-p", LOOPBACK_ONLY, process.execPath, "-e", probe], { timeout: 15_000 }).then(
    () => false,
    (error) => {
      assert.equal(error.code, 3, error.stderr);
      return /EPERM|EACCES/.test(error.stdout);
    },
  );
}

test("the default backend refuses hosted workspace settings before opening local authority", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-hosted-authority-"));
  t.after(() => removeTempDir(root));
  for (const [setting, value] of [
    ["OMB_ADMIN_URL", "https://hosted.example.invalid"],
    ["OMB_ADMIN_WORKSPACE", "fixture"],
    ["OMB_ADMIN_MEMBERSHIP", "portal"],
    ["OMB_ADMIN_MEMBERSHIP", "local"],
    ["OMB_ADMIN_URL", ""],
  ]) {
    await assert.rejects(run(binary, [], {
      env: { OMB_DATA_DIR: root, [setting]: value },
      timeout: 3_000,
    }), (error) => {
      assert.equal(error.code, 1);
      assert.equal(error.stdout, "");
      assert.match(error.stderr, new RegExp(`${setting} requires a hosted workspace authority`));
      return true;
    });
    assert.deepEqual(await readdir(root), []);
  }
});

test("the default backend serves a workspace with every non-loopback connection refused", {
  skip: process.platform !== "darwin", timeout: 90_000,
}, async (t) => {
  assert.equal(await outboundRefused("1.1.1.1"), true, "the sandbox must refuse a direct outbound connection");

  const root = await mkdtemp(join(tmpdir(), "omb-hosted-independence-"));
  t.after(() => removeTempDir(root));
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-http", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 15_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");

  const child = spawn("sandbox-exec", ["-p", LOOPBACK_ONLY, binary], {
    stdio: ["pipe", "pipe", "pipe"], env: { HOME: root, OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", PATH: "/usr/bin:/bin" },
  });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  let stderr = "";
  child.stderr.on("data", (chunk) => { stderr += chunk; });
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  const [line] = await once(stdout, "line", { signal: AbortSignal.timeout(10_000) });
  const url = line.split(" ").at(-1);
  assert.match(url, /^http:\/\/127\.0\.0\.1:\d+$/);
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");

  const desktop = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  const get = (path) => fetch(url + path, { headers: desktop, signal: AbortSignal.timeout(3_000) });
  await waitFor(async () => (await get("/api/auth/session")).status === 200, 5_000);
  for (const path of ["/api/health", "/api/edition", "/api/bots?messages=50"]) {
    const response = await get(path);
    const body = await response.text();
    assert.equal(response.status, 200, `${path}: ${body}`);
  }
  const { bots } = await (await get("/api/bots?messages=50")).json();
  assert.ok(bots.length > 0);
  const thread = await get(`/api/threads/${bots[0].threadId}/messages`);
  assert.equal(thread.status, 200);

  await waitForExit(child, { signal: "SIGTERM" });
  assert.equal(child.exitCode, 0, stderr);
  assert.doesNotMatch(stderr, /denied|EPERM|network/i);
});
