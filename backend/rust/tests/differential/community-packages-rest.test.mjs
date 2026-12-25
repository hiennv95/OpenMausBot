import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { cpSync } from "node:fs";
import { readFile, readdir, mkdtemp, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, relative } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { importUpstream, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const [{ parsePackageDocument }, { readShareFolder, writeShareFolder }] = await Promise.all([
  importUpstream("shared/package-format.ts"),
  importUpstream("shared/share-folder.ts"),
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
  out.workspaces = await readdir(join(dir, "workspaces")).then((names) => names.sort(), () => []);
  out.sections = await readFile(join(dir, "section-contexts.json"), "utf8").catch(() => null);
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

const call = async (base, path, owner, init = {}) => {
  const response = await fetch(base + path, {
    ...init, headers: { [ownerHeader]: owner, "content-type": "application/json", ...init.headers }, signal: AbortSignal.timeout(10_000),
  });
  const text = await response.text();
  let body;
  try { body = JSON.parse(text); } catch { body = text; }
  return { status: response.status, body };
};
const send = (base, owner, body, preview = false) =>
  call(base, "/api/share/import" + (preview ? "?preview=1" : ""), owner, { method: "POST", body: typeof body === "string" ? body : JSON.stringify(body) });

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
}

function crewDocument() {
  const skill = (name, description) => `---\nname: ${name}\ndescription: ${description}\n---\n\n# ${name}\n\nWork carefully.\n`;
  return parsePackageDocument({ format: "openmaus.package", version: 2, package: {
    id: "night-desk", release: "2.0.1", name: "Night desk", tagline: "Watches the queue", summary: "Two bots that hand work over",
    category: "Operations", author: { name: "Fixture author" }, license: "MIT", outcomes: ["Nothing waits overnight"], setupMinutes: 5,
    requirements: { apps: [], capabilities: [] }, team: { name: "Night desk", leader: "lead" },
    agents: [
      { key: "lead", name: "Night lead", title: "Lead", description: "Leads", soul: "Lead the desk.", appearance: { color: "purple" }, skills: ["triage"] },
      { key: "watch", name: "Night watch", soul: "Watch the queue.", appearance: { color: "green" } },
    ],
    skills: { version: 1, entries: [
      { name: "triage", description: "Sorts incoming work", instructions: skill("triage", "Sorts incoming work"), files: [{ path: "notes.md", content: "Sort by age.\n" }] },
      { name: "handover", description: "Writes the morning note", instructions: skill("handover", "Writes the morning note") },
    ] },
  } });
}

function richDocument() {
  const plain = crewDocument();
  return parsePackageDocument({ ...plain, package: { ...plain.package,
    rooms: [{ key: "desk", name: "Desk chat", members: ["lead", "watch"], bulletin: "Hand over by six.", defaultResponder: { kind: "mentions" } }],
    routines: [
      { key: "morning", name: "Morning note", agent: "lead", prompt: "Write the handover.", runOn: "maus",
        schedule: { type: "daily", time: "07:00", weekdays: [1, 2, 3, 4, 5] }, durationMinutes: 20, enabledAfterInstall: true },
      { key: "huddle", name: "Huddle", agent: "lead", room: "desk", prompt: "Plan the shift.", runOn: "maus",
        schedule: { type: "once", at: 4_102_444_800_000 }, durationMinutes: 10, enabledAfterInstall: false },
    ],
  } });
}

const teamManifest = {
  format: "openmaus.team", version: 2,
  team: { name: "Engineering", members: [
    { key: "lead", name: "Ada", title: "Tech Lead", description: "Coordinates the work", appearance: { color: "purple" } },
    { key: "dev", name: "Bo", title: "Developer", description: "Builds it", appearance: { color: "green" } },
  ] },
};

async function pair(t, layout) {
  const root = await mkdtemp(join(tmpdir(), `omb-community-pair-${layout}-`));
  t.after(() => removeTempDir(root));
  await seed(root, layout);
  const owner = randomBytes(32).toString("base64url");
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, dir) => {
      cpSync(root, dir, { recursive: true, filter: (path) => !/openmausbot-server(\.lease|-child)/.test(path) });
      config.defaultModelSelection = model;
    });
  t.after(() => node.close());
  const rust = await startRust(t, root, owner);
  return { root, owner, node, rust };
}

