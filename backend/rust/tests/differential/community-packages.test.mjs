import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { cpSync, readFileSync as readFileSyncRaw } from "node:fs";
import { readFile, readdir, mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { importUpstream, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { freePortBlock } from "../../../../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../../../../scripts/control-omb.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const [
  { parsePackageDocument, downgradeToV1 },
  { writeShareFolder, readShareFolder },
  { createTeamManifest },
] = await Promise.all([
  importUpstream("shared/package-format.ts"),
  importUpstream("shared/share-folder.ts"),
  importUpstream("server/team-manifest.ts"),
]);

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const run = promisify(execFile);
const ownerHeader = "x-openmausbot-desktop-owner";
const model = { instanceId: "claude", model: "claude-sonnet-5-5" };
const WORKSPACE_FILES = ["data-format.json", "bots.json", "groups.json", "messages.db", "messages.db-wal", "registry.db", "registry.db-wal", "routines.json"];

async function digests(dir) {
  const out = {};
  for (const name of WORKSPACE_FILES) {
    out[name] = await readFile(join(dir, name)).then((bytes) => createHash("sha256").update(bytes).digest("hex"), (error) => {
      if (error.code === "ENOENT") return null;
      throw error;
    });
  }
  out.share = await readdir(join(dir, "share")).then((names) => names.sort(), () => null);
  out.bots = await readdir(join(dir, "bots")).then((names) => names.sort(), () => null);
  return out;
}

async function startRust(t, dir, owner) {
  const child = spawn(binary, [], { env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1", HOME: dir }, stdio: ["pipe", "pipe", "inherit"] });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const lines = createInterface({ input: child.stdout });
  t.after(() => lines.close());
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const [line] = await Promise.race([
    once(lines, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  const url = line.split(" ").at(-1);
  await waitFor(async () => (await fetch(url + "/api/auth/session", {
    headers: { origin: url, "sec-fetch-site": "same-origin", [ownerHeader]: owner }, signal: AbortSignal.timeout(3_000),
  })).status === 200, 3_000);
  return { child, url };
}

async function stopRust(server) {
  await waitForExit(server.child, { signal: "SIGTERM" });
  assert.equal(server.child.exitCode, 0);
}

async function nodeOn(t, dir, owner) {
  const port = await freePortBlock([0, 1]);
  const env = verificationServerEnvironment({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1" }, dir, port);
  const source = upstreamPath(".");
  const child = spawn(process.execPath, verificationServerArgs(env, source), { cwd: source, env, stdio: ["ignore", "ignore", "inherit"] });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const url = `http://127.0.0.1:${port}`;
  await waitFor(async () => {
    assert.equal(child.exitCode, null, "pinned Node exited before reading the workspace Rust wrote");
    const health = await fetch(url + "/api/health", { signal: AbortSignal.timeout(2_000) }).then((r) => r.json()).catch(() => null);
    return health?.pid === child.pid;
  }, 20_000);
  return { child, url };
}

const call = async (base, path, owner, init = {}) => {
  const response = await fetch(base + path, {
    ...init, headers: { [ownerHeader]: owner, "content-type": "application/json", ...init.headers }, signal: AbortSignal.timeout(10_000),
  });
  const text = await response.text();
  let body;
  try { body = JSON.parse(text); } catch { body = text; }
  return { status: response.status, body };
};
const install = (base, owner, body) => call(base, "/api/share/import", owner, { method: "POST", body: typeof body === "string" ? body : JSON.stringify(body) });
const snapshot = async (base, owner) => (await call(base, "/api/bots?messages=50", owner, { headers: { "sec-fetch-site": "same-origin" } })).body;

function packages() {
  const bot = parsePackageDocument({ format: "openmaus.package", version: 2, package: {
    id: "release-helper", release: "1.2.3", name: "Release helper", tagline: "Summarizes changes", summary: "A single bot",
    category: "Testing", author: { name: "Fixture author" }, license: "MIT", outcomes: ["A short summary"], setupMinutes: 2,
    requirements: { apps: [], capabilities: [] }, team: { name: "Release helper", leader: "helper" },
    agents: [{ key: "helper", name: "Release assistant", title: "Reporter", description: "Tracks releases", soul: "Summarize public release notes.", appearance: { color: "cyan" }, approval: "auto" }],
  } });
  const fullTeam = parsePackageDocument(JSON.parse(readFileSyncUpstream("shared/package-fixtures/full-team.v2.json")));
  const unported = structuredClone(fullTeam);
  for (const agent of unported.package.agents) delete agent.appearance.avatar;
  const team = fullTeam.package;
  for (const field of ["playbooks", "presets", "connections", "examples"]) delete team[field];
  delete team.team.brief;
  team.routines = (team.routines ?? []).filter((routine) => routine.schedule?.type !== "cron");
  for (const skill of team.skills?.entries ?? []) delete skill.files;
  for (const agent of team.agents) {
    delete agent.appearance.avatar;
    delete agent.playbooks;
    delete agent.connections;
    delete agent.seed;
    agent.appearance = { color: agent.appearance.color };
  }
  const v1 = downgradeToV1(fullTeam);
  if ("error" in v1) throw new Error(v1.error);
  const legacyTeam = createTeamManifest({ name: "Legacy desk", memberIds: ["lead", "helper"] }, [
    { id: "lead", name: "Desk lead", title: "Lead", description: "Leads the desk", soul: "Lead the desk.", color: "purple" },
    { id: "helper", name: "Desk helper", title: "Helper", description: "Helps the lead", soul: "Help the lead.", color: "green" },
  ]);
  return {
    "v2 bot folder": { files: writeShareFolder(bot, "bot") },
    "v2 team folder": { files: writeShareFolder(fullTeam, "department") },
    "v1 package JSON": { files: { "full-team.openmaus.json": JSON.stringify(v1.document) } },
    "legacy team JSON": { files: { "team.mausteam.json": JSON.stringify(legacyTeam) } },
    unported,
  };
}

let upstreamFixtures;
function readFileSyncUpstream(path) {
  upstreamFixtures ??= new Map();
  if (!upstreamFixtures.has(path)) upstreamFixtures.set(path, readFileSyncRaw(upstreamPath(path)));
  return upstreamFixtures.get(path);
}

function malformed(valid) {
  const manifest = valid.files["bot.md"];
  return {
    "no files": { files: {} },
    "not JSON": "not a package",
    "both manifests": { files: { "bot.md": manifest, "team.md": manifest } },
    "escaping path": { files: { "../bot.md": manifest } },
    "broken frontmatter": { files: { "bot.md": "---\nbotmrr: [\n---\n" } },
    "unreadable legacy JSON": { files: { "x.openmaus.json": "{not json" } },
    "newer package": { files: { "x.openmaus.json": JSON.stringify({ format: "openmaus.package", version: 99, package: {} }) } },
  };
}

const portableBot = ({ name, title, description, soul, color, installedPackage, section }) => ({
  name, title, description, soul, color, section,
  installedPackage: installedPackage && { ...installedPackage, installId: "<installation>" },
});
const portable = ({ bots, groups, routines, ...rest }) => ({
  ...rest,
  bots: bots.map(portableBot).sort((a, b) => a.name.localeCompare(b.name)),
  groups: (groups ?? []).map(({ name, members }) => ({ name, members: members?.length })).sort((a, b) => a.name.localeCompare(b.name)),
  routines: (routines ?? []).map(({ name, schedule, enabled }) => ({ name, schedule, enabled })).sort((a, b) => a.name.localeCompare(b.name)),
});

async function seed(root, layout) {
  if (layout === 2) {
    await run(process.execPath, [fileURLToPath(new URL("../../../../verification/fixtures/workspace-projection.mjs", import.meta.url)), root], { timeout: 60_000 });
  } else {
    await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-http", randomUUID()], {
      env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 15_000,
    });
  }
  await writeFile(join(root, "environment-id"), randomUUID());
  const config = JSON.parse(await readFile(join(root, "config.json"), "utf8").catch(() => "{}"));
  await writeFile(join(root, "config.json"), JSON.stringify({ ...config, defaultModelSelection: model }));
  await writeFile(join(root, "groups.json"), "[]", { flag: "wx" }).catch((error) => {
    if (error.code !== "EEXIST") throw error;
  });
  assert.equal(JSON.parse(await readFile(join(root, "data-format.json"), "utf8")).format ?? 2, layout);
}

for (const layout of [2, 3]) {
  test(`community packages on format ${layout}: Rust installs, runs, exports and reimports like pinned Node where it can, refuses before writing where it cannot, and Node reopens the workspace`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const root = await mkdtemp(join(tmpdir(), `omb-community-${layout}-`));
    t.after(() => removeTempDir(root));
    await seed(root, layout);
    const owner = randomBytes(32).toString("base64url");
    const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
      undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, dir) => {
        cpSync(root, dir, { recursive: true, filter: (path) => !/openmausbot-server(\.lease|-child)/.test(path) });
        config.defaultModelSelection = model;
      });
    t.after(() => node.close());
    let rust = await startRust(t, root, owner);
    const { unported, ...pkgs } = packages();

    const before = await digests(root);
    const refusals = { node: {}, rust: {} };
    for (const [name, body] of Object.entries(malformed(pkgs["v2 bot folder"]))) {
      for (const preview of [false, true]) {
        const path = "/api/share/import" + (preview ? "?preview=1" : "");
        const send = (base) => call(base, path, owner, { method: "POST", body: typeof body === "string" ? body : JSON.stringify(body) });
        const label = `${name}${preview ? " preview" : ""}`;
        refusals.node[label] = await send(node.info.url);
        refusals.rust[label] = await send(rust.url);
        assert.ok(refusals.node[label].status >= 400, `${label}: Node accepted it`);
      }
    }
    const differing = Object.keys(refusals.node).filter((label) => JSON.stringify(refusals.rust[label]) !== JSON.stringify(refusals.node[label]))
      .map((label) => `${label}: Rust ${refusals.rust[label].status} ${JSON.stringify(refusals.rust[label].body)} / Node ${refusals.node[label].status} ${JSON.stringify(refusals.node[label].body)}`);
    assert.deepEqual(differing, [], differing.join("\n"));
    const injected = { files: { "bot.md": pkgs["v2 bot folder"].files["bot.md"].replace(/^botmrr: 2$/m, "botmrr: 2\nmodelSelection: {instanceId: untrusted, model: untrusted}") } };
    const previewOf = (base) => call(base, "/api/share/import?preview=1", owner, { method: "POST", body: JSON.stringify(injected) });
    assert.deepEqual(await previewOf(rust.url), await previewOf(node.info.url), "an unknown manifest field is dropped as Node drops it");
    assert.deepEqual(await digests(root), before, "a refused package wrote to the workspace");

    if (layout === 2) {
      for (const [name, body] of Object.entries(pkgs)) {
        const unchanged = await digests(root);
        assert.deepEqual(await install(rust.url, owner, body), {
          status: 501, body: { error: "Installing a template into this workspace needs its format 3 layout" },
        }, name);
        assert.deepEqual(await digests(root), unchanged, `${name} wrote to a format 2 workspace`);
        assert.equal((await install(node.info.url, owner, body)).status, 201, `${name} on pinned Node`);
      }
      await stopRust(rust);
      const reopened = await nodeOn(t, root, owner);
      assert.ok((await snapshot(reopened.url, owner)).bots.length > 0, "pinned Node reopens the format 2 workspace");
      return;
    }
    const installed = {};
    for (const [name, body] of Object.entries(pkgs)) {
      const expected = await install(node.info.url, owner, body);
      const observed = await install(rust.url, owner, body);
      assert.equal(expected.status, 201, `${name} on Node: ${JSON.stringify(expected.body)}`);
      assert.equal(observed.status, 201, `${name} on Rust: ${JSON.stringify(observed.body)}`);
      assert.deepEqual(portable(observed.body), portable(expected.body), name);
      installed[name] = observed.body;
    }

    const unportedBody = { files: writeShareFolder(unported, "department") };
    for (const agent of unported.package.agents) assert.equal(agent.appearance.avatar, undefined);
    const beforeUnported = await digests(root);
    const refusedTeam = await install(rust.url, owner, unportedBody);
    assert.deepEqual(refusedTeam, { status: 422, body: { error: "This template uses features the Rust backend cannot install yet" } });
    assert.deepEqual(await digests(root), beforeUnported, "an unported template wrote to the workspace");
    assert.equal((await install(node.info.url, owner, unportedBody)).status, 201, "pinned Node installs the full team");

    const helper = installed["v2 bot folder"].bots[0];
    const task = await call(rust.url, `/api/bots/${helper.id}/tasks`, owner, { method: "POST", body: JSON.stringify({ title: "Used after install", select: false }) });
    assert.equal(task.status, 201, JSON.stringify(task.body));
    const member = installed["v2 team folder"].bots[0];
    const memberTask = await call(rust.url, `/api/bots/${member.id}/tasks`, owner, { method: "POST", body: JSON.stringify({ title: "Team member used", select: false }) });
    assert.equal(memberTask.status, 201, JSON.stringify(memberTask.body));

    const nodeHelper = (await snapshot(node.info.url, owner)).bots.find((bot) => bot.installedPackage?.id === "release-helper");
    const exportCard = async (base, botId) => call(base, "/api/share/export", owner, { method: "POST", body: JSON.stringify({ botId }) });
    const [nodeCard, rustCard] = [await exportCard(node.info.url, nodeHelper.id), await exportCard(rust.url, helper.id)];
    assert.equal(nodeCard.status, 201, JSON.stringify(nodeCard.body));
    assert.equal(rustCard.status, 201, JSON.stringify(rustCard.body));
    const download = async (base, card) => {
      const response = await fetch(`${base}/api/share/${card.id}/download`, { headers: { [ownerHeader]: owner }, signal: AbortSignal.timeout(5_000) });
      assert.equal(response.status, 200);
      const bytes = Buffer.from(await response.arrayBuffer());
      const offset = 30 + bytes.readUInt16LE(26);
      return bytes.subarray(offset, offset + bytes.readUInt32LE(22)).toString("utf8");
    };
    const [nodeMarkdown, rustMarkdown] = [await download(node.info.url, nodeCard.body), await download(rust.url, rustCard.body)];
    const parse = (markdown) => readShareFolder({ "release-helper/bot.md": markdown }).document;
    assert.deepEqual(parse(rustMarkdown), parse(nodeMarkdown));
    const reimport = { files: { "release-helper/bot.md": rustMarkdown } };
    const [nodeAgain, rustAgain] = [await install(node.info.url, owner, reimport), await install(rust.url, owner, reimport)];
    assert.equal(nodeAgain.status, 201, JSON.stringify(nodeAgain.body));
    assert.equal(rustAgain.status, 201, JSON.stringify(rustAgain.body));
    assert.deepEqual(portable(rustAgain.body), portable(nodeAgain.body));

    const live = await snapshot(rust.url, owner);
    await stopRust(rust);
    rust = await startRust(t, root, owner);
    const restarted = await snapshot(rust.url, owner);
    const shape = (snap) => ({
      bots: snap.bots.map(({ id, name, installedPackage, tasks }) => ({ id, name, installedPackage, tasks: tasks.map((task) => task.title).sort() })),
      groups: snap.groups.map(({ id, name }) => ({ id, name })),
    });
    assert.deepEqual(shape(restarted), shape(live));
    await stopRust(rust);

    const reopened = await nodeOn(t, root, owner);
    const fromNode = await snapshot(reopened.url, owner);
    assert.deepEqual(shape(fromNode), shape(live), "pinned Node reopens what Rust installed");
    const nodeTask = await call(reopened.url, `/api/bots/${helper.id}/tasks`, owner, { method: "POST", body: JSON.stringify({ title: "Node continues", select: false }) });
    assert.equal(nodeTask.status, 201, JSON.stringify(nodeTask.body));
  });
}
