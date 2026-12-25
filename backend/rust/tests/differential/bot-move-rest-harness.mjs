import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, cpSync } from "node:fs";
import { copyFile, cp, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

export const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
export const ownerHeader = "x-openmausbot-desktop-owner";
export const MODEL = { instanceId: "claude", model: "claude-sonnet-5" };
export const CLOUD = { id: "my-cloud", name: "My Cloud" };
export const LAPTOP = { id: "computer-laptop", name: "Laptop" };
export const ACME = { id: "team-acme", name: "Acme" };
const run = promisify(execFile);
const FILE_TREES = ["skills-library", "workspaces", "task-workspaces", "tmp", "move-back-kept", "attachments", "memory-journal", "skill-state", "bots"];
const copyTrees = (from, to) => Promise.all(FILE_TREES.map((name) => cp(join(from, name), join(to, name), { recursive: true, verbatimSymlinks: true }).catch((error) => { if (error.code !== "ENOENT") throw error; })));
const AUTOMATION_FILES = ["bot-arrivals.json", "routines.json", "routines-events.json", "webhooks.json", "webhooks-events.json", "app-triggers.json", "app-triggers-events.json", "waits.json", "waits-events.json", "moved.json", "cloud-copied.json", "moved-from.json", "section-contexts.json", "thread-starters.json"];

const TIME_KEYS = new Set(["at", "lapseAt", "hold"]);
export const timeless = (value) => {
  if (Array.isArray(value)) return value.map(timeless);
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).map(([key, inner]) =>
      [key, TIME_KEYS.has(key) && typeof inner === "number" ? "<ms>" : timeless(inner)]));
  }
  return value;
};

export async function request(origin, path, options = {}) {
  const response = await fetch(origin + path, { ...options, signal: AbortSignal.timeout(20_000) });
  const body = await response.text();
  let parsed = body;
  try { parsed = body ? JSON.parse(body) : null; } catch { /* a body that is not JSON compares as text */ }
  return { status: response.status, body: parsed };
}

export const seedModule = (format, names, arrange) => `
  import { acquireDataDirLease } from ${JSON.stringify(upstreamPath("server/data-dir-lease.ts"))};
  import { Store } from ${JSON.stringify(upstreamPath("server/store.ts"))};
  import { closeThreadRows } from ${JSON.stringify(upstreamPath("server/registry-dual.ts"))};
  import { closeMessageDb } from ${JSON.stringify(upstreamPath("server/message-db.ts"))};
  import { flushLaterSaves } from ${JSON.stringify(upstreamPath("server/save-batch.ts"))};
  const lease = acquireDataDirLease(process.env.OMB_DATA_DIR);
  const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
  const starter = store.bots[0].id;
  const bots = {};
  for (const name of ${JSON.stringify(names)}) bots[name] = store.createBot({ name }, { seedMessages: false }).id;
  ${arrange}
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  lease.release();
  console.log(JSON.stringify({ starter, bots, format: ${format} }));
`;

export function seedFixture(root, format, names, arrange) {
  const env = { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH };
  return run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root,
    format === 2 ? "seed-conversation-writes-inline" : "seed-conversation-writes", randomUUID(),
  ], { env, timeout: 30_000 }).then(() => run(process.execPath, ["--input-type=module", "--eval", seedModule(format, names, arrange)], { env, timeout: 30_000 }))
    .then(({ stdout }) => JSON.parse(stdout.trim().split("\n").at(-1)));
}