async function readFolder(dir) {
  const files = {};
  for (const entry of await readdir(dir, { recursive: true, withFileTypes: true })) {
    if (entry.isDirectory()) continue;
    const path = join(entry.parentPath, entry.name);
    files[relative(dir, path)] = /\.(md|json)$/.test(path) ? await readFile(path, "utf8") : new Uint8Array(await readFile(path));
  }
  return files;
}

const portable = ({ bots, groups, routines, ...rest }) => ({
  ...rest,
  bots: bots.map(({ name, title, description, soul, color, section, installedPackage }) => ({
    name, title, description, soul, color, section, installedPackage: installedPackage && { ...installedPackage, installId: "<installation>" },
  })).sort((a, b) => a.name.localeCompare(b.name)),
  groups: (groups ?? []).map(({ name }) => name).sort(),
  routines: (routines ?? []).map(({ name, enabled }) => ({ name, enabled })),
});

async function skillFiles(dir, bots) {
  const out = {};
  for (const bot of bots) {
    const folder = join(dir, "workspaces", bot.id);
    const files = {};
    for (const entry of await readdir(folder, { recursive: true, withFileTypes: true }).catch(() => [])) {
      if (entry.isDirectory()) continue;
      const path = join(entry.parentPath, entry.name);
      files[relative(folder, path)] = { mode: ((await stat(path)).mode & 0o777).toString(8), text: await readFile(path, "utf8") };
    }
    out[bot.name] = files;
  }
  return out;
}

