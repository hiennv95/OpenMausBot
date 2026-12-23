import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readdir, readFile, writeFile } from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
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

async function tree(dir, prefix = "") {
  const result = {};
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const name = prefix + entry.name;
    if (entry.isDirectory()) Object.assign(result, await tree(join(dir, entry.name), `${name}/`));
    else if (entry.isFile()) result[name] = createHash("sha256").update(await readFile(join(dir, entry.name))).digest("hex");
  }
  return result;
}

async function request(server, method, path, headers, body) {
  const response = await fetch(server.url + path, {
    method, headers: body === undefined ? headers : { ...headers, "content-type": "application/json" },
    ...(body === undefined ? {} : { body }), signal: AbortSignal.timeout(10_000),
  });
  const text = await response.text();
  return {
    status: response.status,
    type: response.headers.get("content-type"),
    cache: response.headers.get("cache-control"),
    allow: response.headers.get("allow"),
    text,
  };
}

async function fixture(t, nodeEnv = {}) {
  const root = await mkdtemp(join(tmpdir(), "omb-admin-routes-"));
  t.after(() => removeTempDir(root));
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-search", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  let nodeDir;
  const node = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", ...nodeEnv,
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
    nodeDir = copy;
    copyVerificationWorkspace(root, copy);
  });
  t.after(() => node.close());

  const child = spawn(binary, [], {
    stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", ...nodeEnv },
  });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  const [line] = await once(stdout, "line", { signal: AbortSignal.timeout(10_000) });
  assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  const rust = { child, url: line.split(" ").at(-1), root };
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const same = { origin: rust.url, "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  await waitFor(async () => (await request(rust, "GET", "/api/auth/session", same)).status === 200, 3_000);
  return { root, owner, node: { url: node.info.url, dir: nodeDir }, rust };
}

const callers = (owner) => [
  ["owner", { "sec-fetch-site": "same-origin", [ownerHeader]: owner }],
  ["no browser headers", {}],
  ["same-origin without owner", { "sec-fetch-site": "same-origin" }],
  ["wrong owner token", { "sec-fetch-site": "same-origin", [ownerHeader]: "wrong-owner-token" }],
  ["cross-site with owner", { "sec-fetch-site": "cross-site", origin: "https://example.com", [ownerHeader]: owner }],
  ["foreign origin", { origin: "https://example.com" }],
];

function assertNoLeak(label, answer, { root, owner }) {
  for (const secret of [root, homedir(), owner]) assert.ok(!answer.text.includes(secret), `${label} leaks ${secret}`);
}

async function compare(t, cases, env) {
  const { root, owner, node, rust } = await fixture(t, env);
  const statuses = new Set();
  for (const [method, path, body] of cases) {
    for (const [who, headers] of callers(owner)) {
      const label = `${method} ${path} ${body ?? ""} as ${who}`;
      const ours = await request(rust, method, path, headers, body);
      const theirs = await request(node, method, path, headers, body);
      assert.deepEqual(ours, theirs, label);
      assertNoLeak(label, ours, { root, owner });
      statuses.add(`${method} ${path} ${ours.status}`);
    }
  }
  return { statuses, root, owner, node, rust };
}

test("the default backend answers cache administration exactly as pinned Node does", { skip: process.platform === "win32", timeout: 180_000 }, async (t) => {
  const cases = [
    ["GET", "/api/caches"],
    ["GET", "/api/caches?x=1"],
    ["HEAD", "/api/caches"],
    ["POST", "/api/caches"],
    ["POST", "/api/caches/clear", "{}"],
    ["POST", "/api/caches/clear", JSON.stringify({ dryRun: false, scope: "tools" })],
    ["POST", "/api/caches/clear", "not json"],
    ["GET", "/api/caches/clear"],
    ["DELETE", "/api/caches/clear"],
    ["PUT", "/api/caches", "{}"],
    
  ];
  const before = {};
  for (const [env, label] of [[{}, "standalone"], [{ OMB_CLOUD_ROLE: "home", OMB_CACHE_SWEEP: "1" }, "cache switch set"]]) {
    await t.test(label, async (t) => {
      const { root, node, rust, statuses } = await compare(t, cases, env);
      assert.ok([...statuses].every((entry) => !entry.endsWith(" 200")), `a cache route answered 200 in a standalone server: ${[...statuses]}`);
      before.root = await tree(root);
      assert.deepEqual(await tree(node.dir).then((files) => Object.keys(files).filter((name) => /cache/i.test(name))), []);
      assert.deepEqual(Object.keys(before.root).filter((name) => /cache/i.test(name)), []);
      await waitForExit(rust.child, { signal: "SIGTERM" });
    });
  }
});

test("the default backend answers announcements exactly as pinned Node does", { skip: process.platform === "win32", timeout: 180_000 }, async (t) => {
  const cases = [
    ["GET", "/api/announcements"],
    ["GET", "/api/announcements?x=1"],
    ["HEAD", "/api/announcements"],
    ["POST", "/api/announcements", "{}"],
    ["PUT", "/api/announcements", "{}"],
    ["DELETE", "/api/announcements"],
  ];
  const { statuses, root, node, rust } = await compare(t, cases, { OMB_DISABLE_ANNOUNCEMENTS: "1" });
  assert.ok(statuses.has("GET /api/announcements 200") && statuses.has("POST /api/announcements 405"), [...statuses].join());
  await waitForExit(rust.child, { signal: "SIGTERM" });
  for (const dir of [root, node.dir]) {
    assert.deepEqual(Object.keys(await tree(dir)).filter((name) => name.startsWith("providers/announcements")), [], dir);
  }
});