/** Pinned Node and Rust on two copies of one seeded folder, with the helpers a comparison needs. */
export async function fixture(t, format, { names, arrange = "", config = () => ({}), files = () => ({}), nodeFiles = true, companionToken, rustEnv = {}, nodeEnv = {}, keepSessions = false }) {
  const root = await mkdtemp(join(tmpdir(), "omb-bot-move-rest-"));
  const owner = randomBytes(32).toString("base64url");
  const live = { node: null, rust: null, streams: [] };
  const nodes = [];
  const extraDirs = [];
  t.after(async () => {
    for (const stream of live.streams) stream.close();
    if (live.rust) { await waitForExit(live.rust.child, { signal: "SIGTERM" }); live.rust.lines.close(); }
    for (const started of nodes) await started.node.close();
    for (const dir of [root, ...extraDirs]) await removeTempDir(dir);
  });
  const seeded = await seedFixture(root, format, names, arrange);
  const ids = seeded.bots;
  await writeFile(join(root, "environment-id"), randomUUID());
  const settings = config(ids);
  await writeFile(join(root, "config.json"), JSON.stringify({
    defaultModelSelection: MODEL, instances: { claude: { driver: "claudeAgent", config: { cli: join(root, "no-claude"), tools: [] } } }, ...settings,
  }));
  for (const [name, content] of Object.entries(files(ids))) await writeFile(join(root, name), typeof content === "string" ? content : JSON.stringify(content));

  const ownerHeaders = (origin) => ({ origin, [ownerHeader]: owner });
  const startRust = async (dir) => {
    const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { ...rustEnv, OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1" } });
    child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner, companionToken }) + "\n");
    const lines = createInterface({ input: child.stdout });
    const [line] = await once(lines, "line", { signal: AbortSignal.timeout(15_000) });
    assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
    return { child, lines, url: line.split(" ").at(-1), dir };
  };
  const members = [seeded.starter, ...Object.values(ids)];
  const startNode = async (source) => {
    const node = await launchVerificationServer({ ...nodeEnv, OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", ...(companionToken ? { OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken } : {}) },
      undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (nodeConfig, copy) => {
        Object.assign(nodeConfig, settings);
        copyVerificationWorkspace(source, copy);
        copyFileSync(join(source, "environment-id"), join(copy, "environment-id"));
        for (const name of FILE_TREES) { try { cpSync(join(source, name), join(copy, name), { recursive: true, verbatimSymlinks: true }); } catch (error) { if (error.code !== "ENOENT") throw error; } }
        for (const name of [...(nodeFiles ? AUTOMATION_FILES : []), ...(keepSessions ? ["sessions.json"] : [])]) {
          try { copyFileSync(join(source, name), join(copy, name)); } catch (error) { if (error.code !== "ENOENT") throw error; }
        }
      }, { starter: seeded.starter, members });
    nodes.push({ node });
    return { node, url: node.info.url, dir: node.info.dataDir };
  };
  const ready = () => waitFor(async () => (await request(live.rust.url, "/api/bots?messages=0", { headers: ownerHeaders(live.rust.url) })).status === 200, 10_000);
  const boot = async (nodeSource, rustDir) => {
    live.node = await startNode(nodeSource);
    live.rust = await startRust(rustDir);
    await ready();
  };
  const watch = async () => {
    for (const stream of live.streams) stream.close();
    live.streams = await Promise.all([live.node, live.rust].map(async (side) => {
      const stream = await openSse(`${side.url}/api/events`, { ...ownerHeaders(side.url), "sec-fetch-site": "same-origin" });
      await stream.until((frame) => frame.kind === "hello");
      return stream;
    }));
  };
  const stopAll = async () => {
    for (const stream of live.streams) stream.close();
    live.streams = [];
    await waitForExit(live.rust.child, { signal: "SIGTERM" });
    live.rust.lines.close();
    await waitForExit(live.node.node.child, { signal: "SIGTERM" });
  };
  await boot(root, root);
  await watch();

  const both = async (method, path, body, options = {}) => {
    const raw = body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body);
    const [theirs, ours] = await Promise.all([live.node, live.rust].map((side) => {
      const headers = options.headers === undefined ? ownerHeaders(side.url) : options.headers(side.url);
      return request(side.url, path, { method, headers: raw === undefined ? headers : { "content-type": "application/json", ...headers }, body: raw });
    }));
    assert.deepEqual(timeless(ours), timeless(theirs), `${options.label ?? ""} ${method} ${path} ${raw ?? ""}`);
    return { node: theirs, rust: ours };
  };
  const move = (bot, body, method = "POST") => both(method, `/api/bot-moves/${ids[bot] ?? bot}`, body);
  const state = (bot) => both("GET", `/api/bot-moves/${ids[bot] ?? bot}`);
  const record = async (bot, dir = live.rust.dir) => JSON.parse(await readFile(join(dir, "bots.json"), "utf8")).find((entry) => entry.id === (ids[bot] ?? bot));
  const read = async (dir, name) => readFile(join(dir, name), "utf8").catch((error) => { if (error.code === "ENOENT") return null; throw error; });
  const kept = async (dir) => {
    const bots = JSON.parse(await readFile(join(dir, "bots.json"), "utf8"));
    const arrivals = await read(dir, "bot-arrivals.json");
    const sorted = (value) => (Array.isArray(value) ? value.map(sorted) : value && typeof value === "object"
      ? Object.fromEntries(Object.keys(value).sort().map((key) => [key, sorted(value[key])])) : value);
    return {
      bots: Object.fromEntries(bots.map((bot) => [bot.id, timeless({ movedTo: bot.movedTo ?? null, hidden: bot.hidden ?? null, mcpServers: bot.mcpServers ?? null })])),
      arrivals: arrivals === null ? null : timeless(sorted(JSON.parse(arrivals))),
    };
  };
  const agree = async (label) => {
    let ours;
    let theirs;
    try {
      await waitFor(async () => {
        [theirs, ours] = await Promise.all([live.node.dir, live.rust.dir].map(kept));
        return JSON.stringify(theirs) === JSON.stringify(ours);
      }, 5_000);
    } catch { assert.deepEqual(ours, theirs, `persisted records after ${label}`); }
    return theirs;
  };
  /** Both servers stopped and started again on what they wrote. */
  const reboot = async () => {
    const nodeDir = live.node.dir;
    await stopAll();
    await boot(nodeDir, root);
    await watch();
  };
  /** Pinned Node opens the folder Rust wrote, and Rust the folder Node wrote. */
  const cross = async () => {
    const nodeDir = live.node.dir;
    await stopAll();
    const crossRoot = await mkdtemp(join(tmpdir(), "omb-bot-move-cross-"));
    extraDirs.push(crossRoot);
    for (const name of ["bots.json", "groups.json", "registry.db", "data-format.json", "messages.db", "registry.generation", "registry.db-wal", "messages.db-wal", "bot-arrivals.json", "section-contexts.json", "config.json", ...AUTOMATION_FILES, ...(keepSessions ? ["sessions.json"] : [])]) {
      await copyFile(join(nodeDir, name), join(crossRoot, name)).catch((error) => { if (error.code !== "ENOENT") throw error; });
    }
    await copyTrees(nodeDir, crossRoot);
    await copyFile(join(root, "config.json"), join(crossRoot, "config.json"));
    await copyFile(join(root, "environment-id"), join(crossRoot, "environment-id"));
    await boot(root, crossRoot);
    await watch();
  };
  const environment = () => readFile(join(root, "environment-id"), "utf8").then((id) => createHash("sha256").update(id.trim()).digest("hex").slice(0, 8));
  return { members, ids, seeded, live, owner, root, ownerHeaders, startRust, both, move, state, record, read, kept, agree, reboot, cross, watch, environment, request };
}