for (const layout of [2, 3]) {
  test(`community packages, the rest, on format ${layout}: import sources, version 2 package JSON, unknown fields and deleting a template match pinned Node`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const root = await mkdtemp(join(tmpdir(), `omb-community-rest-${layout}-`));
    t.after(() => removeTempDir(root));
    await seed(root, layout);
    const owner = randomBytes(32).toString("base64url");
    const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
      undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, dir) => {
        cpSync(root, dir, { recursive: true, filter: (path) => !/openmausbot-server(\.lease|-child)/.test(path) });
        config.defaultModelSelection = model;
      });
    t.after(() => node.close());
    const rust = await startRust(t, root, owner);
    const document = crewDocument();

    const before = await digests(root);
    const sources = {
      "an empty body": "",
      "an array": "[]",
      "no source": {},
      "two sources": { files: {}, path: "/tmp" },
      "a blank link": { url: "   " },
      "a link that is not text": { url: 7 },
      "a relative folder": { path: "relative/folder" },
      "a folder that is not text": { path: null },
      "files as a list": { files: [] },
      "a file that is not text": { files: { "bot.md": 3 } },
      "a library slug that is not one": { library: "Not A Slug" },
      "the team library on a desktop": { library: "night-desk" },
      "files beside another field": { files: writeShareFolder(document, "department"), note: "ignored" },
      "a package of an unknown version": { files: { "desk.openmaus.json": JSON.stringify({ ...document, version: 2.5 }) } },
    };
    for (const [name, body] of Object.entries(sources)) {
      const expected = await send(node.info.url, owner, body, true);
      assert.deepEqual(await send(rust.url, owner, body, true), expected, `${name} preview`);
      if (expected.status >= 400) assert.deepEqual(await send(rust.url, owner, body), await send(node.info.url, owner, body), name);
    }
    assert.deepEqual(await digests(root), before, "a refused source wrote to the workspace");

    const asJson = { files: { "night-desk.openmaus.json": JSON.stringify(document) } };
    assert.deepEqual(await send(rust.url, owner, asJson, true), await send(node.info.url, owner, asJson, true), "version 2 package JSON preview");
    const [expected, observed] = [await send(node.info.url, owner, asJson), await send(rust.url, owner, asJson)];
    assert.equal(expected.status, 201, JSON.stringify(expected.body));
    assert.equal(observed.status, 201, JSON.stringify(observed.body));
    assert.deepEqual(portable(observed.body), portable(expected.body), "version 2 package JSON install");
    assert.deepEqual(await skillFiles(root, observed.body.bots), await skillFiles(node.info.dataDir, expected.body.bots), "skills from package JSON");
    for (const bot of observed.body.bots) assert.equal(bot.approvalMode, "ask", "a bot from a package asks first on Rust");

    const folder = writeShareFolder(document, "department");
    const extra = folder["team.md"].replace(/^botmrr: 2$/m, "botmrr: 2\nmood: sunny")
      .replace(/^( *)- key: watch$/m, "$1- key: watch\n$1  mood: calm\n$1  playbooks: []\n$1  tools:\n$1    off: []");
    assert.notEqual(extra, folder["team.md"]);
    const withExtra = { files: { ...folder, "team.md": extra } };
    const [nodeExtra, rustExtra] = [await send(node.info.url, owner, withExtra), await send(rust.url, owner, withExtra)];
    assert.equal(nodeExtra.status, 201, JSON.stringify(nodeExtra.body));
    assert.equal(rustExtra.status, 201, JSON.stringify(rustExtra.body));
    assert.deepEqual(portable(rustExtra.body), portable(nodeExtra.body), "unknown fields are dropped as Node drops them");

    const waiting = { files: { ...folder, "team.md": folder["team.md"].replace(/^( *)- key: watch$/m, "$1- key: watch\n$1  recordBrowserSteps: true") } };
    const beforeWaiting = await digests(root);
    assert.equal((await send(rust.url, owner, waiting)).status, 422, "recording browser steps waits for its port");
    assert.deepEqual(await digests(root), beforeWaiting);
    assert.equal((await send(node.info.url, owner, waiting)).status, 201, "pinned Node installs a bot that records browser steps");

    const watch = (body) => body.bots.find((bot) => bot.name === "Night watch");
    const exportOf = (base, bot) => call(base, "/api/share/export", owner, { method: "POST", body: JSON.stringify({ botId: bot.id }) });
    const [nodeCard, rustCard] = [await exportOf(node.info.url, watch(expected.body)), await exportOf(rust.url, watch(observed.body))];
    assert.equal(nodeCard.status, 201, JSON.stringify(nodeCard.body));
    assert.equal(rustCard.status, 201, JSON.stringify(rustCard.body));
    const remove = (base, id) => call(base, `/api/share/${id}`, owner, { method: "DELETE" });
    const details = (base, id) => call(base, `/api/share/${id}`, owner);
    assert.deepEqual(await remove(rust.url, rustCard.body.id), await remove(node.info.url, nodeCard.body.id), "delete");
    assert.deepEqual(await details(rust.url, rustCard.body.id), await details(node.info.url, nodeCard.body.id), "details after delete");
    assert.deepEqual(await remove(rust.url, rustCard.body.id), await remove(node.info.url, nodeCard.body.id), "delete again");
    const index = JSON.parse(await readFile(join(root, "share", "templates.json"), "utf8"));
    const row = index.templates.find((one) => one.id === rustCard.body.id);
    assert.equal(row.status, "gone");
    await assert.rejects(stat(row.dir), { code: "ENOENT" }, "the template's folder is gone");
    const again = await exportOf(rust.url, watch(observed.body));
    assert.equal(again.status, 201, "the bot can be shared again after its template was deleted");
    assert.notEqual(again.body.id, rustCard.body.id);
    const unknown = "0123456789abcdef";
    assert.deepEqual(
      await call(rust.url, `/api/share/${unknown}`, owner, { method: "DELETE" }),
      await call(node.info.url, `/api/share/${unknown}`, owner, { method: "DELETE" }),
      "deleting a template that never was",
    );
  });
}

