import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { access, cp, mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { waitFor } from "../companion/test/e2e/wait.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../scripts/control-omb.ts";
import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";
import { freePortBlock } from "../server/testing/ports.ts";
import { upstreamPath } from "./upstream-source.mjs";

const binary = process.env.OMB_RUST_CONTRACT_BIN ?? fileURLToPath(
  new URL("../backend/rust/target/contract-fixture/release/omb-backend", import.meta.url),
);
const publishedArchive = process.env.OMB_PUBLISHED_NODE_ARCHIVE;

test(`${publishedArchive ? "Published Node 0.1.213" : "Pinned packaged Node"} can resume and write the workspace after Rust writes`, { timeout: 300_000 }, async (t) => {
  const source = upstreamPath(".");
  const scratch = await mkdtemp(join(tmpdir(), "omb-packaged-switchback-"));
  const data = join(scratch, "workspace");
  const bundle = join(scratch, "dist-server");
  let child;
  const stop = async () => {
    await waitForExit(child, { signal: "SIGTERM" });
    assert.equal(child.exitCode, 0);
    await assert.rejects(access(join(data, "openmausbot-server.lease")), { code: "ENOENT" });
  };
  t.after(async () => {
    await waitForExit(child, { signal: "SIGTERM" });
    await removeTempDir(scratch);
  });
  await mkdir(join(data, "tmp"), { recursive: true });
  if (publishedArchive) {
    const archive = resolve(publishedArchive);
    const digest = createHash("sha256").update(await readFile(archive)).digest("hex");
    assert.equal(digest, "717b354fa3b2889c54e6235779eb6f02da593f428ff32a70886b63d6425f3d9a");
    execFileSync("tar", ["-xf", archive, "-C", scratch, "--strip-components=1",
      "--exclude=package/dist-server/enterprise", "package/dist-server"]);
    t.diagnostic(`Published Node archive SHA-256 ${digest}`);
  } else {
    const build = { cwd: source, stdio: ["ignore", 2, 2], timeout: 180_000 };
    execFileSync("pnpm", ["--filter", ".", "install", "--frozen-lockfile", "--ignore-scripts"], build);
    execFileSync("pnpm", ["run", "build:server"], build);
    await cp(upstreamPath("dist-server"), bundle, { recursive: true });
  }
  await assert.rejects(access(join(bundle, "enterprise")), { code: "ENOENT" });
  const seed = JSON.parse(execFileSync(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), data, "seed-http", randomUUID(),
  ], { env: { HOME: data, OMB_DATA_DIR: data, OMB_THREAD_ROWS: "off" }, encoding: "utf8" }).trim().split("\n").at(-1));
  assert.equal(JSON.parse(await readFile(join(data, "data-format.json"), "utf8")).format, 3);
  await writeFile(join(data, "environment-id"), randomUUID());

  const token = randomBytes(32).toString("base64url");
  const entry = join(bundle, "index.js");
  const digest = createHash("sha256").update(await readFile(entry)).digest("hex");
  const launch = async (rust = false) => {
    const port = await freePortBlock([0, 1]);
    const env = verificationServerEnvironment({
      OMB_TEST_DESKTOP_OWNER_TOKEN: token, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
    }, data, port);
    const stdio = [rust ? "pipe" : "ignore", 2, 2];
    child = rust
      ? spawn(binary, [], { cwd: scratch, stdio, env: {
        OMB_DESKTOP_PARENT: "1", OMB_PORT: String(port), OMB_DATA_DIR: data, OMB_CONTRACT_TASK_WRITES: "1",
      } })
      : spawn(process.execPath, [...verificationServerArgs(env, source).slice(0, -1), entry], { cwd: scratch, stdio, env });
    if (rust) child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token }) + "\n");
    const base = `http://127.0.0.1:${port}`;
    await waitFor(async () => {
      assert.equal(child.exitCode, null, "server exited before readiness");
      const health = await fetch(base + "/api/health", { signal: AbortSignal.timeout(1_000) })
        .then((response) => response.json()).catch(() => null);
      return health?.app === "openmausbot" && health.pid === child.pid;
    }, 15_000);
    return base;
  };
  const request = async (base, path, body) => {
    const response = await fetch(base + path, {
      method: body ? "POST" : "GET",
      headers: { origin: base, "x-openmausbot-desktop-owner": token, "content-type": "application/json" },
      body: body && JSON.stringify(body),
      signal: AbortSignal.timeout(5_000),
    });
    return { status: response.status, body: await response.json() };
  };
  const post = (base, title, sendId) => request(base, `/api/bots/${seed.bot}/tasks`, {
    title, sendId, select: false, approvalMode: "ask",
  });
  const observe = async (base, tasks) => {
    const snapshot = await request(base, "/api/bots?messages=20&tail=20");
    assert.equal(snapshot.status, 200);
    const bot = snapshot.body.bots.find(({ id }) => id === seed.bot);
    assert.equal(bot.threadId, seed.active);
    assert.deepEqual(bot.messages.map(({ text }) => text), ["Persisted request", "Persisted reply"]);
    assert.deepEqual(bot.tasks.slice(0, tasks.length).map(({ threadId, title }) => ({ threadId, title })),
      tasks.map(({ threadId, title }) => ({ threadId, title })));
  };

  const before = await launch();
  const edition = await request(before, "/api/edition");
  assert.equal(edition.status, 200);
  assert.equal(edition.body.edition, "oss");
  const nodeWrite = await post(before, "Node before cutover", randomUUID());
  assert.equal(nodeWrite.status, 201);
  await stop();

  const rust = await launch(true);
  await observe(rust, [nodeWrite.body.task]);
  const receipt = randomUUID();
  const rustWrite = await post(rust, "Rust before switchback", receipt);
  assert.equal(rustWrite.status, 201);
  await stop();

  const reopened = await launch();
  await observe(reopened, [rustWrite.body.task, nodeWrite.body.task]);
  const retried = await post(reopened, "Ignored on retry", receipt);
  assert.equal(retried.status, 200);
  assert.deepEqual(retried.body.task, rustWrite.body.task);
  const resumed = await post(reopened, "Node after switchback", randomUUID());
  assert.equal(resumed.status, 201);
  await observe(reopened, [resumed.body.task, rustWrite.body.task, nodeWrite.body.task]);
  await stop();

  await observe(await launch(true), [resumed.body.task, rustWrite.body.task, nodeWrite.body.task]);
  await stop();
  assert.equal(createHash("sha256").update(await readFile(entry)).digest("hex"), digest);
  t.diagnostic(`Packaged Node server index.js SHA-256 ${digest}`);
});
