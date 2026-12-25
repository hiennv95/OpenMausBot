import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync } from "node:fs";
import { copyFile, mkdtemp, writeFile } from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
export const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);

export const VAULT_FILES = ["logins.json.enc", "logins-key", "member-secrets.json.enc", "command-allowlist.json"];

export async function request(server, method, path, headers, body) {
  const response = await fetch(server.url + path, {
    method, headers: body === undefined ? headers : { ...headers, "content-type": "application/json" },
    ...(body === undefined ? {} : { body }), signal: AbortSignal.timeout(10_000),
  });
  const text = await response.text();
  return {
    status: response.status,
    type: response.headers.get("content-type"),
    cache: response.headers.get("cache-control"),
    text,
  };
}

/** A seeded workspace, then pinned Node and the Rust backend each serving their own copy of it. `files` are copied
 * into both copies after seeding. */
export async function fixture(t, { files = {}, from, seed } = {}) {
  const root = await mkdtemp(join(tmpdir(), "omb-d1-"));
  t.after(() => removeTempDir(root));
  let seeded = null;
  if (from) {
    copyVerificationWorkspace(from, root);
    for (const name of [...VAULT_FILES, "config.json", "environment-id"]) await copyFile(join(from, name), join(root, name)).catch(() => {});
  } else if (seed) {
    const { stdout } = await run(process.execPath, [seed, root], {
      env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
    });
    seeded = JSON.parse(stdout.trim().split("\n").at(-1));
    await writeFile(join(root, "environment-id"), randomUUID());
  } else {
    await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-search", randomUUID()], {
      env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
    });
    await writeFile(join(root, "environment-id"), randomUUID());
  }
  for (const [name, content] of Object.entries(files)) await writeFile(join(root, name), content, { mode: 0o600 });
  const owner = randomBytes(32).toString("base64url");
  let nodeDir;
  const node = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
    nodeDir = copy;
    copyVerificationWorkspace(root, copy);
    for (const name of [...VAULT_FILES, "config.json"]) {
      try {
        copyFileSync(join(root, name), join(copy, name));
      } catch (error) {
        if (error.code !== "ENOENT") throw error;
      }
    }
  });
  t.after(() => node.close());

  const child = spawn(binary, [], {
    stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", HOME: root },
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
  return { root, owner, seeded, node: { url: node.info.url, dir: nodeDir, close: () => node.close() }, rust };
}

export const callers = (owner) => [
  ["owner", { "sec-fetch-site": "same-origin", [ownerHeader]: owner }],
  ["no browser headers", {}],
  ["same-origin without owner", { "sec-fetch-site": "same-origin" }],
  ["wrong owner token", { "sec-fetch-site": "same-origin", [ownerHeader]: "wrong-owner-token" }],
  ["cross-site with owner", { "sec-fetch-site": "cross-site", origin: "https://example.com", [ownerHeader]: owner }],
  ["foreign origin", { origin: "https://example.com" }],
];

/** Security invariant: no answer carries a saved value, the owner token or a machine path. */
export function assertNoLeak(label, text, { root, owner, values = [] }) {
  for (const secret of [root, homedir(), owner, ...values]) assert.ok(!text.includes(secret), `${label} leaks a value`);
}

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
const TIME_KEYS = new Set(["createdAt", "updatedAt", "savedAt", "lastUsedAt", "connectedAt", "checkedAt"]);

/** Ids and times differ between two servers doing the same thing: each id becomes its order of first sight. */
export function normalize(text, ids = new Map()) {
  let value;
  try {
    value = JSON.parse(text);
  } catch {
    return text.replace(UUID, (id) => idName(id, ids));
  }
  const walk = (item) => {
    if (Array.isArray(item)) return item.map(walk);
    if (item && typeof item === "object") {
      return Object.fromEntries(Object.entries(item).map(([key, inner]) => [key, TIME_KEYS.has(key) && inner != null ? "<time>" : walk(inner)]));
    }
    return typeof item === "string" ? item.replace(UUID, (id) => idName(id, ids)) : item;
  };
  return walk(value);
}

function idName(id, ids) {
  if (!ids.has(id)) ids.set(id, `<id${ids.size}>`);
  return ids.get(id);
}

export const owned = (owner) => ({ "sec-fetch-site": "same-origin", [ownerHeader]: owner });