for (const layout of [2, 3]) {
  test(`community packages, full export on format ${layout}: any bot and any department match pinned Node`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const { root, owner, node, rust } = await pair(t, layout);
    const asJson = { files: { "night-desk.openmaus.json": JSON.stringify(richDocument()) } };
    const [nodeIn, rustIn] = [await send(node.info.url, owner, asJson), await send(rust.url, owner, asJson)];
    assert.equal(nodeIn.status, 201, JSON.stringify(nodeIn.body));
    assert.equal(rustIn.status, 201, JSON.stringify(rustIn.body));
    const botNamed = (body, name) => body.bots.find((bot) => bot.name === name);
    const make = (base, body) => call(base, "/api/share/export", owner, { method: "POST", body: JSON.stringify(body) });
    const details = (base, id) => call(base, `/api/share/${id}`, owner);
    const shape = ({ id: _id, fallback: _fallback, ...rest }) => rest;
    const targets = [
      ["a department", () => ({ department: nodeIn.body.section }), () => ({ department: rustIn.body.section })],
      ["a bot with skills and files", () => ({ botId: botNamed(nodeIn.body, "Night lead").id }), () => ({ botId: botNamed(rustIn.body, "Night lead").id })],
      ["a bot without skills", () => ({ botId: botNamed(nodeIn.body, "Night watch").id }), () => ({ botId: botNamed(rustIn.body, "Night watch").id })],
    ];
    for (const [label, forNode, forRust] of targets) {
      const [expected, observed] = [await make(node.info.url, forNode()), await make(rust.url, forRust())];
      assert.equal(expected.status, 201, JSON.stringify(expected.body));
      assert.equal(observed.status, 201, JSON.stringify(observed.body));
      assert.deepEqual(shape(observed.body), shape(expected.body), `${label}: card`);
      const [nodeDetails, rustDetails] = [await details(node.info.url, expected.body.id), await details(rust.url, observed.body.id)];
      assert.deepEqual(rustDetails.body.details, nodeDetails.body.details, `${label}: details`);
      const folders = [];
      for (const [base, id] of [[node.info.url, expected.body.id], [rust.url, observed.body.id]]) {
        const target = await mkdtemp(join(tmpdir(), "omb-export-"));
        t.after(() => removeTempDir(target));
        const saved = await call(base, `/api/share/${id}/save`, owner, { method: "POST", body: JSON.stringify({ path: target }) });
        assert.equal(saved.status, 200, JSON.stringify(saved.body));
        folders.push(await readFolder(saved.body.path));
      }
      assert.deepEqual(Object.keys(folders[1]).sort(), Object.keys(folders[0]).sort(), `${label}: files`);
      const [nodePackage, rustPackage] = folders.map((files) => readShareFolder(files).document);
      assert.deepEqual(rustPackage, nodePackage, `${label}: package`);
      for (const path of Object.keys(folders[0]).filter((name) => name.startsWith("skills/"))) {
        assert.equal(folders[1][path], folders[0][path], `${label}: ${path}`);
      }
      if (label === "a department") {
        const pkg = rustPackage.package;
        assert.equal(pkg.rooms.length, 1);
        assert.equal(pkg.routines.length, 2);
        assert.ok(pkg.routines.every((routine) => routine.enabledAfterInstall === false), "routines travel paused");
      }
    }
    const missing = await make(rust.url, { botId: randomUUID() });
    assert.deepEqual(missing, await make(node.info.url, { botId: randomUUID() }), "a bot that is not there");
    assert.deepEqual(await make(rust.url, { department: "   " }), await make(node.info.url, { department: "   " }), "a blank department");
    assert.deepEqual(await make(rust.url, { department: "No such department" }), await make(node.info.url, { department: "No such department" }), "a department with no bots");
    const index = JSON.parse(await readFile(join(root, "share", "templates.json"), "utf8").catch(() => "{\"templates\":[]}"));
    assert.ok(index.templates.every((row) => !JSON.stringify(row).includes("sk-")), "no credential reaches the index");
  });

  test(`community packages, /api/teams/import on format ${layout}: refusals, packages, visibility and project mode match pinned Node`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const { root, owner, node, rust } = await pair(t, layout);
    const teams = (base, body, query = "") => call(base, "/api/teams/import" + query, owner, { method: "POST", body: typeof body === "string" ? body : JSON.stringify(body) });
    const document = richDocument();
    const before = await digests(root);
    const refusals = [
      "?mode=replace", "?mode=bogus", "?mode=project&cwd=relative%2Fdir",
      `?mode=project&cwd=${encodeURIComponent(join(root, "missing"))}`, `?mode=project&cwd=${encodeURIComponent(join(root, "config.json"))}`,
      "?visibility=nobody", "?visibility=%7B%22people%22%3A%5B%22nobody%22%5D%7D", "?visibility=%7Bbad", "?visibility=",
      `?visibility=${encodeURIComponent(JSON.stringify({ people: Array(501).fill("a@b.co") }))}`,
    ];
    for (const query of refusals) {
      const [expected, observed] = [await teams(node.info.url, document, query), await teams(rust.url, document, query)];
      assert.ok(expected.status >= 400, `${query} is refused by Node`);
      assert.deepEqual(observed, expected, query);
    }
    for (const body of ["{bad", "", "[]", "{}", "null", "1", { version: 2 }, { version: "2" }, { format: "x", version: 2 }, { format: "openmaus.team", version: 2 }, { format: "openmaus.package", version: 9, package: {} }]) {
      assert.deepEqual(await teams(rust.url, body), await teams(node.info.url, body), JSON.stringify(body));
    }
    const backup = { format: "openmaus.backup", version: 1 };
    assert.deepEqual(await teams(rust.url, backup, "?mode=project"), await teams(node.info.url, backup, "?mode=project"), "a backup in project mode");
    assert.equal((await teams(rust.url, backup)).status, 501, "a backup restore waits for its port");
    assert.deepEqual(await digests(root), before, "a refused import wrote to the workspace");

    const portableTeams = ({ group, ...body }) => ({
      ...portable(body), group: group?.name, notes: body.notes, presets: body.presets, keys: Object.keys(body).sort(),
      messages: (body.groups ?? []).map((one) => one.messages),
    });
    const [expected, observed] = [await teams(node.info.url, document), await teams(rust.url, document)];
    assert.equal(expected.status, 201, JSON.stringify(expected.body));
    assert.equal(observed.status, 201, JSON.stringify(observed.body));
    assert.deepEqual(portableTeams(observed.body), portableTeams(expected.body), "a package");
    for (const bot of observed.body.bots) assert.equal(bot.approvalMode, "ask", "a bot from a package asks first");
    assert.deepEqual(await skillFiles(root, observed.body.bots), await skillFiles(node.info.dataDir, expected.body.bots), "skills from the package");

    const [nodeAdmins, rustAdmins] = [await teams(node.info.url, document, "?visibility=admins"), await teams(rust.url, document, "?visibility=admins")];
    assert.equal(nodeAdmins.status, 201, JSON.stringify(nodeAdmins.body));
    assert.equal(rustAdmins.status, 201, JSON.stringify(rustAdmins.body));
    assert.deepEqual(rustAdmins.body.bots.map((bot) => bot.visibility), nodeAdmins.body.bots.map((bot) => bot.visibility), "visibility");
    const people = `?visibility=${encodeURIComponent(JSON.stringify({ people: [" Ann@Example.com ", "@example.org", "ann@example.com"] }))}`;
    const [nodePeople, rustPeople] = [await teams(node.info.url, document, people), await teams(rust.url, document, people)];
    assert.deepEqual(rustPeople.body.bots.map((bot) => bot.visibility), nodePeople.body.bots.map((bot) => bot.visibility), "a list of people");

    for (const query of ["?mode=project&room=Plans", "?mode=project", "?mode=add&room=Ignored"]) {
      const [nodeTeam, rustTeam] = [await teams(node.info.url, teamManifest, query), await teams(rust.url, teamManifest, query)];
      assert.equal(nodeTeam.status, 201, JSON.stringify(nodeTeam.body));
      assert.equal(rustTeam.status, 201, JSON.stringify(rustTeam.body));
      assert.deepEqual(portableTeams(rustTeam.body), portableTeams(nodeTeam.body), `a team manifest ${query}`);
      for (const bot of rustTeam.body.bots) assert.equal(bot.approvalMode, "ask");
    }
    const folder = encodeURIComponent(root);
    assert.equal((await teams(node.info.url, teamManifest, `?mode=project&cwd=${folder}`)).status, 201);
    assert.equal((await teams(rust.url, teamManifest, `?mode=project&cwd=${folder}`)).status, 501, "a project folder waits for its port");
  });
}
