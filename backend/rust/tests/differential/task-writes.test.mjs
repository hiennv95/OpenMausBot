import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, cpSync } from "node:fs";
import { access, link, mkdir, mkdtemp, readFile, readdir, readlink, realpath, rename, stat, symlink, unlink, utimes, writeFile } from "node:fs/promises";
import { request as httpRequest } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, importUpstream, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { http, json } from "../../../../companion/test/e2e/rig.ts";
import { pairReferencePhone, REFERENCE_PHONE_APP, replay } from "../../../../verification/fixtures/mobile-direct.mjs";

const [
  { activityEntries, readAdminActivityRange },
  { BotApiManager, hashBotApiKey },
  { zipFolder },
  { dataContextPrompt },
  { parsePackageDocument },
  { readShareFolder, writeShareFolder },
  { credentialHash, keyId, psk },
  { TRANSPORT_DIRECT },
  { dial },
] = await Promise.all([
  importUpstream("server/admin-activity.ts"),
  importUpstream("server/bot-api.ts"),
  importUpstream("server/share-zip.ts"),
  importUpstream("shared/data-context.ts"),
  importUpstream("shared/package-format.ts"),
  importUpstream("shared/share-folder.ts"),
  importUpstream("companion/src/e2e/credentials.ts"),
  importUpstream("companion/src/e2e/noise.ts"),
  importUpstream("companion/src/e2e/phone.ts"),
]);

const binary = process.env.OMB_RUST_CONTRACT_BIN ?? fileURLToPath(new URL("../../target/contract-fixture/release/omb-backend", import.meta.url));
const productionJournal = process.env.OMB_RUST_JOURNAL_BIN;
const productionBotApi = process.env.OMB_RUST_BOT_API_BIN;
const rollback = upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs");
const run = promisify(execFile);
const snapshotPath = "/api/bots?messages=200&tail=20";
const tokenHeader = "x-openmausbot-desktop-owner";

async function store(dir, action, title = "") {
  const { stdout } = await run(process.execPath, [rollback, dir, action, title], {
    env: { HOME: dir, OMB_DATA_DIR: dir, OMB_THREAD_ROWS: "off", PATH: process.env.PATH },
    timeout: 15_000,
  });
  return JSON.parse(stdout.trim().split("\n").at(-1));
}

async function request(base, path, init) {
  const response = await fetch(base + path, { signal: AbortSignal.timeout(5_000), ...init });
  return { status: response.status, body: await response.json() };
}

async function rustFixture(t, root, owner, env = {}, companionToken, executable = binary) {
  const child = spawn(executable, [], {
    env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: root, ...(executable === binary ? { OMB_CONTRACT_TASK_WRITES: "1" } : {}), ...env },
    stdio: ["pipe", "pipe", "inherit"],
  });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const lines = createInterface({ input: child.stdout });
  t.after(() => lines.close());
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner, companionToken }) + "\n");
  const [announcement] = await Promise.race([
    once(lines, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  assert.match(announcement, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  return { child, url: announcement.split(" ").at(-1) };
}

async function nodeFixture(t, root, owner, env = {}, configure, roster) {
  const server = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", ...env,
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, dir) => {
    copyVerificationWorkspace(root, dir);
    configure?.(config, dir);
  }, roster);
  t.after(() => server.close());
  return server;
}

function normalize(value, task) {
  if (Array.isArray(value)) return value.map((item) => normalize(item, task));
  if (value === task.threadId) return "<created thread>";
  if (value === null || typeof value !== "object") return value;
  return Object.fromEntries(Object.entries(value).map(([key, entry]) => [
    key,
    value.threadId === task.threadId && ["createdAt", "updatedAt"].includes(key) ? 0 : normalize(entry, task),
  ]));
}

test("a personal BotMRR package runs in Rust, downloads for Node reimport, and survives Node switchback", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-botmrr-install-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const source = parsePackageDocument({ format: "openmaus.package", version: 2, package: {
    id: "release-helper", release: "1.2.3", name: "Release helper", tagline: "Summarizes changes",
    summary: "A single bot", category: "Testing", author: { name: "Fixture author" },
    license: "MIT", outcomes: ["A short summary"], setupMinutes: 2,
    requirements: { apps: [{ slug: "github", label: "GitHub", reason: "Read releases", optional: true }], capabilities: [] },
    team: { name: "Release helper", leader: "helper" },
    agents: [{ key: "helper", name: "Release assistant", title: "Reporter", description: "Tracks releases",
      soul: "Summarize public release notes. Draft in /Users/fixture-author/reports. Ask fixture-author@fixture.company.",
      appearance: { color: "cyan" }, approval: "auto" }],
  } });
  const files = writeShareFolder(source, "bot");
  const manifest = files["bot.md"];
  assert.match(manifest, /^botmrr: 2$/m);
  files["bot.md"] = manifest.replace("botmrr: 2", "botmrr: 2\npublisher: {organization: fixture, name: Untrusted}");
  const route = "/api/share/import";
  const send = (base, sourceFiles, requestHeaders = headers, path = route) => request(base, path, {
    method: "POST", headers: requestHeaders, body: JSON.stringify({ files: sourceFiles }),
  });
  const local = (base, folder, preview = false, requestHeaders = headers) => request(base, route + (preview ? "?preview=1" : ""), {
    method: "POST", headers: requestHeaders, body: JSON.stringify({ path: folder }),
  });
  const inputDir = join(root, "input");
  await mkdir(inputDir);
  const inputManifest = join(inputDir, "bot.md");
  await writeFile(inputManifest, files["bot.md"]);
  const reply = "The installed bot ran the fixture";
  const engine = { FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify([reply]) };
  const configuredModel = { instanceId: "claude", model: "claude-sonnet-5-5" };
  const node = await nodeFixture(t, root, owner, engine, (config) => {
    config.defaultModelSelection = configuredModel;
  });
  rust = await rustFixture(t, root, owner, { ...engine, OMB_CONTRACT_ENGINE_NODE: process.execPath });
  const stream = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => stream.close());
  const hello = await stream.until((event) => event.kind === "hello");
  const nodeStream = await openSse(node.info.url + "/api/events?frames=thread");
  t.after(() => nodeStream.close());
  const untouched = await request(rust.url, snapshotPath);
  const preview = await send(rust.url, files, headers, route + "?preview=1");
  assert.equal(preview.status, 200);
  assert.equal(preview.body.details.bots[0].name, "Release assistant");
  assert.deepEqual(await local(rust.url, inputDir, true), preview);
  await rename(inputManifest, inputManifest + ".bak");
  await symlink(inputManifest + ".bak", inputManifest);
  assert.equal((await local(rust.url, inputDir, true)).status, 400, "preview must not follow a manifest symlink");
  assert.equal((await local(rust.url, inputDir)).status, 400, "install must not follow a manifest symlink");
  await unlink(inputManifest);
  await rename(inputManifest + ".bak", inputManifest);
  assert.ok((await send(rust.url, files, { "content-type": "application/json" })).status >= 400);
  assert.ok((await send(rust.url, files, { ...headers, origin: "https://untrusted.invalid" })).status >= 400);
  const withRoutine = manifest.replace("botmrr: 2", "botmrr: 2\nroutines:\n  - key: deferred");
  assert.equal((await send(rust.url, { "team.md": withRoutine })).status, 400);
  assert.equal((await send(node.info.url, { "team.md": withRoutine })).status, 400);
  const withTool = manifest.replace("botmrr: 2", "botmrr: 2\nconnections:\n  - key: injected");
  assert.equal((await send(rust.url, { "bot.md": withTool })).status, 422);
  const injectedModel = manifest.replace("botmrr: 2", "botmrr: 2\nmodelSelection: {instanceId: untrusted, model: untrusted}");
  assert.equal((await send(rust.url, { ...files, "bot.md": injectedModel })).status, 503, "the unknown field is dropped as in Node; the install then waits for a configured model");
  assert.equal((await send(rust.url, files)).status, 503);
  await writeFile(join(root, "config.json"), JSON.stringify({ defaultModelSelection: configuredModel }));
  const db = new DatabaseSync(join(root, "registry.db"));
  try {
    db.exec("CREATE TRIGGER reject_import BEFORE INSERT ON threads BEGIN SELECT RAISE(ABORT, 'fixture import rejected'); END;");
    assert.equal((await local(rust.url, inputDir)).status, 500);
    assert.equal(db.prepare("SELECT COUNT(*) AS rows FROM threads WHERE owner_id != ?").get(seed.bot).rows, 0);
    assert.equal(db.prepare("SELECT value FROM registry_meta WHERE key = 'undo'").get(), undefined);
  } finally {
    db.exec("DROP TRIGGER reject_import;");
    db.close();
  }
  assert.deepEqual(await request(rust.url, snapshotPath), untouched);
  assert.equal(stream.frames.length, 1);

  const expected = await send(node.info.url, files);
  const observed = await local(rust.url, inputDir);
  assert.equal(expected.status, 201, JSON.stringify(expected.body));
  assert.equal(observed.status, 201, JSON.stringify(observed.body));
  const portable = ({ bots, ...rest }) => ({
    ...rest,
    bots: bots.map(({ name, title, description, soul, soulHash, color, installedPackage, tasks, messages, mainThreadId, threadId }) => ({
      name, title, description, soul, soulHash, color,
      installedPackage: { ...installedPackage, installId: "<installation>" },
      sameMainThread: mainThreadId === threadId,
      tasks: tasks.map((task) => ({ title: task.title, sameThread: task.threadId === threadId })),
      messages,
    })),
  });
  assert.deepEqual(portable(observed.body), portable(expected.body));
  const fresh = observed.body.bots[0];
  const nodeBot = expected.body.bots[0];
  assert.deepEqual(fresh.modelSelection, configuredModel);
  assert.notDeepEqual(fresh.modelSelection, untouched.body.bots[0].modelSelection);
  assert.deepEqual(fresh.modelSelection, nodeBot.modelSelection);
  const nodeAdded = await nodeStream.until((event) => event.kind === "bot" &&
    event.bot?.id === nodeBot.id && event.bot.installedPackage?.id === "release-helper");
  assert.deepEqual(nodeAdded.bot.installedPackage, nodeBot.installedPackage);
  assert.equal(fresh.installedPackage.suggestedApproval, "auto");
  assert.equal(fresh.installedPackage.source, "file");
  assert.equal(fresh.installedPackage.publisher, undefined);
  assert.equal(fresh.approvalMode, "ask");
  assert.equal(fresh.tasks[0].approvalMode, "ask");
  assert.deepEqual(fresh.tasks[0].alwaysAllow, []);
  const added = await stream.until((event) => event.kind === "bot" && event.bot.id === fresh.id);
  assert.deepEqual(added.bot, fresh);
  const after = await request(rust.url, snapshotPath);
  assert.deepEqual(after.body.bots.map((bot) => bot.id), [fresh.id, seed.bot]);
  assert.deepEqual(after.body.computerControl[fresh.id], { held: false, helpReason: null });
  const resumed = await openSse(rust.url + "/api/events?frames=thread&since=" + encodeURIComponent(hello.cursor));
  t.after(() => resumed.close());
  assert.deepEqual(await resumed.until((event) => event.kind === "bot"), added);
  for (const [base, bot, events] of [[node.info.url, nodeBot, nodeStream], [rust.url, fresh, stream]]) {
    const sent = await request(base, "/api/bots/" + bot.id + "/messages", {
      method: "POST", headers: { ...headers, origin: base }, body: JSON.stringify({
        threadId: bot.threadId, text: "Summarize the next release", sendId: randomUUID(),
      }),
    });
    assert.equal(sent.status, 202, JSON.stringify(sent.body));
    await events.until((event) => event.kind === "message" && event.message?.text === reply);
  }
  nodeStream.close();
  const task = await request(rust.url, "/api/bots/" + fresh.id + "/tasks", {
    method: "POST", headers, body: JSON.stringify({ title: "Created on Rust", select: false, approvalMode: "ask" }),
  });
  assert.equal(task.status, 201, JSON.stringify(task.body));

  const exportPath = "/api/share/export";
  const make = (base, botId, requestHeaders = headers) => request(base, exportPath, {
    method: "POST", headers: requestHeaders, body: JSON.stringify({ botId }),
  });
  const adminless = { "content-type": "application/json" };
  assert.ok((await make(rust.url, fresh.id, adminless)).status >= 400);
  assert.ok((await make(rust.url, fresh.id, { ...headers, origin: "https://untrusted.invalid" })).status >= 400);
  assert.equal((await make(rust.url, randomUUID())).status, 404);
  assert.equal((await make(rust.url, seed.bot)).status, 201);
  await writeFile(join(root, "routines.json"), "[]");
  assert.equal((await make(rust.url, fresh.id)).status, 422);
  await unlink(join(root, "routines.json"));
  const nodeCard = await make(node.info.url, nodeBot.id);
  const rustCard = await make(rust.url, fresh.id);
  assert.equal(nodeCard.status, 201, JSON.stringify(nodeCard.body));
  assert.equal(rustCard.status, 201, JSON.stringify(rustCard.body));
  const portableCard = ({ id, fallback, ...rest }, expectedFallback) => {
    assert.match(id, /^[a-f0-9]{16}$/);
    assert.equal(fallback, expectedFallback);
    return rest;
  };
  assert.deepEqual(portableCard(rustCard.body, "unavailable"), portableCard(nodeCard.body, "sign_in"));
  assert.deepEqual((await make(rust.url, fresh.id)).body, rustCard.body);
  const downloadPath = (card) => "/api/share/" + card.id + "/download";
  const download = async (base, card) => {
    const response = await fetch(base + downloadPath(card), { headers, signal: AbortSignal.timeout(5_000) });
    assert.equal(response.status, 200, await response.clone().text());
    assert.equal(response.headers.get("content-type"), "application/zip");
    assert.equal(response.headers.get("cache-control"), "no-store");
    assert.equal(response.headers.get("content-disposition"), 'attachment; filename="release-helper.zip"');
    const bytes = Buffer.from(await response.arrayBuffer());
    assert.equal(Number(response.headers.get("content-length")), bytes.length);
    const offset = 30 + bytes.readUInt16LE(26);
    const markdown = bytes.subarray(offset, offset + bytes.readUInt32LE(22)).toString("utf8");
    assert.deepEqual(bytes, zipFolder("release-helper", { "bot.md": markdown }));
    return markdown;
  };
  const beforeDownload = await fetch(rust.url + downloadPath(rustCard.body), { signal: AbortSignal.timeout(5_000) });
  assert.equal(beforeDownload.status, 403);
  await beforeDownload.arrayBuffer();
  const expectedMarkdown = await download(node.info.url, nodeCard.body);
  const actualMarkdown = await download(rust.url, rustCard.body);
  const indexPath = join(root, "share", "templates.json");
  const index = JSON.parse(await readFile(indexPath, "utf8"));
  assert.equal(index.version, 1);
  const { dir } = index.templates.find((row) => row.id === rustCard.body.id);
  const manifestPath = join(dir, "bot.md");
  await rename(manifestPath, manifestPath + ".safe");
  await symlink(manifestPath + ".safe", manifestPath);
  assert.equal((await request(rust.url, "/api/share/" + rustCard.body.id, { headers })).status, 503);
  await unlink(manifestPath);
  await rename(manifestPath + ".safe", manifestPath);
  await writeFile(manifestPath, actualMarkdown + "\ntampered");
  assert.equal((await request(rust.url, "/api/share/" + rustCard.body.id, { headers })).status, 503);
  await writeFile(manifestPath, actualMarkdown);
  const parseExport = (markdown) => readShareFolder({ "release-helper/bot.md": markdown }).document;
  const exported = parseExport(actualMarkdown);
  assert.deepEqual(exported, parseExport(expectedMarkdown));
  const save = (base, card, path, requestHeaders = headers) => request(base, "/api/share/" + card.id + "/save", {
    method: "POST", headers: requestHeaders, body: JSON.stringify({ path }),
  });
  const selected = join(root, "selected");
  const selectedNode = join(root, "selected-node");
  const alias = join(root, "folder-picker-alias");
  const unrelated = join(root, "must-not-change.txt");
  await mkdir(selected);
  await mkdir(selectedNode);
  await symlink(selected, alias);
  await writeFile(unrelated, "unrelated");
  assert.ok((await save(rust.url, rustCard.body, alias, adminless)).status >= 400);
  assert.ok((await save(rust.url, rustCard.body, alias, { ...headers, origin: "https://untrusted.invalid" })).status >= 400);
  const savedFolder = join(selected, "release-helper");
  await assert.rejects(access(savedFolder), { code: "ENOENT" });
  for (const path of ["relative", unrelated, join(root, "missing")]) {
    assert.deepEqual(await save(rust.url, rustCard.body, path), await save(node.info.url, nodeCard.body, path));
  }
  await symlink(selectedNode, savedFolder);
  assert.equal((await save(rust.url, rustCard.body, alias)).status, 400);
  assert.equal(await readlink(savedFolder), selectedNode);
  await assert.rejects(access(join(selectedNode, "bot.md")), { code: "ENOENT" });
  await unlink(savedFolder);
  await mkdir(savedFolder);
  const savedManifest = join(savedFolder, "bot.md");
  await run("mkfifo", [savedManifest]);
  assert.equal((await local(rust.url, savedFolder, true)).status, 400);
  await unlink(savedManifest);
  await writeFile(savedManifest, Buffer.alloc(4 * 1024 * 1024 + 1));
  assert.equal((await local(rust.url, savedFolder, true)).status, 413);
  await unlink(savedManifest);
  await symlink(unrelated, savedManifest);
  assert.equal((await save(rust.url, rustCard.body, alias)).status, 400);
  assert.equal(await readlink(savedManifest), unrelated);
  await unlink(savedManifest);
  await link(unrelated, savedManifest);
  await writeFile(join(savedFolder, "keep.txt"), "keep");
  assert.deepEqual(await save(rust.url, rustCard.body, alias), {
    status: 200, body: { path: join(await realpath(selected), "release-helper") },
  });
  assert.equal(await readFile(unrelated, "utf8"), "unrelated");
  assert.equal(await readFile(join(savedFolder, "keep.txt"), "utf8"), "keep");
  assert.equal(await readFile(savedManifest, "utf8"), actualMarkdown);
  const nodeSaved = await save(node.info.url, nodeCard.body, selectedNode);
  assert.equal(nodeSaved.status, 200);
  assert.deepEqual(parseExport(await readFile(join(nodeSaved.body.path, "bot.md"), "utf8")), exported);
  assert.equal(exported.package.release, "1.0.0");
  assert.equal(exported.package.agents[0].key, "helper");
  assert.equal(exported.package.agents[0].approval, undefined);
  assert.match(actualMarkdown, /~\/reports/);
  assert.match(actualMarkdown, /<email>/);
  for (const privateData of [reply, "Summarize the next release", "Created on Rust", owner, fresh.id,
    fresh.threadId, fresh.installedPackage.installId, configuredModel.model, "/Users/fixture-author", "fixture-author@fixture.company"]) {
    assert.equal(actualMarkdown.includes(privateData), false, privateData);
  }
  const rustDetails = await request(rust.url, "/api/share/" + rustCard.body.id, { headers });
  assert.equal(rustDetails.status, 200);
  assert.deepEqual(rustDetails.body.card, rustCard.body);
  const nodeDetails = await request(node.info.url, "/api/share/" + nodeCard.body.id, { headers });
  assert.equal(nodeDetails.status, 200);
  assert.deepEqual(rustDetails.body.details, nodeDetails.body.details);
  assert.deepEqual(rustDetails.body.details, (await send(rust.url, { "bot.md": actualMarkdown }, headers, route + "?preview=1")).body.details);
  assert.deepEqual(await local(rust.url, alias, true), await local(node.info.url, alias, true));
  assert.deepEqual((await local(rust.url, alias, true)).body.details, rustDetails.body.details);
  const legacy = join(selected, "botmrr.md");
  await writeFile(legacy, "Invalid legacy manifest");
  assert.equal((await local(node.info.url, alias, true)).status, 400);
  assert.equal((await local(rust.url, alias, true)).status, 400, "a root package takes precedence over a wrapper");
  await unlink(legacy);
  const legacyFolder = join(root, "legacy");
  await mkdir(legacyFolder);
  await writeFile(join(legacyFolder, "botmrr.md"), await readFile(
    upstreamPath("shared/package-fixtures/legacy-botmrr.v1.md"),
  ));
  const legacyPreview = await local(node.info.url, legacyFolder, true);
  assert.equal(legacyPreview.status, 200);
  assert.deepEqual(await local(rust.url, legacyFolder, true), legacyPreview);
  assert.equal((await local(rust.url, legacyFolder)).status, 422);
  await unlink(join(legacyFolder, "botmrr.md"));
  const olderJsonFolder = join(legacyFolder, "exported");
  await mkdir(olderJsonFolder);
  await writeFile(join(olderJsonFolder, "signal.openmaus.json"), await readFile(
    upstreamPath("shared/package-fixtures/legacy-team.v1.json"),
  ));
  assert.deepEqual(await local(rust.url, legacyFolder, true), legacyPreview);
  assert.deepEqual(await local(node.info.url, legacyFolder, true), legacyPreview);
  await unlink(join(olderJsonFolder, "signal.openmaus.json"));
  const teamJson = {
    format: "openmaus.team", version: 1, team: {
      name: "Legacy department",
      members: [
        { key: "ada", name: "Ada", soul: "Observe first.", appearance: { color: "cyan", mascotBody: "obj-book", mascotExpression: "happy" },
          approvalMode: "auto", connectorTools: { github: true }, mcpServers: ["untrusted"] },
        { key: "bea", name: "Bea", appearance: { color: "orange", mascotBody: "unknown-future-shape" } },
      ],
      room: { name: "Old room", defaultResponder: { kind: "member", member: "ada" } },
    },
  };
  const legacyTeamFile = join(olderJsonFolder, "team.mausteam.json");
  await writeFile(legacyTeamFile, JSON.stringify(teamJson));
  const teamJsonPreview = await local(node.info.url, legacyFolder, true);
  assert.equal(teamJsonPreview.status, 200);
  assert.deepEqual(await local(rust.url, legacyFolder, true), teamJsonPreview);
  const importedLegacyTeam = await local(node.info.url, legacyFolder);
  assert.equal(importedLegacyTeam.status, 201);
  assert.equal(importedLegacyTeam.body.section, "Legacy department");
  assert.deepEqual(importedLegacyTeam.body.groups, []);
  assert.equal(importedLegacyTeam.body.bots[0].section, importedLegacyTeam.body.section);
  assert.equal(importedLegacyTeam.body.bots[0].soul, "Observe first.");
  assert.equal(importedLegacyTeam.body.bots[0].installedPackage, undefined);
  const teamV2Files = { "team.mausteam.json": JSON.stringify({ ...teamJson, version: 2 }) };
  const importedAgain = await send(node.info.url, teamV2Files);
  assert.equal(importedAgain.status, 201);
  assert.equal(importedAgain.body.section, "Legacy department 2");
  assert.equal(importedAgain.body.bots[0].name, "Ada 2");
  const legacySnapshot = await request(node.info.url, snapshotPath, { headers });
  assert.ok(legacySnapshot.body.sections.includes("Legacy department"));
  assert.ok(legacySnapshot.body.sections.includes("Legacy department 2"));
  for (const path of ["relative", unrelated, join(root, "missing")]) {
    assert.deepEqual(await local(rust.url, path, true), await local(node.info.url, path, true));
  }
  const denied = await local(rust.url, alias, true, adminless);
  assert.equal(denied.status, 403);
  assert.deepEqual(await local(rust.url, join(root, "missing"), true, adminless), denied);
  assert.equal((await local(rust.url, alias, true, { ...headers, origin: "https://untrusted.invalid" })).status, 403);

  const team = JSON.parse(await readFile(upstreamPath("shared/package-fixtures/full-team.v2.json"), "utf8"));
  team.package.skills.entries[0].files = [{ path: "references/checklist.md", content: "# Checklist\n" }];
  const teamDir = join(root, "team-package");
  for (const [path, data] of Object.entries(writeShareFolder(parsePackageDocument(team), "department"))) {
    const target = join(teamDir, path);
    await mkdir(dirname(target), { recursive: true });
    await writeFile(target, data);
  }
  const teamPreview = await local(node.info.url, teamDir, true);
  assert.equal(teamPreview.status, 200, JSON.stringify(teamPreview.body));
  assert.ok(teamPreview.body.details.bots.some((bot) => bot.picture));
  assert.ok(teamPreview.body.details.skills.length > 0);
  assert.deepEqual(await local(rust.url, teamDir, true), teamPreview);
  assert.equal((await local(rust.url, teamDir)).status, 422);
  const sidecar = join(teamDir, "skills", team.package.skills.entries[0].name, "references/checklist.md");
  await rename(sidecar, sidecar + ".bak");
  await symlink(sidecar + ".bak", sidecar);
  assert.equal((await local(rust.url, teamDir, true)).status, 400);

  const nodeReimport = await local(node.info.url, alias);
  assert.equal(nodeReimport.status, 201, JSON.stringify(nodeReimport.body));
  const imported = nodeReimport.body.bots[0];
  assert.notEqual(imported.id, nodeBot.id);
  assert.deepEqual(imported.messages, []);
  assert.equal(imported.installedPackage.agentKey, "helper");
  assert.equal(imported.soul, exported.package.agents[0].soul);
  const reimportedStream = await openSse(node.info.url + "/api/events?frames=thread");
  t.after(() => reimportedStream.close());
  await reimportedStream.until((event) => event.kind === "hello");
  const ranReimport = await request(node.info.url, "/api/bots/" + imported.id + "/messages", {
    method: "POST", headers: { ...headers, origin: node.info.url }, body: JSON.stringify({
      threadId: imported.threadId, text: "Run the downloaded template", sendId: randomUUID(),
    }),
  });
  assert.equal(ranReimport.status, 202, JSON.stringify(ranReimport.body));
  await reimportedStream.until((event) => event.kind === "message" && event.message?.text === reply);
  reimportedStream.close();
  stream.close();
  resumed.close();
  await waitForExit(rust.child, { signal: "SIGTERM" });
  rust = await rustFixture(t, root, owner);
  const restarted = await request(rust.url, snapshotPath);
  assert.deepEqual(restarted.body.bots[0].installedPackage, fresh.installedPackage);
  assert.ok(restarted.body.bots[0].messages.some((message) => message.text === reply));
  assert.equal(await download(rust.url, rustCard.body), actualMarkdown);
  assert.deepEqual((await request(rust.url, "/api/share/" + rustCard.body.id, { headers })).body, rustDetails.body);
  await waitForExit(rust.child, { signal: "SIGTERM" });

  const reopenedDraft = await store(root, "inspect-template", rustCard.body.id);
  assert.deepEqual(reopenedDraft.card, rustCard.body);
  assert.deepEqual(reopenedDraft.details, rustDetails.body.details);
  assert.deepEqual(parseExport(reopenedDraft.files["bot.md"]), exported);
  assert.ok(JSON.parse(await readFile(indexPath, "utf8")).templates.find((row) => row.id === rustCard.body.id)
    .cards.some((card) => card.messageId === "node-rollback-card"));
  const reopened = await store(root, "inspect-bot-roster", fresh.name);
  const saved = reopened.bots.find((bot) => bot.id === fresh.id);
  assert.deepEqual(saved.installedPackage, fresh.installedPackage);
  assert.equal(saved.composio, false);
  assert.deepEqual(saved.connectorTools, {});
  assert.deepEqual(saved.mcpServers, []);
  assert.ok(saved.tasks.some((one) => one.threadId === task.body.task.threadId));
  assert.equal(reopened.messages.filter((message) => message.text === reply).length, 1);
  assert.equal(reopened.resumed.title, "Node after bot append");
  rust = await rustFixture(t, root, owner);
  assert.equal(await download(rust.url, rustCard.body), actualMarkdown);
  assert.deepEqual((await make(rust.url, fresh.id)).body, rustCard.body);
  const afterSwitchback = JSON.parse(await readFile(indexPath, "utf8")).templates.find((row) => row.id === rustCard.body.id);
  assert.ok(afterSwitchback.cards.some((card) => card.messageId === "node-rollback-card"));
  const stagedStream = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => stagedStream.close());
  await stagedStream.until((event) => event.kind === "hello");
  const beforeTeam = await request(rust.url, snapshotPath);
  const sectionFile = join(root, "section-contexts.json");
  const teamDb = new DatabaseSync(join(root, "registry.db"));
  try {
    const { rows } = teamDb.prepare("SELECT COUNT(*) AS rows FROM threads").get();
    teamDb.exec(`CREATE TRIGGER reject_second_department_row BEFORE INSERT ON threads
      WHEN (SELECT COUNT(*) FROM threads) > ${rows}
      BEGIN SELECT RAISE(ABORT, 'fixture department second row'); END;`);
    assert.equal((await local(rust.url, legacyFolder)).status, 500);
    assert.equal(teamDb.prepare("SELECT COUNT(*) AS rows FROM threads").get().rows, rows);
    assert.equal(teamDb.prepare("SELECT value FROM registry_meta WHERE key = 'undo'").get(), undefined);
  } finally {
    teamDb.exec("DROP TRIGGER reject_second_department_row;");
    teamDb.close();
  }
  assert.deepEqual(await request(rust.url, snapshotPath), beforeTeam);
  await assert.rejects(access(sectionFile), { code: "ENOENT" });
  assert.equal(stagedStream.frames.length, 1);

  const rustTeam = await local(rust.url, legacyFolder);
  assert.equal(rustTeam.status, 201, JSON.stringify(rustTeam.body));
  const departmentView = ({ bots, ...rest }) => ({
    ...rest,
    bots: bots.map(({ name, title, description, soul, color, mascotBody, mascotExpression, section, installedPackage, messages }) => ({
      name, title, description, soul, color, mascotBody, mascotExpression, section, installedPackage, messages,
    })),
  });
  for (const team of [importedLegacyTeam, importedAgain]) {
    assert.ok(team.body.bots.every((bot) => bot.approvalMode === "full"));
  }
  assert.deepEqual(departmentView(rustTeam.body), departmentView(importedLegacyTeam.body));
  const sectionFrame = await stagedStream.until((event) => event.kind === "sections");
  assert.deepEqual(sectionFrame.sections, ["Legacy department"]);
  for (const bot of rustTeam.body.bots) {
    const added = await stagedStream.until((event) => event.kind === "bot" && event.bot?.id === bot.id);
    assert.ok(added.seq > sectionFrame.seq);
    assert.deepEqual(added.bot, bot);
    assert.equal(bot.approvalMode, "ask");
    assert.deepEqual(bot.connectorTools, {});
  }
  const rustAgain = await send(rust.url, teamV2Files);
  assert.equal(rustAgain.status, 201);
  assert.ok(rustAgain.body.bots.every((bot) => bot.approvalMode === "ask"));
  assert.deepEqual(departmentView(rustAgain.body), departmentView(importedAgain.body));
  const sections = ["Legacy department", "Legacy department 2"];
  const sectionCatalog = JSON.parse(await readFile(sectionFile, "utf8"));
  assert.deepEqual(sectionCatalog.sections, sections);
  assert.equal(new Set(Object.values(sectionCatalog.memoryKeys)).size, 2);
  stagedStream.close();
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const nodeRestored = await store(root, "inspect-bot-roster", "Ada");
  assert.deepEqual(nodeRestored.sections, sections);
  assert.equal(nodeRestored.bots.find((bot) => bot.id === rustTeam.body.bots[0].id).section, sections[0]);
  assert.equal(nodeRestored.resumed.title, "Node after bot append");
  assert.deepEqual(JSON.parse(await readFile(sectionFile, "utf8")), sectionCatalog);
  rust = await rustFixture(t, root, owner);
  const restoredTeam = (await request(rust.url, snapshotPath)).body;
  assert.deepEqual(restoredTeam.sections, sections);
  assert.ok(restoredTeam.bots.find((bot) => bot.id === rustTeam.body.bots[0].id)
    .tasks.some((item) => item.threadId === nodeRestored.resumed.threadId));
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const [nodeInjected, rustInjected] = [await send(node.info.url, { ...files, "bot.md": injectedModel }), await send(rust.url, { ...files, "bot.md": injectedModel })];
  assert.equal(nodeInjected.status, 201, JSON.stringify(nodeInjected.body));
  assert.equal(rustInjected.status, 201, JSON.stringify(rustInjected.body));
  assert.deepEqual(nodeInjected.body.bots[0].modelSelection, configuredModel, "Node ignores an unknown modelSelection in a package");
  assert.deepEqual(rustInjected.body.bots[0].modelSelection, configuredModel, "Rust ignores it as well");
  assert.ok(!JSON.stringify(rustInjected.body).includes("untrusted"), "the unknown field is neither stored nor returned");
});

test("a BotMRR team with skills and paused routines installs on Rust and reads back on Node", {
  skip: process.platform === "win32", timeout: 60_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-team-skills-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const torqueMd = "---\nname: torque-specs\ndescription: Torque values for the bench\n---\n\n# Torque\n\n30 Nm on every bolt.\n";
  const spareMd = "---\nname: spare-manual\ndescription: Spare parts manual\n---\n\n# Spare\n\nKeep a spare board.\n";
  const source = parsePackageDocument({ format: "openmaus.package", version: 2, package: {
    id: "repair-desk", release: "1.2.0", name: "Repair Desk", tagline: "Fixes hardware",
    summary: "A team that fixes hardware", category: "Testing", author: { name: "Fixture author" },
    license: "MIT", outcomes: ["Fixed hardware"], setupMinutes: 3,
    requirements: { apps: [], capabilities: [] },
    team: { name: "Repair Ops", leader: "lead" },
    agents: [
      { key: "lead", name: "Lead tech", soul: "Fix hardware.", appearance: { color: "cyan" }, skills: ["torque-specs"] },
      { key: "scout", name: "Scout", soul: "Scout parts.", appearance: { color: "green" } },
    ],
    skills: { version: 1, entries: [
      { name: "torque-specs", description: "Torque values for the bench", instructions: torqueMd },
      { name: "spare-manual", description: "Spare parts manual", instructions: spareMd },
    ] },
    rooms: [{ key: "bench", name: "Bench", members: ["lead", "scout"], bulletin: "Fix here.",
      defaultResponder: { kind: "agent", agent: "lead" } }],
    routines: [
      { key: "daily", name: "Daily check", agent: "lead", prompt: "Check the bench", runOn: "maus",
        schedule: { type: "daily", time: "09:00", weekdays: [1, 2, 3] },
        durationMinutes: 30, timeoutMinutes: 600, enabledAfterInstall: false },
      { key: "goal", name: "Bench goal", agent: "lead", room: "bench", prompt: "Coordinate the fix", runOn: "maus",
        schedule: { type: "interval", everyMinutes: 60, anchorAt: 1_700_000_000_000 },
        durationMinutes: 30, overlap: "queue", enabledAfterInstall: false },
    ],
  } });
  const files = writeShareFolder(source, "department");
  const send = (base, packageFiles = files, auth = headers) => request(base, "/api/share/import", {
    method: "POST", headers: auth, body: JSON.stringify({ files: packageFiles }),
  });
  const configuredModel = { instanceId: "claude", model: "claude-sonnet-5-5" };
  await writeFile(join(root, "config.json"), JSON.stringify({ defaultModelSelection: configuredModel }));
  const reply = "The installed team ran the fixture";
  const engine = { FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify([reply]) };
  const node = await nodeFixture(t, root, owner, engine, (config) => {
    config.defaultModelSelection = configuredModel;
  });
  rust = await rustFixture(t, root, owner, { ...engine, OMB_CONTRACT_ENGINE_NODE: process.execPath });
  const beforeRust = await request(rust.url, snapshotPath);

  const nameMismatch = { ...files, "skills/torque-specs/SKILL.md": spareMd };
  assert.equal((await send(node.info.url, nameMismatch)).status, 400);
  assert.equal((await send(rust.url, nameMismatch)).status, 400);
  assert.deepEqual(await request(rust.url, snapshotPath), beforeRust);
  const noRoutines = await readFile(join(root, "routines.json"), "utf8").catch(() => null);
  assert.equal(noRoutines, null);
  const noSkills = await readdir(join(root, "skill-state")).catch(() => null);
  assert.equal(noSkills, null);

  const expected = await send(node.info.url);
  const observed = await send(rust.url);
  assert.equal(expected.status, 201, JSON.stringify(expected.body));
  assert.equal(observed.status, 201, JSON.stringify(observed.body));
  assert.deepEqual(observed.body.offeredSkills, ["spare-manual"]);
  assert.deepEqual(expected.body.offeredSkills, ["spare-manual"]);
  assert.deepEqual(observed.body.skipped, [{ part: "routines[daily].timeoutMinutes", reason: "run_limit_adjusted" }]);
  assert.deepEqual(observed.body.skipped, expected.body.skipped);
  assert.equal(observed.body.section, expected.body.section);
  const portableBots = (body) => body.bots.map((bot) => ({
    name: bot.name, section: bot.section,
    model: bot.modelSelection, package: { ...bot.installedPackage, installId: "<installation>" },
  }));
  assert.deepEqual(portableBots(observed.body), portableBots(expected.body));
  assert.ok(observed.body.bots.every((bot) => bot.approvalMode === "ask"));
  assert.ok(expected.body.bots.every((bot) => bot.approvalMode === "full"));
  const portableRoutines = (body) => body.routines.map((row) => ({
    name: row.name, prompt: row.prompt, target: row.target,
    agent: body.bots.find((bot) => bot.id === row.botId).installedPackage.agentKey,
    room: row.groupId ? body.groups.find((group) => group.id === row.groupId).name : null,
    runOn: row.runOn, enabled: row.enabled, schedule: row.schedule,
    durationMinutes: row.durationMinutes, timeoutMinutes: row.timeoutMinutes ?? null,
    overlap: row.overlap ?? null, continuity: row.continuity ?? null,
    sameConversation: row.sameConversation ?? null, runOnStartup: row.runOnStartup ?? null,
  })).sort((a, b) => (a.name < b.name ? -1 : 1));
  assert.deepEqual(portableRoutines(observed.body), portableRoutines(expected.body));
  assert.deepEqual(portableRoutines(observed.body), [
    { name: "Bench goal", prompt: "Coordinate the fix", target: "room-goal", agent: "lead", room: "Bench",
      runOn: "maus", enabled: false,
      schedule: { type: "interval", everyMinutes: 60, anchorAt: 1_700_000_000_000 },
      durationMinutes: 30, timeoutMinutes: null, overlap: "queue", continuity: null,
      sameConversation: null, runOnStartup: null },
    { name: "Daily check", prompt: "Check the bench", target: "bot", agent: "lead", room: null,
      runOn: "maus", enabled: false,
      schedule: { type: "daily", time: "09:00", weekdays: [1, 2, 3] },
      durationMinutes: 30, timeoutMinutes: 240, overlap: null, continuity: null,
      sameConversation: true, runOnStartup: null },
  ]);

  const portableSkills = (rows) => rows.map((skill) => ({
    name: skill.name, description: skill.description, enabled: skill.enabled, source: skill.source,
  })).sort((a, b) => (a.name < b.name ? -1 : 1));
  const lead = expected.body.bots.find((bot) => bot.installedPackage.agentKey === "lead");
  const nodeSkills = await request(node.info.url, `/api/bots/${lead.id}/skills`, { headers });
  assert.equal(nodeSkills.status, 200);
  assert.deepEqual(portableSkills(nodeSkills.body.skills), [
    { name: "torque-specs", description: "Torque values for the bench", enabled: false, source: "package:repair-desk" },
  ]);
  const nodeRoutines = await request(node.info.url, "/api/routines", { headers });
  assert.equal(nodeRoutines.status, 200);
  assert.equal(nodeRoutines.body.routines.length, 2);
  assert.ok(nodeRoutines.body.routines.every((row) => row.enabled === false));

  const rustLead = observed.body.bots.find((bot) => bot.installedPackage.agentKey === "lead");
  const manifest = JSON.parse(await readFile(join(root, "skill-state", rustLead.id, "skills.json"), "utf8"));
  assert.equal(manifest["torque-specs"].enabled, false);
  assert.equal(manifest["torque-specs"].source, "package:repair-desk");
  assert.equal(manifest["torque-specs"].description, "Torque values for the bench");
  assert.equal(
    await readFile(join(root, "workspaces", rustLead.id, "skills", "torque-specs", "SKILL.md"), "utf8"),
    torqueMd,
  );
  const stored = JSON.parse(await readFile(join(root, "routines.json"), "utf8"));
  assert.equal(stored.routines.length, 2);
  assert.ok(stored.routines.every((row) => row.enabled === false && row.nextRunAt === null));
  const afterInstall = await request(rust.url, snapshotPath);

  const cronFiles = writeShareFolder(parsePackageDocument({
    ...JSON.parse(JSON.stringify(source)),
    package: {
      ...source.package,
      routines: [{ key: "c", name: "Cron", agent: "lead", prompt: "Tick", runOn: "maus",
        schedule: { type: "cron", expression: "0 9 * * 1", timeZone: "UTC" },
        durationMinutes: 30, enabledAfterInstall: false }],
    },
  }), "department");
  assert.equal((await send(node.info.url, cronFiles)).status, 201);
  assert.equal((await send(rust.url, cronFiles)).status, 422);
  assert.deepEqual(await request(rust.url, snapshotPath), afterInstall);
  assert.equal(JSON.parse(await readFile(join(root, "routines.json"), "utf8")).routines.length, 2);

  const stream = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => stream.close());
  await stream.until((event) => event.kind === "hello");
  const sent = await request(rust.url, "/api/bots/" + rustLead.id + "/messages", {
    method: "POST", headers: { ...headers, origin: rust.url }, body: JSON.stringify({
      threadId: rustLead.threadId, text: "Fix the bench", sendId: randomUUID(),
    }),
  });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  await stream.until((event) => event.kind === "message" && event.message?.text === reply);
  stream.close();
  await waitForExit(rust.child, { signal: "SIGTERM" });

  const roster = { starter: seed.bot, members: [seed.bot, ...observed.body.bots.map((bot) => bot.id)] };
  const reopened = await nodeFixture(t, root, owner, engine, (config, dir) => {
    copyFileSync(join(root, "routines.json"), join(dir, "routines.json"));
    cpSync(join(root, "skill-state"), join(dir, "skill-state"), { recursive: true });
    cpSync(join(root, "workspaces"), join(dir, "workspaces"), { recursive: true });
  }, roster);
  const reopenedSkills = await request(reopened.info.url, `/api/bots/${rustLead.id}/skills`, { headers });
  assert.equal(reopenedSkills.status, 200);
  assert.deepEqual(portableSkills(reopenedSkills.body.skills), [
    { name: "torque-specs", description: "Torque values for the bench", enabled: false, source: "package:repair-desk" },
  ]);
  const reopenedRoutines = await request(reopened.info.url, "/api/routines", { headers });
  assert.equal(reopenedRoutines.status, 200);
  assert.equal(reopenedRoutines.body.routines.length, 2);
  assert.ok(reopenedRoutines.body.routines.every((row) => row.enabled === false));
  assert.deepEqual(
    reopenedRoutines.body.routines.map((row) => row.schedule).sort((a, b) => (a.type < b.type ? -1 : 1)),
    [{ type: "daily", time: "09:00", weekdays: [1, 2, 3] },
     { type: "interval", everyMinutes: 60, anchorAt: 1_700_000_000_000 }],
  );

  rust = await rustFixture(t, root, owner);
  const restored = await request(rust.url, snapshotPath);
  assert.ok(restored.body.bots.some((bot) => bot.id === rustLead.id));
  const reread = JSON.parse(await readFile(join(root, "routines.json"), "utf8"));
  assert.equal(reread.routines.length, 2);
  await waitForExit(rust.child, { signal: "SIGTERM" });
});

test("a BotMRR team installs its rooms atomically and Node can resume them", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-team-rooms-"));
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  let rust;
  await store(root, "seed-http", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const model = { instanceId: "claude", model: "claude-sonnet-5-5" };
  await writeFile(join(root, "config.json"), JSON.stringify({ defaultModelSelection: model }));
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const source = parsePackageDocument({ format: "openmaus.package", version: 2, package: {
    id: "release-desk", release: "1.2.3", name: "Release Desk", tagline: "Coordinates releases",
    summary: "A team with two rooms", category: "Testing", author: { name: "Fixture author" },
    license: "MIT", outcomes: ["Release notes"], setupMinutes: 2,
    requirements: { apps: [], capabilities: [] },
    team: { name: "Release Ops", leader: "scout" },
    agents: [
      { key: "scout", name: "Scout", title: "Reporter", soul: "Read release notes.", appearance: { color: "cyan" } },
      { key: "editor", name: "Editor", title: "Editor", soul: "Edit release notes.", appearance: { color: "green" } },
    ],
    rooms: [
      { key: "desk", name: "Shared desk", members: ["scout", "editor"], bulletin: "Coordinate changes.",
        defaultResponder: { kind: "agent", agent: "scout" } },
      { key: "drafts", name: "Draft review", members: ["editor"], bulletin: "Review drafts.",
        defaultResponder: { kind: "agent", agent: "editor" } },
    ],
  } });
  const files = writeShareFolder(source, "department");
  const send = (url, packageFiles = files, auth = headers) => request(url, "/api/share/import", {
    method: "POST", headers: auth, body: JSON.stringify({ files: packageFiles }),
  });
  const node = await nodeFixture(t, root, owner, { OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken }, (config) => { config.defaultModelSelection = model; });
  rust = await rustFixture(t, root, owner);
  const stream = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => stream.close());
  await stream.until((event) => event.kind === "hello");
  const initial = await request(rust.url, snapshotPath);
  const initialRosters = await Promise.all(["bots.json", "groups.json"].map((name) => readFile(join(root, name))));
  assert.ok((await send(rust.url, files, { "content-type": "application/json" })).status >= 400);
  const bad = files["team.md"].replace(/agent: editor(\r?\n|$)/, "agent: scout$1");
  assert.notEqual(bad, files["team.md"]);
  assert.equal((await send(rust.url, { ...files, "team.md": bad })).status, 400);
  const db = new DatabaseSync(join(root, "registry.db"));
  try {
    db.exec(`CREATE TRIGGER reject_room BEFORE INSERT ON threads
      WHEN NEW.owner_kind = 'group' AND EXISTS (SELECT 1 FROM threads WHERE owner_kind = 'group')
      BEGIN SELECT RAISE(ABORT, 'fixture room rejected'); END;`);
    assert.equal((await send(rust.url)).status, 500);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM threads WHERE owner_kind = 'group'").get().n, 0);
    assert.equal(db.prepare("SELECT value FROM registry_meta WHERE key = 'undo'").get(), undefined);
    assert.deepEqual(await request(rust.url, snapshotPath), initial);
    assert.deepEqual(await Promise.all(["bots.json", "groups.json"].map((name) => readFile(join(root, name)))), initialRosters);
  } finally {
    db.exec("DROP TRIGGER reject_room;");
    db.close();
  }
  const expected = await send(node.info.url);
  const actual = await send(rust.url);
  assert.equal(expected.status, 201, JSON.stringify(expected.body));
  assert.equal(actual.status, 201, JSON.stringify(actual.body));
  const normalizeTeam = ({ name, section, bots, groups }) => {
    const names = new Map(bots.map((bot) => [bot.id, bot.name]));
    return {
      name, section,
      bots: bots.map((bot) => ({ name: bot.name, section: bot.section, chief: Boolean(bot.chiefOfStaff) })),
      rooms: groups.map((room) => ({
        name: room.name, section: room.section, members: room.memberIds.map((id) => names.get(id)),
        bulletin: room.bulletin, responder: room.defaultResponder.kind,
        lead: names.get(room.defaultResponder.botId),
        active: room.tasks.find((task) => task.threadId === room.threadId)?.title,
        messages: room.messages,
      })),
    };
  };
  assert.deepEqual(normalizeTeam(actual.body), normalizeTeam(expected.body));
  const emptySummary = await request(node.info.url, `/api/groups/${expected.body.groups[1].id}/threads/summary`, { headers });
  assert.deepEqual(emptySummary, {
    status: 200, body: { threads: [{ threadId: expected.body.groups[1].threadId, first: null, replies: 0, lastReplyAt: null, repliers: [] }] },
  });
  assert.ok(actual.body.bots.every((bot) => bot.approvalMode === "ask"));
  assert.equal(actual.body.bots[0].installedPackage.installId, actual.body.bots[1].installedPackage.installId);
  assert.ok(actual.body.bots[0].installedPackage.installId);
  const first = await stream.until((event) => ["sections", "bot", "group"].includes(event.kind));
  assert.equal(first.kind, "sections");
  const snapshot = await request(rust.url, snapshotPath);
  assert.equal(snapshot.status, 200);
  for (const room of actual.body.groups) {
    const event = await stream.until((event) => event.kind === "group" && event.group.id === room.id);
    assert.deepEqual(event.group, room);
    assert.deepEqual(snapshot.body.groups.find((group) => group.id === room.id), {
      ...room, hasMore: false, activeLeafId: null,
    });
  }
  await stream.close();
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const nodeReopen = await store(root, "inspect-room-roster", "Shared desk");
  assert.equal(nodeReopen.undo, null);
  assert.ok(nodeReopen.sections.includes(actual.body.section));
  assert.equal(nodeReopen.resumed.title, "Node after room import");
  const fleet = join(root, "companion");
  const script = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
  const { stdout } = await run(process.execPath, [script, "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: fleet }, timeout: 10_000,
  });
  const device = JSON.parse(stdout);
  rust = await rustFixture(t, root, owner, { OMB_CONTRACT_COMPANION_DIR: fleet }, companionToken);
  const legacy = await pairReferencePhone(t, rust.url, companionToken);
  const legacySession = await legacy.connect(legacy.token);
  const remoteStatic = Buffer.from(device.key, "base64url");
  const direct = await dial({
    url: rust.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
    remoteStatic, psk: psk(credentialHash(device.token), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
  });
  t.after(() => { direct.shutdown(); legacySession.shutdown(); });
  const reopened = await request(rust.url, snapshotPath);
  assert.equal(reopened.status, 200);
  const resumed = reopened.body.groups.find((room) => room.name === "Shared desk");
  assert.ok(resumed.tasks.some((task) => task.threadId === nodeReopen.resumed.threadId));
  assert.equal(resumed.messages.at(-1).text, "Node wrote in the room");
  assert.equal(resumed.activeLeafId, resumed.messages.at(-1).id);
  assert.equal(resumed.hasMore, false);

  const summaryPath = `/api/groups/${resumed.id}/threads/summary`;
  const archived = nodeReopen.groups.find(({ id }) => id === resumed.id).tasks.find((task) => task.archivedAt);
  for (const query of ["", "?archived=0", "?archived=1"]) {
    const threads = nodeReopen.roomSummaries.filter(({ threadId }) => query === "?archived=1" || threadId !== archived.threadId);
    const saved = threads.find(({ threadId }) => threadId === archived.threadId);
    if (query === "?archived=1") {
      assert.deepEqual(saved.first, { text: "z".repeat(399) + "🐭", clipped: true, speaker: { person: {} }, at: saved.first.at });
      assert.equal(saved.replies, 2);
      assert.deepEqual(saved.latest.map(({ text }) => text), ["edited question", "a".repeat(199) + "🐭"]);
      assert.equal(saved.latest.at(-1).clipped, true);
      assert.deepEqual(saved.repliers, [{ botId: resumed.memberIds[0] }, { person: { id: "tester", name: "Tester" } }]);
    } else {
      assert.equal(saved, undefined);
    }
    const response = await fetch(rust.url + summaryPath + query, { headers, signal: AbortSignal.timeout(5_000) });
    assert.equal(response.status, 200);
    assert.deepEqual(await response.json(), { threads });
    if (query === "?archived=1") {
      const anotherDevice = await http(direct, "GET", summaryPath + query, { token: device.otherToken });
      assert.equal(anotherDevice.status, 401);
      for (const [session, token] of [[legacySession, legacy.token], [direct, device.token]]) {
        const phone = await http(session, "GET", summaryPath + query, { token });
        assert.equal(phone.status, 200, String(phone.body));
        assert.deepEqual(json(phone), { threads });
      }
    }
  }
  const emptyRoom = actual.body.groups.find(({ id }) => id !== resumed.id);
  assert.deepEqual(await request(rust.url, `/api/groups/${emptyRoom.id}/threads/summary`, { headers }), {
    status: 200, body: { threads: [{ threadId: emptyRoom.threadId, first: null, replies: 0, lastReplyAt: null, repliers: [] }] },
  });
  assert.deepEqual(await request(rust.url, `/api/groups/${randomUUID()}/threads/summary`, { headers }), {
    status: 404, body: { error: "no such room" },
  });
  assert.equal((await fetch(rust.url + summaryPath, { headers: { origin: "https://untrusted.invalid" } })).status, 403);

  const page = `/api/threads/${nodeReopen.resumed.threadId}/messages`;
  const [firstMessage, secondMessage, lastMessage] = nodeReopen.roomMessages;
  for (const [query, ids, hasMore] of [
    ["?limit=2", [secondMessage.id, lastMessage.id], true],
    ["?limit=2&before=" + lastMessage.id, [firstMessage.id, secondMessage.id], false],
    ["?limit=2&around=" + firstMessage.id, [firstMessage.id, secondMessage.id], false],
  ]) {
    const result = await request(rust.url, page + query);
    assert.equal(result.status, 200, query);
    assert.deepEqual(result.body.messages.map(({ id }) => id), ids, query);
    assert.equal(result.body.hasMore, hasMore, query);
    assert.equal(result.body.activeLeafId, lastMessage.id, query);
  }
  assert.deepEqual(await request(rust.url, page + "?before=" + resumed.messages.at(-1).id), {
    status: 404, body: { error: "no such message" },
  });
  assert.deepEqual(await request(rust.url, "/api/threads/" + randomUUID() + "/messages"), {
    status: 404, body: { error: "no such conversation" },
  });

  const nodeRoom = expected.body.groups.find(({ name }) => name === resumed.name);
  const streamAfterRestart = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => streamAfterRestart.close());
  await streamAfterRestart.until((event) => event.kind === "hello");
  const createRoomTask = (base, group, body, auth = headers) => fetch(`${base}/api/groups/${group}/tasks`, {
    method: "POST", headers: auth, body: JSON.stringify(body), signal: AbortSignal.timeout(5_000),
  });
  const read = async (response) => ({ status: response.status, body: await response.json() });
  assert.equal((await createRoomTask(rust.url, resumed.id, {}, { origin: "https://untrusted.invalid" })).status, 403);
  for (const body of [null, [], { title: 7 }, { title: null }, { activate: "yes" }, { sendId: "short" }]) {
    const nodeError = await read(await createRoomTask(node.info.url, nodeRoom.id, body));
    assert.equal(nodeError.status, 400, JSON.stringify(body));
    assert.deepEqual(await read(await createRoomTask(rust.url, resumed.id, body)), nodeError);
  }
  for (const [base, groupId] of [[node.info.url, nodeRoom.id], [rust.url, resumed.id]]) {
    const invalid = await read(await fetch(`${base}/api/groups/${groupId}/tasks`, {
      method: "POST", headers, body: "{", signal: AbortSignal.timeout(5_000),
    }));
    assert.deepEqual(invalid, { status: 400, body: { error: "invalid JSON body" } });
  }
  const requestId = randomUUID();
  const taskInput = { title: "  Desktop opened a background thread  ", activate: false, sendId: requestId };
  const transitions = await Promise.all([taskInput, taskInput].map(async (body) =>
    read(await createRoomTask(rust.url, resumed.id, body))));
  const created = transitions.find(({ status }) => status === 201).body;
  assert.deepEqual(transitions.map(({ status }) => status).sort(), [200, 201]);
  assert.deepEqual(transitions[0].body, transitions[1].body);
  const nodeCreated = await read(await createRoomTask(node.info.url, nodeRoom.id, taskInput));
  assert.equal(nodeCreated.status, 201);
  const normalized = ({ threadId, createdAt, updatedAt, creationKey, ...rest }, groupId, deviceId = null) => {
    assert.ok(threadId && Number.isSafeInteger(createdAt));
    assert.equal(updatedAt, createdAt);
    assert.equal(creationKey, createHash("sha256").update(JSON.stringify([groupId, ["loopback", null, deviceId], requestId])).digest("base64url"));
    return rest;
  };
  assert.deepEqual(normalized(created.task, resumed.id), normalized(nodeCreated.body.task, nodeRoom.id));
  assert.equal(created.group.threadId, resumed.threadId);
  const firstEvent = await streamAfterRestart.until((event) => event.kind === "group");
  assert.equal(firstEvent.group.tasks[0].threadId, created.task.threadId);
  assert.equal(Object.hasOwn(firstEvent.group, "messages"), false);

  const blocked = new DatabaseSync(join(root, "registry.db"));
  try {
    blocked.exec("CREATE TRIGGER reject_new_task BEFORE INSERT ON threads WHEN NEW.owner_kind = 'group' BEGIN SELECT RAISE(ABORT, 'fixture task rejected'); END");
    assert.equal((await createRoomTask(rust.url, resumed.id, { title: "Must never appear" })).status, 500);
    assert.deepEqual((await request(rust.url, snapshotPath)).body.groups.find(({ id }) => id === resumed.id).tasks,
      created.group.tasks);
  } finally {
    blocked.exec("DROP TRIGGER reject_new_task");
    blocked.close();
  }
  const referencePhone = await pairReferencePhone(t, node.info.url, companionToken);
  const nodeSession = await referencePhone.connect(referencePhone.token);
  const phoneTask = (session, token, groupId) => http(session, "POST", `/api/groups/${groupId}/tasks`, {
    token, headers: { "content-type": "application/json" }, body: JSON.stringify(taskInput),
  });
  const expectedMobile = await phoneTask(nodeSession, referencePhone.token, nodeRoom.id);
  assert.equal(expectedMobile.status, 201);
  assert.equal((await phoneTask(direct, device.otherToken, resumed.id)).status, 401);
  const directSnapshot = await http(direct, "GET", snapshotPath, { token: device.token });
  assert.equal(directSnapshot.status, 200);
  const mobileThreads = new Set([created.task.threadId]);
  for (const [session, token, id] of [[legacySession, legacy.token, legacy.device.id], [direct, device.token, device.device]]) {
    const mobile = await phoneTask(session, token, resumed.id);
    assert.equal(mobile.status, 201, String(mobile.body));
    const task = json(mobile).task;
    assert.ok(!mobileThreads.has(task.threadId));
    mobileThreads.add(task.threadId);
    assert.deepEqual(normalized(task, resumed.id, id), normalized(json(expectedMobile).task, nodeRoom.id, referencePhone.device.id));
    const duplicate = await phoneTask(session, token, resumed.id);
    assert.equal(duplicate.status, 200);
    assert.deepEqual(json(duplicate), json(mobile));
    await streamAfterRestart.until((event) => event.kind === "group" && event.group.tasks[0].threadId === task.threadId);
  }
  nodeSession.shutdown();
  const emptyRequest = { [tokenHeader]: owner };
  const selected = await read(await createRoomTask(rust.url, resumed.id, undefined, emptyRequest));
  const nodeSelected = await read(await createRoomTask(node.info.url, nodeRoom.id, undefined, emptyRequest));
  assert.equal(selected.status, 201);
  assert.equal(nodeSelected.status, 201);
  assert.equal(selected.body.group.threadId, selected.body.task.threadId);
  assert.equal(selected.body.task.title, nodeSelected.body.task.title);
  for (const key of ["messages", "activeLeafId", "hasMore"]) {
    assert.deepEqual(selected.body.group[key], nodeSelected.body.group[key], key);
  }
  const selectedEvent = await streamAfterRestart.until((event) => event.kind === "group" && event.group.threadId === selected.body.task.threadId);
  assert.deepEqual(selectedEvent.group, selected.body.group);
  const replayed = await replay(direct, device.token, json(directSnapshot).cursor, (event) =>
    event.kind === "group" && event.group.threadId === selected.body.task.threadId);
  const groupEvents = replayed.filter(({ kind }) => kind === "group");
  assert.equal(groupEvents.length, 3);
  assert.deepEqual(groupEvents.at(-1).group, selected.body.group);
  await streamAfterRestart.close();
  direct.shutdown();
  legacySession.shutdown();
  await waitForExit(rust.child, { signal: "SIGTERM" });
  rust = await rustFixture(t, root, owner, { OMB_CONTRACT_COMPANION_DIR: fleet }, companionToken);
  assert.deepEqual(await read(await createRoomTask(rust.url, resumed.id, taskInput)), {
    status: 200, body: { group: selected.body.group, task: created.task },
  });
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const afterRust = await store(root, "inspect-room-roster", "Shared desk");
  const reopenedRoom = afterRust.groups.find(({ id }) => id === resumed.id);
  assert.equal(reopenedRoom.threadId, selected.body.task.threadId);
  assert.deepEqual(reopenedRoom.tasks.filter(({ threadId }) => threadId === created.task.threadId), [created.task]);
  assert.ok(afterRust.resumed && afterRust.undo === null);
});

test("switching room threads reads the chosen branch and survives a Node rollback", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-room-switch-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const { bot, active, roomSwitch } = await store(root, "seed-room-switch", randomUUID());
  const { room, original, saved, leaf, otherThread } = roomSwitch;
  const db = new DatabaseSync(join(root, "messages.db"));
  try {
    const add = db.prepare(`INSERT INTO notification_log (id, at, kind, bot_id, bot_name, thread_id, title, body, group_id)
      VALUES (?, ?, 'attention', ?, 'Fixture Starter', ?, 'Saved response', 'A result', ?)`);
    add.run("room-read", Date.now(), bot, saved, room);
    add.run("room-unread", Date.now(), bot, original, room);
    db.exec("PRAGMA wal_checkpoint(TRUNCATE)");
  } finally { db.close(); }
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner };
  const node = await nodeFixture(t, root, owner, { OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken });
  const fleet = join(root, "companion");
  const script = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
  const { stdout } = await run(process.execPath, [script, "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: fleet }, timeout: 10_000,
  });
  const device = JSON.parse(stdout);
  const release = join(root, "release-engine");
  const draft = "The bot is still streaming";
  rust = await rustFixture(t, root, owner, {
    OMB_CONTRACT_COMPANION_DIR: fleet, OMB_CONTRACT_ENGINE_NODE: process.execPath,
    FAKE_CLAUDE_RELEASE: release, FAKE_CLAUDE_HANG_DELTA: draft,
    FAKE_CLAUDE_REPLIES: JSON.stringify(["A separate bot turn"]),
  }, companionToken);
  const stream = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => stream.close());
  await stream.until((event) => event.kind === "hello");
  const route = (thread, query = "") => `/api/groups/${room}/tasks/${thread}${query}`;
  const select = (url, thread, query, auth = headers) => request(url, route(thread, query), { method: "POST", headers: auth });
  const roomSnapshot = async () => (await request(rust.url, snapshotPath)).body.groups.find(({ id }) => id === room);
  const before = await roomSnapshot();
  assert.equal(before.threadId, original);
  assert.equal((await select(rust.url, saved, "", { origin: "https://untrusted.invalid" })).status, 403);
  for (const [thread, query] of [[saved, "?messages=-1"], [saved, "?messages=1.5"], [otherThread, ""]]) {
    const expected = await select(node.info.url, thread, query);
    assert.equal(expected.status, thread === saved ? 400 : 404);
    const response = await fetch(rust.url + route(thread, query), { method: "POST", headers, signal: AbortSignal.timeout(5_000) });
    assert.equal(response.status, expected.status);
    assert.deepEqual(await response.json(), expected.body);
    assert.deepEqual(await roomSnapshot(), before);
  }
  const fault = new DatabaseSync(join(root, "registry.db"));
  try {
    fault.exec("CREATE TRIGGER reject_room_selection BEFORE INSERT ON registry_meta WHEN NEW.key = 'undo' BEGIN SELECT RAISE(ABORT, 'fixture selection rejected'); END");
    assert.equal((await select(rust.url, saved, "?messages=2")).status, 500);
    assert.deepEqual(await roomSnapshot(), before);
  } finally {
    fault.exec("DROP TRIGGER reject_room_selection");
    fault.close();
  }
  const check = (result, query) => {
    assert.equal(result.status, 200);
    const { group } = result.body;
    assert.equal(group.threadId, saved);
    assert.equal(group.lastReadMessageId, leaf);
    assert.equal(group.unread, true);
    assert.equal(group.tasks.find(({ threadId }) => threadId === saved).unread, false);
    assert.equal(group.tasks.find(({ threadId }) => threadId === original).unread, true);
    if (query === "?messages=0") {
      assert.ok(!Object.hasOwn(group, "messages"));
    } else {
      assert.equal(group.activeLeafId, leaf);
      const screen = group.messages.find(({ id }) => id === leaf);
      assert.equal(screen.hasImage, query ? true : undefined);
      assert.equal(screen.png, query ? undefined : "c2NyZWVuIGZpeHR1cmU=");
    }
  };
  const sent = await request(rust.url, `/api/bots/${bot}/messages`, {
    method: "POST", headers: { ...headers, "content-type": "application/json" },
    body: JSON.stringify({ text: "Work while I switch rooms", sendId: randomUUID(), threadId: active }),
  });
  assert.equal(sent.status, 202);
  await stream.until((frame) => frame.kind === "runtime" && frame.event?.delta === draft);
  for (const query of ["?messages=2", "?messages=0", ""]) {
    const expected = await select(node.info.url, saved, query);
    check(expected, query);
    assert.deepEqual(await select(rust.url, saved, query), expected);
  }
  await writeFile(release, "release");
  const changed = await stream.until((event) => event.kind === "group" && event.group.threadId === saved && event.group.messages);
  assert.equal(changed.group.activeLeafId, leaf);
  const readFrame = await stream.until((event) => event.kind === "group" && event.group.lastReadMessageId === leaf);
  assert.ok(!Object.hasOwn(readFrame.group, "messages"));
  const savedFeed = await request(rust.url, "/api/notifications", { headers });
  const nodeFeed = await request(node.info.url, "/api/notifications", { headers });
  assert.deepEqual(savedFeed, nodeFeed);
  const readFlags = new DatabaseSync(join(root, "messages.db"));
  try {
    assert.deepEqual(readFlags.prepare("SELECT id, read FROM notification_log ORDER BY id").all().map(({ id, read }) => [id, read]),
      [["room-read", 1], ["room-unread", 0]]);
  } finally { readFlags.close(); }

  const legacy = await pairReferencePhone(t, rust.url, companionToken);
  const legacySession = await legacy.connect(legacy.token);
  const remoteStatic = Buffer.from(device.key, "base64url");
  const direct = await dial({
    url: rust.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT, remoteStatic,
    psk: psk(credentialHash(device.token), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
  });
  t.after(() => { direct.shutdown(); legacySession.shutdown(); });
  assert.equal((await http(direct, "POST", route(original, "?messages=0"), { token: device.otherToken })).status, 401);
  for (const [session, token] of [[legacySession, legacy.token], [direct, device.token]]) {
    const back = await http(session, "POST", route(original, "?messages=0"), { token });
    assert.equal(back.status, 200);
    assert.equal(json(back).group.threadId, original);
    assert.equal((await select(node.info.url, original, "?messages=0")).status, 200);
    const reopened = await http(session, "POST", route(saved, "?messages=2"), { token });
    assert.deepEqual({ status: reopened.status, body: json(reopened) }, await select(node.info.url, saved, "?messages=2"));
  }
  await stream.close();
  direct.shutdown();
  legacySession.shutdown();
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const previous = await store(root, "inspect-room-roster", "");
  const disk = previous.groups.find(({ id }) => id === room);
  assert.equal(previous.undo, null);
  assert.equal(disk.threadId, saved);
  assert.equal(disk.lastReadMessageId, leaf);
  assert.equal(disk.tasks.find(({ threadId }) => threadId === saved).lastReadMessageId, leaf);
  rust = await rustFixture(t, root, owner);
  assert.equal((await roomSnapshot()).threadId, saved);
});

test("a mentions-only room records unaddressed text without starting a turn", {
  skip: process.platform === "win32", timeout: 40_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-room-unaddressed-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const { roomSwitch: { room, saved, leaf, otherThread } } = await store(root, "seed-room-mentions", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const send = (base, body, auth = headers) => request(base, `/api/groups/${room}/messages`, {
    method: "POST", headers: auth, body: JSON.stringify(body),
  });
  const body = { text: "  A note for everyone to read later.  ", sendId: randomUUID() };
  const history = (base) => request(base, `/api/threads/${saved}/messages?limit=25`);
  const exercise = async (base, resend = () => send(base, body)) => {
    const stream = await openSse(base + "/api/events?frames=thread");
    try {
      await stream.until((frame) => frame.kind === "hello");
      const receipts = await Promise.all([send(base, body), resend()]);
      const [receipt] = receipts;
      assert.equal(receipt.status, 202, JSON.stringify(receipt.body));
      assert.deepEqual(receipts[1], receipt);
      const row = receipt.body.message;
      assert.equal(receipt.body.threadId, saved);
      assert.equal(row.parentId, leaf);
      assert.equal(row.text, body.text.trim());
      const published = await stream.until((frame) => frame.kind === "message"
        && frame.threadId === saved && frame.message.id === row.id);
      assert.deepEqual(published.message, row);
      const page = await history(base);
      assert.equal(page.body.activeLeafId, row.id);
      assert.deepEqual(page.body.messages.slice(4), [row]);
      const { body: snapshot } = await request(base, snapshotPath, { headers });
      const current = snapshot.groups.find(({ id }) => id === room);
      assert.equal(current.working, false);
      assert.equal(current.activeLeafId, row.id);
      const task = current.tasks.find(({ threadId }) => threadId === saved);
      assert.equal(task.updatedAt, row.at);
      assert.equal(task.lastThreadOrderAt, row.at);
      assert.equal(stream.frames.filter((frame) => frame.kind === "message" && frame.message.id === row.id).length, 1);
      assert.equal(stream.frames.some(({ kind, event }) => kind === "runtime" && event?.threadId === saved), false);
      assert.deepEqual(await send(base, { ...body, text: "Different note." }), {
        status: 409, body: { error: "sendId already belongs to another message" },
      });
      return { receipt, page };
    } finally {
      stream.close();
    }
  };
  const answer = "The requested room check is complete.";
  const engine = { FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify([answer]) };
  const nodeGate = join(root, "node-finish");
  const rustGate = join(root, "rust-finish");
  const node = await nodeFixture(t, root, owner, {
    ...engine, FAKE_CLAUDE_MODE: "slow", FAKE_CLAUDE_SLOW_FINISH_GATE: nodeGate,
  }, (config) => { config.threadTitles = { followUp: false }; });
  const expected = await exercise(node.info.url);
  const waiting = ["First note for later.", "Second note for later."].map((text) => ({ text, sendId: randomUUID() }));
  const whileBusy = async (base, gate) => {
    const stream = await openSse(base + "/api/events?frames=thread");
    try {
      await stream.until((frame) => frame.kind === "hello");
      assert.equal((await send(base, { text: "@Fixture Starter Please check the room." })).status, 202);
      await stream.until((frame) => frame.kind === "message" && frame.threadId === saved && frame.message.text === answer);
      const receipts = [];
      for (const note of waiting) {
        const receipt = await send(base, note);
        assert.equal(receipt.status, 202, JSON.stringify(receipt.body));
        assert.equal(receipt.body.queued, true);
        assert.equal(receipt.body.threadId, saved);
        assert.deepEqual(await send(base, note), receipt);
        receipts.push(receipt.body);
      }
      const pending = await history(base);
      assert.ok(waiting.every(({ sendId }) => !pending.body.messages.some((row) => row.sendId === sendId)));
      await writeFile(gate, "reply: The room check has settled.");
      const { message: digest } = await stream.until((frame) => frame.kind === "message"
        && frame.threadId === saved && frame.message.kind === "digest");
      let parent = digest.id;
      for (const [index, note] of waiting.entries()) {
        const { message } = await stream.until((frame) => frame.kind === "message"
          && frame.threadId === saved && frame.message.sendId === note.sendId);
        assert.equal(message.parentId, parent);
        assert.equal(message.queueId, receipts[index].queueId);
        assert.equal(message.text, note.text);
        assert.equal(message.role, "user");
        assert.deepEqual(await send(base, note), { status: 202, body: { ok: true, threadId: saved, message } });
        parent = message.id;
      }
      const page = await history(base);
      assert.equal(page.body.activeLeafId, parent);
      assert.deepEqual(page.body.messages.filter(({ role, at }) => role === "bot" && at > digest.at), []);
      const { body: snapshot } = await request(base, snapshotPath, { headers });
      assert.equal(snapshot.groups.find(({ id }) => id === room).working, false);
      return page;
    } finally {
      stream.close();
    }
  };
  await whileBusy(node.info.url, nodeGate);
  const fleet = join(root, "companion");
  const script = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
  const { stdout } = await run(process.execPath, [script, "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: fleet }, timeout: 10_000,
  });
  const { key, token, otherToken } = JSON.parse(stdout);
  rust = await rustFixture(t, root, owner, { ...engine, OMB_CONTRACT_ENGINE_NODE: process.execPath,
    FAKE_CLAUDE_SLOW_FINISH_GATE: rustGate, OMB_CONTRACT_COMPANION_DIR: fleet });
  const remoteStatic = Buffer.from(key, "base64url");
  const session = await dial({
    url: rust.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
    remoteStatic, psk: psk(credentialHash(token), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
  });
  t.after(() => session.close());
  const phone = async (bearer) => {
    const response = await http(session, "POST", `/api/groups/${room}/messages`, {
      token: bearer, headers: { "content-type": "application/json" }, body: JSON.stringify(body),
    });
    return { status: response.status, body: json(response) };
  };
  assert.equal((await phone(otherToken)).status, 401);
  assert.deepEqual(await send(rust.url, { ...body, threadId: otherThread }), await send(node.info.url, { ...body, threadId: otherThread }));
  assert.ok((await send(rust.url, body, { origin: "https://untrusted.invalid", "content-type": "application/json" })).status >= 400);
  const actual = await exercise(rust.url, () => phone(token));
  session.close();
  const normalize = ({ body: { message, ...rest } }) => ({ ...rest, message: { ...message, id: "", at: 0 } });
  assert.deepEqual(normalize(actual.receipt), normalize(expected.receipt));
  await assert.rejects(access(join(root, "fixture-engine-launches.jsonl")), { code: "ENOENT" });
  await whileBusy(rust.url, rustGate);
  await unlink(rustGate);
  const duringRecovery = { text: "Keep this queued note across a restart.", sendId: randomUUID() };
  const recovering = await openSse(rust.url + "/api/events?frames=thread");
  let pendingReceipt;
  try {
    await recovering.until((frame) => frame.kind === "hello");
    assert.equal((await send(rust.url, { text: "@Fixture Starter Please check the room again." })).status, 202);
    await recovering.until((frame) => frame.kind === "message" && frame.threadId === saved && frame.message.text === answer);
    pendingReceipt = await send(rust.url, duringRecovery);
    assert.equal(pendingReceipt.status, 202);
    assert.equal(pendingReceipt.body.queued, true);
    const db = new DatabaseSync(join(root, "messages.db"));
    try {
      db.exec(`CREATE TRIGGER reject_unaddressed_drain BEFORE DELETE ON chat_followups
        WHEN OLD.kind = 'channel' BEGIN SELECT RAISE(ABORT, 'fixture holds unaddressed drain'); END;`);
      await writeFile(rustGate, "reply: The second room check has settled.");
      await recovering.until((frame) => frame.kind === "runtime" && frame.event?.threadId === saved
        && frame.event.type === "turn.completed");
      assert.deepEqual(await send(rust.url, duringRecovery), pendingReceipt);
      await waitForExit(rust.child, { signal: "SIGTERM" });
    } finally {
      db.exec("DROP TRIGGER IF EXISTS reject_unaddressed_drain");
      db.close();
    }
  } finally {
    recovering.close();
  }
  const launches = await readFile(join(root, "fixture-engine-launches.jsonl"), "utf8");
  rust = await rustFixture(t, root, owner, { ...engine, OMB_CONTRACT_ENGINE_NODE: process.execPath });
  const settled = await waitFor(async () => {
    const page = await history(rust.url);
    return page.body.messages.some(({ sendId }) => sendId === duringRecovery.sendId) ? page : false;
  }, 3000);
  const restored = settled.body.messages.at(-1);
  assert.equal(restored.sendId, duringRecovery.sendId);
  assert.equal(restored.queueId, pendingReceipt.body.queueId);
  assert.equal(restored.parentId, settled.body.messages.at(-2).id);
  assert.equal(restored.id, settled.body.activeLeafId);
  assert.equal(settled.body.messages.at(-2).kind, "digest");
  const recoveredSnapshot = await request(rust.url, snapshotPath, { headers });
  assert.equal(recoveredSnapshot.body.groups.find(({ id }) => id === room).working, false);
  assert.equal(await readFile(join(root, "fixture-engine-launches.jsonl"), "utf8"), launches);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const predecessor = await nodeFixture(t, root, owner);
  assert.deepEqual(await history(predecessor.info.url), settled);
  assert.deepEqual(await send(predecessor.info.url, duringRecovery), {
    status: 202, body: { ok: true, threadId: saved, message: restored },
  });
  assert.deepEqual(await send(predecessor.info.url, body), actual.receipt);
  const next = await send(predecessor.info.url, { text: "A note from Node after rollback." });
  assert.equal(next.status, 202);
  assert.equal(next.body.message.parentId, settled.body.activeLeafId);
});

test("room mentions select the longest Unicode bot name and keep the receipt", {
  skip: process.platform === "win32", timeout: 40_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-room-mentions-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const { bot, roomSwitch: { room, saved, leaf, named } } = await store(root, "seed-room-mention-routing", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const roster = { starter: bot, members: [bot, ...named] };
  const owner = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const answer = "The addressed member processed the note.";
  const engine = { FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify([answer]) };
  const send = (base, body) => request(base, `/api/groups/${room}/messages`, {
    method: "POST", headers, body: JSON.stringify({ threadId: saved, ...body }),
  });
  const read = (base) => request(base, `/api/threads/${saved}/messages?limit=25`);
  const text = "【@éQUIPE Lead】 Can you check this? Contact user@example.test if needed.";
  const body = { text, sendId: randomUUID(), mentions: [named[0], named[1]] };
  const exercise = async (base, gate) => {
    assert.equal((await send(base, { text, mentions: ["invalid bot"] })).status, 400);
    assert.equal((await send(base, { text })).status, 409);
    const stream = await openSse(base + "/api/events?frames=thread");
    try {
      await stream.until((frame) => frame.kind === "hello");
      const receipt = await send(base, body);
      assert.equal(receipt.status, 202, JSON.stringify(receipt.body));
      assert.equal(receipt.body.message.parentId, leaf);
      assert.equal(receipt.body.message.text, text);
      assert.deepEqual(await send(base, { ...body, mentions: [named[2]] }), receipt);
      const { group } = await stream.until((frame) => frame.kind === "group" && frame.group.id === room
        && frame.group.tasks.some((task) => task.threadId === saved && task.busyBotId));
      assert.equal(group.tasks.find(({ threadId }) => threadId === saved).busyBotId, named[1]);
      await stream.until((frame) => frame.kind === "message" && frame.threadId === saved && frame.message.text === answer);
      const next = { text: "@Fixture Starter Next note for the regular room lead.", sendId: randomUUID() };
      const queued = await send(base, next);
      assert.equal(queued.status, 202);
      assert.equal(queued.body.queued, true);
      const steer = await request(base, `/api/groups/${room}/queue/${queued.body.queueId}/steer`, {
        method: "POST", headers, body: JSON.stringify({ threadId: saved }),
      });
      assert.deepEqual(steer, { status: 200, body: { ok: true, threadId: saved, queued: true, blockedBy: "addressee" } });
      await writeFile(gate, "reply: The room check is complete.");
      const { message: digest } = await stream.until((frame) => frame.kind === "message"
        && frame.threadId === saved && frame.message.kind === "digest");
      assert.equal(digest.from.botId, named[1]);
      const { message: final } = await stream.until((frame) => frame.kind === "message"
        && frame.threadId === saved && frame.message.kind === "digest" && frame.message.from.botId === bot);
      const page = await read(base);
      assert.equal(page.body.activeLeafId, final.id);
      const tail = page.body.messages.slice(4);
      assert.deepEqual(tail.filter(({ role }) => role === "user").map((row) => row.sendId), [body.sendId, next.sendId]);
      assert.equal(tail.find((row) => row.sendId === next.sendId).parentId, digest.id);
      assert.ok(tail.some((row) => row.text === answer && row.from?.botId === named[1]));
      return { receipt, page };
    } finally {
      stream.close();
    }
  };
  const nodeGate = join(root, "node-finish");
  const node = await nodeFixture(t, root, owner, { ...engine, FAKE_CLAUDE_MODE: "slow", FAKE_CLAUDE_SLOW_FINISH_GATE: nodeGate },
    (config) => { config.threadTitles = { followUp: false }; }, roster);
  await exercise(node.info.url, nodeGate);
  const rustGate = join(root, "rust-finish");
  rust = await rustFixture(t, root, owner, { ...engine, OMB_CONTRACT_ENGINE_NODE: process.execPath,
    FAKE_CLAUDE_SLOW_FINISH_GATE: rustGate });
  const unchanged = await read(rust.url);
  for (const unsupported of ["@Équipe stop", "@everyone join.", "@Équipe調査 look.", "@Équipe𐐀 look."]) {
    assert.equal((await send(rust.url, { text: unsupported })).status, 409);
  }
  assert.equal((await send(rust.url, {
    text: "@Équipe and @Équipe Lead, check this.", mentions: [named[1]],
  })).status, 409);
  assert.deepEqual(await read(rust.url), unchanged);
  const actual = await exercise(rust.url, rustGate);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const predecessor = await nodeFixture(t, root, owner, engine, undefined, roster);
  assert.deepEqual(await read(predecessor.info.url), actual.page);
  assert.deepEqual(await send(predecessor.info.url, body), actual.receipt);
});

test("a room streams its configured lead's answer on the requested thread and keeps its receipt", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-room-live-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const { bot, roomSwitch: { room, original, saved, leaf, otherThread, responder } } = await store(root, "seed-room-multi-chat", randomUUID());
  assert.notEqual(responder, bot);
  const roster = { starter: bot, members: [bot, responder] };
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const answer = "The room member answered";
  const engine = { FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify([answer]) };
  const node = await nodeFixture(t, root, owner, engine, (config) => { config.threadTitles = { followUp: false }; }, roster);
  const send = (url, body, auth = headers) => request(url, `/api/groups/${room}/messages`, {
    method: "POST", headers: auth, body: JSON.stringify(body),
  });
  const body = { text: "  Please check the release.  ", threadId: saved, sendId: randomUUID() };
  const nodeStream = await openSse(node.info.url + "/api/events?frames=thread");
  t.after(() => nodeStream.close());
  await nodeStream.until((frame) => frame.kind === "hello");
  const expected = await send(node.info.url, body);
  assert.equal(expected.status, 202);
  const trace = async (stream) => {
    const reply = await stream.until((frame) => frame.kind === "message"
      && frame.threadId === saved && frame.message.text === answer);
    const terminal = await stream.until((frame) => frame.kind === "message.patch"
      && frame.threadId === saved && frame.message.turnTerminal && frame.message.id === reply.message.id);
    const digest = await stream.until((frame) => frame.kind === "message"
      && frame.threadId === saved && frame.message.kind === "digest");
    assert.equal(reply.message.from.botId, responder);
    assert.equal(terminal.message.id, reply.message.id);
    assert.equal(digest.message.parentId, reply.message.id);
    return digest.message.id;
  };
  const lookup = (url, thread = saved) => request(url, `/api/threads/${thread}/messages?limit=25`);
  const unchanged = await lookup(node.info.url, original);
  const expectedDigest = await trace(nodeStream);
  const expectedPage = await lookup(node.info.url);
  assert.equal(expectedPage.status, 200);
  assert.equal(expectedPage.body.activeLeafId, expectedDigest);

  const fleet = join(root, "companion");
  const script = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
  const { stdout } = await run(process.execPath, [script, "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: fleet }, timeout: 10_000,
  });
  const { key, token, otherToken } = JSON.parse(stdout);
  rust = await rustFixture(t, root, owner, {
    ...engine, OMB_CONTRACT_ENGINE_NODE: process.execPath,
    OMB_CONTRACT_COMPANION_DIR: fleet,
  });
  const rustStream = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => rustStream.close());
  await rustStream.until((frame) => frame.kind === "hello");
  const wrongThread = { ...body, threadId: otherThread };
  assert.deepEqual(await send(rust.url, wrongThread), await send(node.info.url, wrongThread));
  const withoutOwner = await send(rust.url, body, { "content-type": "application/json" });
  assert.ok(withoutOwner.status === 401 || withoutOwner.status === 403);
  const before = await lookup(rust.url);
  assert.equal(before.body.messages.length, 4);
  assert.equal(before.body.activeLeafId, leaf);

  const remoteStatic = Buffer.from(key, "base64url");
  const session = await dial({
    url: rust.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
    remoteStatic, psk: psk(credentialHash(token), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
  });
  t.after(() => session.close());
  const phone = async (bearer) => {
    const response = await http(session, "POST", `/api/groups/${room}/messages`, {
      token: bearer, headers: { "content-type": "application/json" }, body: JSON.stringify(body),
    });
    return { status: response.status, body: json(response) };
  };
  assert.equal((await phone(otherToken)).status, 401);
  assert.deepEqual(await lookup(rust.url), before);
  const accepted = await phone(token);
  assert.equal(accepted.status, expected.status, JSON.stringify(accepted.body));
  assert.equal(accepted.body.message.parentId, leaf);
  assert.deepEqual(await send(rust.url, body), accepted);
  assert.deepEqual(await send(rust.url, { ...body, text: "Different question" }), {
    status: 409, body: { error: "sendId already belongs to another message" },
  });
  const snapshot = async (server) => (await request(server.url, snapshotPath, { headers })).body.groups.find(({ id }) => id === room);
  const { group: running } = await rustStream.until((frame) => frame.kind === "group"
    && frame.group.id === room && frame.group.tasks.some((task) => task.threadId === saved && task.busyBotId === responder));
  assert.deepEqual(running.memberIds, [bot, responder]);
  assert.equal(running.threadId, original);
  assert.equal(running.working, false);
  const rustDigest = await trace(rustStream);
  const group = await snapshot(rust);
  assert.equal(group.tasks.find(({ threadId }) => threadId === saved).busyBotId, null);

  const actualPage = await lookup(rust.url);
  assert.equal(actualPage.status, expectedPage.status);
  assert.equal(actualPage.body.activeLeafId, rustDigest);
  assert.deepEqual(await lookup(rust.url, original), unchanged);
  const normalizedRows = ({ body: { messages } }) => {
    const [user, reply, digest] = messages.slice(4);
    assert.equal(user.parentId, leaf);
    assert.equal(reply.parentId, user.id);
    assert.equal(digest.parentId, reply.id);
    assert.equal(reply.turnId, digest.turnId);
    assert.equal(digest.digest.turnId, reply.turnId);
    assert.ok(reply.turnCompletedAt >= reply.at && digest.at >= reply.turnCompletedAt);
    assert.ok(reply.itemId.startsWith("text-"));
    assert.equal(digest.from.since, reply.from.since);
    const opaque = new Map([[user.id, "$user"], [reply.id, "$reply"], [digest.id, "$digest"],
      [reply.turnId, "$turn"], [reply.itemId, "$item"]]);
    return JSON.parse(JSON.stringify([user, reply, digest], (key, value) => {
      if (["at", "since", "durationMs", "turnCompletedAt"].includes(key)) return 0;
      return opaque.get(value) ?? value;
    }));
  };
  assert.deepEqual(normalizedRows(actualPage), normalizedRows(expectedPage));
  session.close();
  rustStream.close();
  await waitForExit(rust.child, { signal: "SIGTERM" });

  rust = await rustFixture(t, root, owner, { ...engine, OMB_CONTRACT_ENGINE_NODE: process.execPath });
  assert.deepEqual(await lookup(rust.url), actualPage);
  assert.deepEqual(await send(rust.url, body), accepted);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const predecessor = await nodeFixture(t, root, owner, engine, (config) => { config.threadTitles = { followUp: false }; }, roster);
  assert.deepEqual(await lookup(predecessor.info.url), actualPage);
  assert.deepEqual(await send(predecessor.info.url, body), accepted);
  const newReceipt = await send(predecessor.info.url, { ...body, text: "Node can still write", sendId: randomUUID() });
  assert.equal(newReceipt.status, 202);
  assert.equal(newReceipt.body.message.parentId, rustDigest);
});

test("a room Stop retry cannot interrupt a replacement turn", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-room-stop-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const { roomSwitch: { room, original, saved, otherThread } } = await store(root, "seed-room-chat", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const retained = "The member committed this answer";
  const delta = "This draft was interrupted";
  const engine = { FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_TOOL_CALLS: "[]",
    FAKE_CLAUDE_HANG_DELTA: delta, FAKE_CLAUDE_REPLIES: JSON.stringify([retained]) };
  const nodeGate = join(root, "node-release");
  const rustGate = join(root, "rust-release");
  const node = await nodeFixture(t, root, owner, { ...engine, FAKE_CLAUDE_RELEASE: nodeGate },
    (config) => { config.threadTitles = { followUp: false }; });
  const exercise = async (base, release, paired) => {
    const stream = await openSse(base + "/api/events?frames=thread");
    try {
      await stream.until((frame) => frame.kind === "hello");
      const write = (route, body, auth = headers) => request(base, `/api/groups/${room}/${route}`, {
        method: "POST", headers: auth, body: JSON.stringify(body),
      });
      const pairedStop = async (body, token = paired.token) => {
        const response = await http(paired.session, "POST", `/api/groups/${room}/interrupt`, {
          token, headers: { "content-type": "application/json" }, body: JSON.stringify(body),
        });
        return { status: response.status, body: json(response) };
      };
      const transcript = async () => (await request(base, `/api/threads/${saved}/messages`)).body;
      const snapshot = async () => (await request(base, snapshotPath, { headers })).body.groups
        .find(({ id }) => id === room).tasks.find(({ threadId }) => threadId === saved);
      const stopId = randomUUID();
      const target = { threadId: saved, stopId };
      const first = { threadId: saved, text: "Stop the first room request", sendId: randomUUID() };
      const receipt = await write("messages", first);
      assert.equal(receipt.status, 202);
      const initial = (await stream.until((frame) => frame.kind === "runtime"
        && frame.event?.threadId === saved && frame.event.type === "content.delta" && frame.event.delta === delta)).event;
      const ok = { status: 200, body: { ok: true } };
      assert.deepEqual(await write("interrupt", { threadId: original }), ok);
      assert.equal((await write("interrupt", { threadId: otherThread })).status, 409);
      assert.equal((await write("interrupt", { ...target, stopId: null })).status, 400);
      assert.ok((await write("interrupt", target, { "content-type": "application/json" })).status >= 400);
      assert.equal((await snapshot()).working, true);
      if (paired) assert.equal((await pairedStop(target, paired.otherToken)).status, 401);
      const launchPath = join(root, "fixture-engine-launches.jsonl");
      const firstPid = paired ? JSON.parse((await readFile(launchPath, "utf8")).trim()).pid : null;
      assert.deepEqual(await Promise.all([write("interrupt", target),
        paired ? pairedStop(target) : write("interrupt", target)]), [ok, ok]);
      if (firstPid !== null) {
        assert.throws(() => process.kill(firstPid, 0), { code: "ESRCH" });
      }
      const ended = (await stream.until((frame) => frame.kind === "runtime"
        && frame.event?.turnId === initial.turnId && frame.event.type === "turn.completed")).event;
      await waitFor(async () => !(await snapshot()).working, 2000);
      const stopped = await transcript();
      assert.deepEqual(await write("messages", first), receipt);

      const following = await write("messages", { threadId: saved, text: "Run the replacement", sendId: randomUUID() });
      assert.equal(following.status, 202);
      const next = (await stream.until((frame) => frame.kind === "runtime" && frame.event?.threadId === saved
        && frame.event.turnId !== initial.turnId && frame.event.type === "content.delta" && frame.event.delta === delta)).event;
      assert.deepEqual(await (paired ? pairedStop(target) : write("interrupt", target)), ok);
      assert.equal((await snapshot()).working, true);
      await writeFile(release, "finish");
      const settled = (await stream.until((frame) => frame.kind === "runtime"
        && frame.event?.turnId === next.turnId && frame.event.type === "turn.completed")).event;
      assert.equal(settled.ok, true);
      await waitFor(async () => (await transcript()).messages.some((row) => row.turnId === next.turnId && row.text === "released"), 2000);
      const { messages, activeLeafId } = stopped;
      assert.equal(messages.length, 7);
      const [user, reply, digest] = messages.slice(-3);
      assert.equal(user.id, receipt.body.message.id);
      assert.equal(reply.parentId, user.id);
      assert.equal(reply.text, retained);
      assert.equal(digest.parentId, reply.id);
      assert.equal(activeLeafId, digest.id);
      assert.equal(reply.turnId, ended.turnId);
      assert.equal(digest.turnId, ended.turnId);
      assert.equal(digest.digest.turnId, ended.turnId);
      assert.equal(reply.turnTerminal, true);
      assert.equal(reply.turnSucceeded, false);
      assert.equal(ended.ok, false);
      assert.equal(ended.stopReason, "interrupted");
      const opaque = new Map([[user.id, "$user"], [reply.id, "$reply"], [digest.id, "$digest"],
        [reply.turnId, "$turn"], [reply.itemId, "$item"], [ended.eventId, "$event"], [first.sendId, "$send"]]);
      return JSON.parse(JSON.stringify({ ended, rows: [user, reply, digest] }, (key, value) => {
        if (["at", "since", "durationMs", "turnCompletedAt", "createdAt"].includes(key)) return 0;
        return opaque.get(value) ?? value;
      }));
    } finally {
      stream.close();
    }
  };
  const expected = await exercise(node.info.url, nodeGate);
  const fleet = join(root, "companion");
  const script = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
  const { stdout } = await run(process.execPath, [script, "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: fleet }, timeout: 10_000,
  });
  const { key, token, otherToken } = JSON.parse(stdout);
  rust = await rustFixture(t, root, owner, {
    ...engine, FAKE_CLAUDE_RELEASE: rustGate, OMB_CONTRACT_ENGINE_NODE: process.execPath,
    OMB_CONTRACT_COMPANION_DIR: fleet,
  });
  const remoteStatic = Buffer.from(key, "base64url");
  const session = await dial({
    url: rust.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
    remoteStatic, psk: psk(credentialHash(token), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
  });
  t.after(() => session.close());
  assert.deepEqual(await exercise(rust.url, rustGate, { session, token, otherToken }), expected);
});

test("room follow-ups keep durable receipts, cancel, and drain consecutive lines once", {
  skip: process.platform === "win32", timeout: 55_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-room-queue-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const { roomSwitch: { room, saved, original } } = await store(root, "seed-room-chat", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const retained = "The fixture has started the room turn";
  const draft = "Room turn held";
  const engine = { FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_TOOL_CALLS: "[]",
    FAKE_CLAUDE_HANG_DELTA: draft, FAKE_CLAUDE_REPLIES: JSON.stringify([retained]) };
  const nodeGate = join(root, "node-release");
  const rustGate = join(root, "rust-release");
  const node = await nodeFixture(t, root, owner, { ...engine, FAKE_CLAUDE_RELEASE: nodeGate },
    (config) => { config.threadTitles = { followUp: false }; });
  const first = { threadId: saved, text: "Run the first request", sendId: randomUUID() };
  const waiting = ["Cancel this waiting line", "First surviving line", "Second surviving line"]
    .map((text) => ({ threadId: saved, text, sendId: randomUUID() }));
  const runQueue = async (url, release, phone) => {
    const stream = await openSse(url + "/api/events?frames=thread");
    try {
      await stream.until((frame) => frame.kind === "hello");
      const route = `/api/groups/${room}`;
      const send = (body) => request(url, route + "/messages", {
        method: "POST", headers, body: JSON.stringify(body),
      });
      const admit = await send(first);
      assert.equal(admit.status, 202);
      const held = (await stream.until((frame) => frame.kind === "runtime"
        && frame.event?.threadId === saved && frame.event.type === "content.delta" && frame.event.delta === draft)).event;
      const firstQueue = await send(waiting[0]);
      assert.equal(firstQueue.status, 202, JSON.stringify(firstQueue.body));
      assert.equal(firstQueue.body.queued, true);
      assert.equal(firstQueue.body.threadId, saved);
      assert.deepEqual(await send(waiting[0]), firstQueue);
      assert.deepEqual(await send({ ...waiting[0], text: "Conflicting retry" }), {
        status: 409, body: { error: "sendId already belongs to another message" },
      });
      const queuePath = route + "/queue/" + firstQueue.body.queueId;
      const cancel = async (token) => {
        if (!phone) return request(url, queuePath, { method: "DELETE", headers });
        const response = await http(phone.session, "DELETE", queuePath, { token });
        return { status: response.status, body: json(response) };
      };
      if (phone) assert.equal((await cancel(phone.otherToken)).status, 401);
      assert.deepEqual(await cancel(phone?.token), { status: 200, body: { ok: true } });
      assert.deepEqual(await cancel(phone?.token), { status: 404, body: { error: "no such queued message" } });
      assert.deepEqual(await send(waiting[0]), {
        status: 409, body: { error: "this queued sendId was cancelled; send a new message to try again" },
      });
      const items = [];
      for (const body of waiting.slice(1)) {
        const receipt = await send(body);
        assert.equal(receipt.status, 202);
        assert.equal(receipt.body.queued, true);
        items.push(receipt.body.queueId);
      }
      if (phone) {
        assert.deepEqual(await request(url, route + `/queue/${items[0]}/steer`, {
          method: "POST", headers, body: JSON.stringify({ threadId: saved }),
        }), {
          status: 200, body: { ok: true, queued: true, threadId: saved },
        });
      }
      const transcript = (id = saved) => request(url, `/api/threads/${id}/messages?limit=30`);
      const before = (await transcript()).body.messages;
      assert.ok(before.every((row) => !waiting.some(({ sendId }) => sendId === row.sendId)));
      const other = await transcript(original);
      await writeFile(release, "release");
      const second = (await stream.until((frame) => frame.kind === "runtime" && frame.event?.threadId === saved
        && frame.event.turnId !== held.turnId && frame.event.type === "turn.completed")).event;
      assert.equal(second.ok, true);
      await stream.until((frame) => frame.kind === "message" && frame.message?.turnId === second.turnId
        && frame.message.kind === "digest");
      const { body: { messages } } = await transcript();
      const delivered = messages.filter((row) => items.includes(row.queueId));
      assert.deepEqual(delivered.map(({ sendId }) => sendId), waiting.slice(1).map(({ sendId }) => sendId));
      assert.deepEqual(delivered.map(({ queueId }) => queueId), items);
      assert.equal(delivered[1].parentId, delivered[0].id);
      assert.equal(messages.find((row) => row.turnId === second.turnId && row.kind === "text").parentId, delivered[1].id);
      const retry = await send(waiting[2]);
      assert.deepEqual(retry, { status: 202, body: { ok: true, threadId: saved, message: delivered[1] } });
      assert.deepEqual(await transcript(original), other);
      return { messages, firstQueue: firstQueue.body.queueId };
    } finally {
      stream.close();
    }
  };

  await runQueue(node.info.url, nodeGate);
  const fleet = join(root, "companion");
  const script = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
  const { stdout } = await run(process.execPath, [script, "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: fleet }, timeout: 10_000,
  });
  const { key, token, otherToken } = JSON.parse(stdout);
  rust = await rustFixture(t, root, owner, {
    ...engine, FAKE_CLAUDE_RELEASE: rustGate, OMB_CONTRACT_ENGINE_NODE: process.execPath,
    OMB_CONTRACT_COMPANION_DIR: fleet,
  });
  const remoteStatic = Buffer.from(key, "base64url");
  const session = await dial({
    url: rust.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
    remoteStatic, psk: psk(credentialHash(token), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
  });
  t.after(() => session.close());
  const actual = await runQueue(rust.url, rustGate, { session, token, otherToken });
  session.close();
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const rollback = await nodeFixture(t, root, owner);
  const page = await request(rollback.info.url, `/api/threads/${saved}/messages?limit=30`);
  assert.deepEqual(page.body.messages, actual.messages);
  const refused = await request(rollback.info.url, `/api/groups/${room}/messages`, {
    method: "POST", headers, body: JSON.stringify(waiting[0]),
  });
  assert.deepEqual(refused, {
    status: 409, body: { error: "this queued sendId was cancelled; send a new message to try again" },
  });
  const database = new DatabaseSync(join(root, "messages.db"), { readOnly: true });
  try {
    const rows = database.prepare("SELECT id, status, payload FROM chat_followups WHERE kind = 'channel'").all();
    assert.deepEqual(rows.map(({ id, status, payload }) => ({ id, status, payload: JSON.parse(payload) })), [{
      id: actual.firstQueue, status: "cancelled", payload: { text: "" },
    }]);
  } finally {
    database.close();
  }
});

test("room queue dispatch rolls back together and a restart drains the pending batch", {
  skip: process.platform === "win32", timeout: 40_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-room-queue-recovery-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const { bot, roomSwitch: { room, saved, named } } = await store(root, "seed-room-mention-routing", randomUUID());
  const roster = { starter: bot, members: [bot, ...named] };
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const release = join(root, "release");
  const draft = "Held before moving the room queue";
  const engine = { FAKE_CLAUDE_RELEASE: release, FAKE_CLAUDE_HANG_DELTA: draft,
    FAKE_CLAUDE_REPLIES: JSON.stringify(["Reply recorded"]), OMB_CONTRACT_ENGINE_NODE: process.execPath };
  rust = await rustFixture(t, root, owner, engine);
  const stream = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => stream.close());
  await stream.until((frame) => frame.kind === "hello");
  const send = (body) => request(rust.url, `/api/groups/${room}/messages`, {
    method: "POST", headers, body: JSON.stringify({ threadId: saved, ...body }),
  });
  assert.equal((await send({ text: "First execution" })).status, 202);
  await stream.until((frame) => frame.kind === "runtime" && frame.event?.threadId === saved && frame.event.delta === draft);
  const waiting = [
    { text: "@Équipe Lead Pending after fault A", sendId: randomUUID(), mentions: [named[1]] },
    { text: "Pending after fault B", sendId: randomUUID() },
  ];
  const queued = [await send(waiting[0]), await send(waiting[1])];
  assert.ok(queued.every(({ status, body }) => status === 202 && body.queued));
  assert.deepEqual(await send({ ...waiting[0], mentions: [named[2]] }), queued[0]);
  const database = new DatabaseSync(join(root, "messages.db"));
  t.after(() => database.close());
  assert.deepEqual(JSON.parse(database.prepare("SELECT payload FROM chat_followups WHERE id = ?").get(queued[0].body.queueId).payload).mentions, [named[1]]);
  database.exec(`CREATE TRIGGER reject_room_queue_batch BEFORE DELETE ON chat_followups
    WHEN OLD.kind = 'channel' AND json_extract(OLD.payload, '$.text') = 'Pending after fault B'
    BEGIN SELECT RAISE(ABORT, 'fixture rejected room queue dispatch'); END;`);
  await writeFile(release, "release");
  await stream.until((frame) => frame.kind === "runtime" && frame.event?.threadId === saved && frame.event.type === "turn.completed");
  const snapshot = () => request(rust.url, snapshotPath, { headers });
  await waitFor(async () => !(await snapshot()).body.groups.find(({ id }) => id === room).tasks
    .find(({ threadId }) => threadId === saved).working, 2000);
  const page = () => request(rust.url, `/api/threads/${saved}/messages?limit=30`);
  assert.ok((await page()).body.messages.every((row) => !waiting.some(({ sendId }) => sendId === row.sendId)));
  assert.deepEqual(await Promise.all(waiting.map(send)), queued);
  assert.equal(database.prepare("SELECT COUNT(*) AS remaining FROM chat_followups WHERE status = 'pending'").get().remaining, 2);
  stream.close();
  await waitForExit(rust.child, { signal: "SIGTERM" });
  database.exec("DROP TRIGGER reject_room_queue_batch");
  assert.equal(database.prepare("PRAGMA wal_checkpoint(TRUNCATE)").get().busy, 0);
  const rollback = await nodeFixture(t, root, owner, {
    FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify(["Node drained the Rust queue"]),
  }, (config) => { config.threadTitles = { followUp: false }; }, roster);
  const nodePage = async () => (await request(rollback.info.url, `/api/threads/${saved}/messages?limit=30`)).body.messages;
  await waitFor(async () => (await nodePage()).some((row) => row.text === "Node drained the Rust queue"), 4000);
  assert.equal((await nodePage()).find((row) => row.text === "Node drained the Rust queue").from.botId, named[1]);
  const continued = (await nodePage()).filter((row) => waiting.some(({ sendId }) => sendId === row.sendId));
  assert.deepEqual(continued.map(({ queueId }) => queueId), queued.map(({ body }) => body.queueId));
  rust = await rustFixture(t, root, owner, engine);
  await waitFor(async () => (await page()).body.messages.filter((row) => waiting.some(({ sendId }) => sendId === row.sendId)).length === 2, 3000);
  await waitFor(async () => (await page()).body.messages.filter((row) => row.kind === "digest").length === 2, 3000);
  const restored = (await page()).body.messages;
  assert.deepEqual(restored.filter((row) => row.kind === "digest").map((row) => row.from.botId), [bot, named[1]]);
  for (const [index, body] of waiting.entries()) {
    const rows = restored.filter((row) => row.sendId === body.sendId);
    assert.equal(rows.length, 1);
    assert.equal(rows[0].queueId, queued[index].body.queueId);
    assert.deepEqual(await send(body), { status: 202, body: { ok: true, threadId: saved, message: rows[0] } });
  }
  assert.equal(database.prepare("SELECT COUNT(*) AS remaining FROM chat_followups WHERE status = 'pending'").get().remaining, 0);
});

test("a room steers its queue head through the live engine exactly once", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-room-native-steer-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const { bot, roomSwitch: { room, saved, original, otherThread, responder } } = await store(root, "seed-room-multi-chat", randomUUID());
  const roster = { starter: bot, members: [bot, responder] };
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const nodeGate = join(root, "node-release");
  const rustGate = join(root, "rust-release");
  const nodeLog = join(root, "node-room-steers.jsonl");
  const engine = { FAKE_CLAUDE_MODE: "slow", FAKE_CLAUDE_TOOL_CALLS: "[]",
    FAKE_CLAUDE_REPLIES: JSON.stringify(["Fixture reply"]) };
  const node = await nodeFixture(t, root, owner, {
    ...engine, FAKE_CLAUDE_SLOW_FINISH_GATE: nodeGate, FAKE_CLAUDE_STEER_LOG: nodeLog,
  }, (config) => { config.threadTitles = { followUp: false }; }, roster);
  const bodies = ["Include the first detail.", "Include the second detail."]
    .map((text) => ({ threadId: saved, text, sendId: randomUUID() }));
  const exercise = async (url, release, log, phone) => {
    const endpoint = `/api/groups/${room}`;
    const stream = await openSse(url + "/api/events?frames=thread");
    try {
      await stream.until((frame) => frame.kind === "hello");
      const write = (path, body, auth = headers) => request(url, endpoint + "/" + path, {
        method: "POST", headers: auth, body: JSON.stringify(body),
      });
      const read = (thread = saved) => request(url, `/api/threads/${thread}/messages?limit=30`);
      const first = await write("messages", { threadId: saved, text: "Read the release notes." });
      assert.equal(first.status, 202);
      const { event: started } = await stream.until((frame) => frame.kind === "runtime"
        && frame.event?.threadId === saved && frame.event.type === "turn.started");
      const queued = [];
      for (const body of bodies) {
        const receipt = await write("messages", body);
        assert.equal(receipt.status, 202);
        assert.equal(receipt.body.queued, true);
        queued.push(receipt.body.queueId);
      }
      const steer = `queue/${queued[0]}/steer`;
      const body = { threadId: saved };
      const remote = async (token) => {
        const response = await http(phone.session, "POST", endpoint + "/" + steer, {
          token, headers: { "content-type": "application/json" }, body: JSON.stringify(body),
        });
        return { status: response.status, body: json(response) };
      };
      assert.equal((await write(steer, { threadId: otherThread })).status, 409);
      assert.equal((await write(steer, { threadId: original })).status, 404);
      assert.deepEqual(await write(`queue/${queued[1]}/steer`, body), {
        status: 200, body: { ok: true, queued: true, threadId: saved, blockedBy: "ahead" },
      });
      if (phone) assert.equal((await remote(phone.otherToken)).status, 401);
      const attempts = await Promise.all([write(steer, body), phone ? remote(phone.token) : write(steer, body)]);
      assert.deepEqual(attempts.map(({ status }) => status), [200, 200]);
      const [{ body: result }, ...others] = attempts.toSorted((a, b) => Number(b.body.steered === true) - Number(a.body.steered === true));
      const [{ body: repeat }] = others;
      assert.equal(repeat.steered, undefined);
      assert.ok(repeat.queued ? repeat.blockedBy === "pending" : repeat.ok, JSON.stringify(repeat));
      assert.deepEqual(await write(steer, body), { status: 200, body: { ok: true, threadId: saved } });
      assert.deepEqual(result.queueIds, queued);
      assert.equal(result.steered, true);
      assert.equal(result.threadId, saved);
      assert.deepEqual(result.messages.map(({ text, sendId, steered }) => ({ text, sendId, steered })),
        bodies.map(({ text, sendId }) => ({ text, sendId, steered: true })));
      assert.equal(result.messages[0].parentId, first.body.message.id);
      assert.equal(result.messages[1].parentId, result.messages[0].id);
      const retried = await write("messages", bodies[0]);
      assert.deepEqual(retried, { status: 202, body: {
        ok: true, threadId: saved, message: result.messages[0],
      } });
      await waitFor(async () => (await readFile(log, "utf8").catch(() => "")).endsWith("\n"), 2000);
      assert.deepEqual((await readFile(log, "utf8")).trim().split("\n").map(JSON.parse),
        [bodies.map(({ text }) => text).join("\n\n")]);
      await writeFile(release, "release");
      const { event: completed } = await stream.until((frame) => frame.kind === "runtime"
        && frame.event?.turnId === started.turnId && frame.event.type === "turn.completed");
      assert.equal(completed.ok, true);
      await stream.until((frame) => frame.kind === "message" && frame.message?.turnId === started.turnId
        && frame.message.kind === "digest");
      const history = await read();
      assert.deepEqual(history.body.messages.filter((row) => queued.includes(row.queueId)), result.messages);
      const answers = history.body.messages.filter((row) => row.turnId === started.turnId && row.kind === "text");
      assert.equal(answers[0].parentId, result.messages[1].id);
      assert.deepEqual([...new Set(answers.map((answer) => answer.from.botId))], [responder]);
      assert.ok(answers.some((answer) => answer.text.includes(" + steered: " + bodies.map(({ text }) => text).join("\n\n"))),
        JSON.stringify(answers.map(({ text }) => text)));
      return history;
    } finally {
      stream.close();
    }
  };

  await exercise(node.info.url, nodeGate, nodeLog);
  const fleet = join(root, "companion");
  const script = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
  const { stdout } = await run(process.execPath, [script, "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: fleet }, timeout: 10_000,
  });
  const { key, token, otherToken } = JSON.parse(stdout);
  rust = await rustFixture(t, root, owner, {
    ...engine, OMB_CONTRACT_ENGINE_NODE: process.execPath,
    FAKE_CLAUDE_SLOW_FINISH_GATE: rustGate, OMB_CONTRACT_COMPANION_DIR: fleet,
  });
  const remoteStatic = Buffer.from(key, "base64url");
  const session = await dial({
    url: rust.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
    remoteStatic, psk: psk(credentialHash(token), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
  });
  t.after(() => session.close());
  const actual = await exercise(rust.url, rustGate, join(root, "fixture-engine-steers.jsonl"), { session, token, otherToken });
  session.close();
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const switched = await nodeFixture(t, root, owner, {}, undefined, roster);
  assert.deepEqual(await request(switched.info.url, `/api/threads/${saved}/messages?limit=30`), actual);
});

test("pinned Node exposes the order, context and cancellation of a room round", {
  skip: process.platform === "win32", timeout: 35_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-node-room-round-"));
  t.after(() => removeTempDir(root));
  const { bot, roomSwitch: { room, saved, leaf, responder } } = await store(root, "seed-room-multi-chat", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const gate = join(root, "finish-round");
  const log = join(root, "room-prompts.jsonl");
  const answer = "The member has reviewed the room.";
  const final = "The member finished reporting.";
  const node = await nodeFixture(t, root, owner, {
    FAKE_CLAUDE_MODE: "slow", FAKE_CLAUDE_TOOL_CALLS: "[]",
    FAKE_CLAUDE_REPLIES: JSON.stringify([answer]), FAKE_CLAUDE_SLOW_FINISH_GATE: gate,
    FAKE_CLAUDE_PROMPTS: log,
  }, (config) => { config.threadTitles = { followUp: false }; }, { starter: bot, members: [bot, responder] });
  const base = node.info.url;
  const stream = await openSse(base + "/api/events?frames=thread");
  t.after(() => stream.close());
  await stream.until((frame) => frame.kind === "hello");
  const post = (path, body) => request(base, `/api/groups/${room}/${path}`, {
    method: "POST", headers, body: JSON.stringify({ threadId: saved, ...body }),
  });
  const history = async () => (await request(base, `/api/threads/${saved}/messages?limit=30`)).body;
  const state = async () => (await request(base, snapshotPath, { headers })).body.groups.find(({ id }) => id === room);
  const waitForFirst = async (sendId, previousId) => {
    const { message } = await stream.until((frame) => frame.kind === "message"
      && frame.threadId === saved && frame.message.text === answer && frame.message.from.botId === responder
      && frame.message.id !== previousId);
    assert.deepEqual((await state()).queue, [
      { botId: responder, threadId: saved, state: "running", position: 1, of: 2 },
      { botId: bot, threadId: saved, state: "queued", position: 2, of: 2, waitingForBotId: responder },
    ]);
    assert.equal((await history()).messages.filter((row) => row.sendId === sendId).length, 1);
    return message;
  };
  const body = { text: "@Fixture Room Lead and @Fixture Starter and @Fixture Room Lead, please review.", sendId: randomUUID() };
  const receipt = await post("messages", body);
  assert.equal(receipt.status, 202);
  assert.equal(receipt.body.message.parentId, leaf);
  const firstReply = await waitForFirst(body.sendId);
  assert.deepEqual(await post("messages", body), receipt);
  await writeFile(gate, `reply: ${final}`);
  await stream.until((frame) => frame.kind === "message" && frame.threadId === saved
    && frame.message.kind === "digest" && frame.message.from.botId === bot);
  await waitFor(async () => !(await state()).tasks.find(({ threadId }) => threadId === saved).working);
  const completed = await history();
  const tail = completed.messages.slice(completed.messages.findIndex(({ id }) => id === receipt.body.message.id));
  assert.deepEqual(tail.filter(({ role }) => role === "user").map(({ sendId }) => sendId), [body.sendId]);
  assert.deepEqual(tail.filter(({ kind }) => kind === "digest").map(({ from }) => from.botId), [responder, bot]);
  assert.equal(completed.activeLeafId, tail.at(-1).id);
  assert.deepEqual((await state()).queue, []);
  const prompts = async () => (await readFile(log, "utf8")).trim().split("\n").map((line) => {
    const raw = JSON.parse(line);
    const content = typeof raw === "string" ? raw : raw.message.content;
    return Array.isArray(content) ? content.map(({ text }) => text ?? "").join("") : content;
  });
  const [first, second] = await prompts();
  assert.equal((await prompts()).length, 2);
  assert.match(first, /Reply to the conversation above as Fixture Room Lead/);
  assert.match(second, /Reply to the conversation above as Fixture Starter/);
  assert.ok(second.includes(`Fixture Room Lead: ${final}`));
  assert.ok(second.includes(body.text));
  assert.ok(!second.includes(`Fixture Room Lead: ${answer}`), "settled narration must stay out of the next member's prompt");

  await unlink(gate);
  const stopped = { ...body, sendId: randomUUID() };
  const secondReceipt = await post("messages", stopped);
  assert.equal(secondReceipt.status, 202);
  await waitForFirst(stopped.sendId, firstReply.id);
  const stop = { stopId: randomUUID() };
  assert.deepEqual(await post("interrupt", stop), { status: 200, body: { ok: true } });
  await waitFor(async () => !(await state()).tasks.find(({ threadId }) => threadId === saved).working);
  assert.deepEqual((await state()).queue, []);
  assert.equal((await prompts()).length, 3);
  const stoppedTail = (await history()).messages.slice(completed.messages.length);
  assert.ok(stoppedTail.every((row) => row.from?.botId !== bot));
  assert.deepEqual(await post("messages", stopped), secondReceipt);
});

test("room steer resolves the addressed bot across the queued lines", {
  skip: process.platform === "win32", timeout: 35_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-room-steer-addressees-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const { bot, roomSwitch: { room, saved, named } } = await store(root, "seed-room-mention-routing", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const endpoint = `/api/groups/${room}`;
  const engine = { FAKE_CLAUDE_MODE: "slow", FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: '["Ready"]' };
  const nodeLog = join(root, "node-steers.jsonl");
  const options = (gate) => ({ ...engine, FAKE_CLAUDE_SLOW_FINISH_GATE: gate });
  const node = await nodeFixture(t, root, owner, { ...options(join(root, "node-finish")), FAKE_CLAUDE_STEER_LOG: nodeLog },
    (config) => { config.threadTitles = { followUp: false }; }, { starter: bot, members: [bot, ...named] });
  rust = await rustFixture(t, root, owner, { ...options(join(root, "rust-finish")), OMB_CONTRACT_ENGINE_NODE: process.execPath });
  const waiting = [
    { text: "@Équipe Lead First pending line.", mentions: [named[2]], sendId: randomUUID() },
    { text: "@Équipe Lead Second pending line.", mentions: [named[1]], sendId: randomUUID() },
  ];
  for (const [implementation, base, log] of [["Node", node.info.url, nodeLog], ["Rust", rust.url, join(root, "fixture-engine-steers.jsonl")]]) {
    const stream = await openSse(base + "/api/events?frames=thread");
    try {
      const post = (path, body) => request(base, endpoint + path, {
        method: "POST", headers: { [tokenHeader]: owner, "content-type": "application/json" },
        body: JSON.stringify({ threadId: saved, ...body }),
      });
      await stream.until((frame) => frame.kind === "hello");
      const sent = await post("/messages", { text: "@Équipe Lead Begin the check.", mentions: [named[2]] });
      assert.equal(sent.status, 202);
      const { group } = await stream.until((frame) => frame.kind === "group" && frame.group.id === room
        && frame.group.tasks.some(({ threadId, busyBotId }) => threadId === saved && busyBotId === named[2]));
      assert.equal(group.tasks.find(({ threadId }) => threadId === saved).busyBotId, named[2]);
      const { message: ready } = await stream.until((frame) => frame.kind === "message"
        && frame.threadId === saved && frame.message.text === "Ready");
      assert.equal(ready.parentId, sent.body.message.id);
      const first = await post("/messages", waiting[0]);
      assert.equal(first.status, 202);
      const second = await post("/messages", waiting[1]);
      assert.equal(second.body.queued, true);
      const steer = `/queue/${first.body.queueId}/steer`;
      const result = await post(steer, {});
      assert.equal(result.status, 200);
      assert.equal(result.body.steered, true, `${implementation} ${JSON.stringify(result.body)}`);
      assert.deepEqual(result.body.queueIds, [first.body.queueId]);
      assert.deepEqual(result.body.messages.map(({ sendId, text, steered }) => ({ sendId, text, steered })),
        [{ sendId: waiting[0].sendId, text: waiting[0].text, steered: true }]);
      assert.equal(result.body.messages[0].parentId, ready.id);
      await waitFor(async () => (await readFile(log, "utf8").catch(() => "")).endsWith("\n"), 2000);
      assert.deepEqual((await readFile(log, "utf8")).trim().split("\n").map(JSON.parse), [waiting[0].text]);
      const page = await request(base, `/api/threads/${saved}/messages?limit=30`);
      assert.deepEqual(page.body.messages.filter(({ queueId }) => queueId === first.body.queueId), result.body.messages);
      assert.deepEqual(await post(steer, {}), { status: 200, body: { ok: true, threadId: saved } });
      assert.deepEqual(await post(`/queue/${second.body.queueId}/steer`, {}), {
        status: 200, body: { ok: true, threadId: saved, queued: true, blockedBy: "addressee" },
      });
    } finally {
      stream.close();
    }
  }
});

test("room Stop settles the committed reply behind steered lines", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-room-steer-stop-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const { roomSwitch: { room, saved } } = await store(root, "seed-room-chat", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const retained = "The engine committed this before steering.";
  const engine = { FAKE_CLAUDE_MODE: "slow", FAKE_CLAUDE_TOOL_CALLS: "[]",
    FAKE_CLAUDE_REPLIES: JSON.stringify([retained]) };
  const path = `/api/threads/${saved}/messages?limit=30`;
  const exercise = async (base) => {
    const stream = await openSse(base + "/api/events?frames=thread");
    try {
      await stream.until((frame) => frame.kind === "hello");
      const write = (route, body) => request(base, `/api/groups/${room}/${route}`, {
        method: "POST", headers, body: JSON.stringify({ threadId: saved, ...body }),
      });
      assert.equal((await write("messages", { text: "Start a room reply." })).status, 202);
      const { message: committed } = await stream.until((frame) => frame.kind === "message"
        && frame.threadId === saved && frame.message.text === retained);
      const queued = [];
      for (const text of ["Also check the last detail.", "Keep the existing plan."]) {
        const next = await write("messages", { text, sendId: randomUUID() });
        assert.equal(next.status, 202);
        assert.equal(next.body.queued, true);
        queued.push(next.body.queueId);
      }
      const steered = await write(`queue/${queued[0]}/steer`, {});
      assert.equal(steered.status, 200);
      assert.deepEqual(steered.body.queueIds, queued);
      assert.equal(steered.body.messages[0].parentId, committed.id);
      assert.equal(steered.body.messages[1].parentId, steered.body.messages[0].id);
      assert.deepEqual(await write("interrupt", { stopId: randomUUID() }), {
        status: 200, body: { ok: true },
      });
      const { event } = await stream.until((frame) => frame.kind === "runtime"
        && frame.event?.turnId === committed.turnId && frame.event.type === "turn.completed");
      assert.equal(event.ok, false);
      assert.equal(event.stopReason, "interrupted");
      const { message: digest } = await stream.until((frame) => frame.kind === "message"
        && frame.threadId === saved && frame.message.turnId === committed.turnId && frame.message.kind === "digest");
      const page = await request(base, path);
      assert.equal(page.status, 200);
      assert.equal(page.body.activeLeafId, digest.id);
      assert.equal(digest.parentId, steered.body.messages[1].id);
      const replies = page.body.messages.filter((row) => row.turnId === committed.turnId && row.kind === "text");
      assert.deepEqual(replies.map((row) => [row.text, row.turnTerminal, row.turnSucceeded]), [
        [retained, true, false],
      ]);
      const { message: patched } = await stream.until((frame) => frame.kind === "message.patch"
        && frame.threadId === saved && frame.message.id === committed.id && frame.message.turnTerminal);
      assert.equal(patched.id, committed.id);
      assert.equal(digest.digest.reply, retained);
      return page;
    } finally {
      stream.close();
    }
  };
  const node = await nodeFixture(t, root, owner, { ...engine, FAKE_CLAUDE_SLOW_FINISH_GATE: join(root, "node-release") },
    (config) => { config.threadTitles = { followUp: false }; });
  await exercise(node.info.url);
  rust = await rustFixture(t, root, owner, { ...engine, OMB_CONTRACT_ENGINE_NODE: process.execPath,
    FAKE_CLAUDE_SLOW_FINISH_GATE: join(root, "rust-release") });
  const actual = await exercise(rust.url);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const predecessor = await nodeFixture(t, root, owner);
  assert.deepEqual(await request(predecessor.info.url, path), actual);
});

test("room steer recovery preserves uncertain words and never resends them to the engine", {
  skip: process.platform === "win32", timeout: 35_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-room-steer-fault-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const { roomSwitch: { room, saved } } = await store(root, "seed-room-chat", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const headers = { [tokenHeader]: owner, "content-type": "application/json" };
  const env = { OMB_CONTRACT_ENGINE_NODE: process.execPath,
    FAKE_CLAUDE_SLOW_FINISH_GATE: join(root, "hold-original"), FAKE_CLAUDE_REPLIES: JSON.stringify(["Held"]) };
  rust = await rustFixture(t, root, owner, env);
  const stream = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => stream.close());
  const write = (route, body) => request(rust.url, `/api/groups/${room}/${route}`, {
    method: "POST", headers, body: JSON.stringify({ threadId: saved, ...body }),
  });
  await stream.until((frame) => frame.kind === "hello");
  assert.equal((await write("messages", { text: "Original request" })).status, 202);
  await stream.until((frame) => frame.kind === "runtime" && frame.event?.threadId === saved && frame.event.type === "turn.started");
  const queued = { text: "Remember the uncertain detail.", sendId: randomUUID() };
  const { status, body: receipt } = await write("messages", queued);
  assert.equal(status, 202);
  assert.equal(receipt.queued, true);
  const database = new DatabaseSync(join(root, "messages.db"));
  t.after(() => database.close());
  database.exec(`CREATE TRIGGER reject_room_steer BEFORE INSERT ON messages
    WHEN json_extract(NEW.json, '$.steered') = 1
    BEGIN SELECT RAISE(ABORT, 'fixture rejected committed room steer'); END;`);
  assert.equal((await write(`queue/${receipt.queueId}/steer`, {})).status, 500);
  const log = join(root, "fixture-engine-steers.jsonl");
  await waitFor(async () => (await readFile(log, "utf8").catch(() => "")).endsWith("\n"), 2000);
  assert.equal(JSON.parse((await readFile(log, "utf8")).trim()), queued.text);
  assert.equal(database.prepare("SELECT status FROM chat_followups WHERE id = ?").get(receipt.queueId).status, "dispatching");
  stream.close();
  await waitForExit(rust.child, { signal: "SIGTERM" });
  database.exec("DROP TRIGGER reject_room_steer");
  assert.equal(database.prepare("PRAGMA wal_checkpoint(TRUNCATE)").get().busy, 0);
  const node = await nodeFixture(t, root, owner);
  const path = `/api/threads/${saved}/messages?limit=30`;
  const recovered = async (base) => {
    const { body: { messages } } = await request(base, path);
    return messages.filter((row) => row.queueId === receipt.queueId);
  };
  const expected = await recovered(node.info.url);
  rust = await rustFixture(t, root, owner, env);
  const reopened = await recovered(rust.url);
  assert.equal(reopened.length, 2);
  const [requestRow, notice] = reopened;
  assert.equal(requestRow.text, queued.text);
  assert.equal(requestRow.sendId, queued.sendId);
  assert.equal(notice.parentId, requestRow.id);
  assert.equal(notice.tool.nameCode, "chat.notice.followupInterrupted");
  assert.deepEqual(reopened.map(({ id: _id, at: _at, parentId: _parentId, ...row }) => row),
    expected.map(({ id: _id, at: _at, parentId: _parentId, ...row }) => row));
  assert.deepEqual(await write("messages", queued), { status: 202, body: { ok: true, threadId: saved, message: requestRow } });
  assert.equal(database.prepare("SELECT COUNT(*) AS remaining FROM chat_followups WHERE id = ?").get(receipt.queueId).remaining, 0);
  const launches = await readFile(join(root, "fixture-engine-launches.jsonl"), "utf8");
  assert.equal(launches.trim().split("\n").length, 1);
  assert.equal(JSON.parse((await readFile(log, "utf8")).trim()), queued.text);
});

test("paired phones can answer a one-time tool card through either Companion", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-mobile-approval-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const { bot, active: thread, firstTask } = await store(root, "seed-http", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  const reply = "The phone answered the fixture card";
  const asks = [{ tool_name: "Bash", input: { command: "echo fixture-approval" } }];
  const engine = { FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify([reply]),
    FAKE_CLAUDE_PERMISSION_ASKS: JSON.stringify(asks) };
  const node = await nodeFixture(t, root, owner, { ...engine, OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken });
  const nodePhone = await pairReferencePhone(t, node.info.url, companionToken);
  const fleet = join(root, "companion");
  const script = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
  const { stdout } = await run(process.execPath, [script, "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: fleet }, timeout: 10_000,
  });
  const { key, token, otherToken } = JSON.parse(stdout);
  await writeFile(join(root, "environment-id"), randomUUID());
  rust = await rustFixture(t, root, owner, {
    ...engine, OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_APPROVAL: "1",
    OMB_CONTRACT_COMPANION_DIR: fleet,
  }, companionToken);
  const transitional = await pairReferencePhone(t, rust.url, companionToken);
  const remoteStatic = Buffer.from(key, "base64url");
  const direct = { token, connect: (bearer) => dial({
    url: rust.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
    remoteStatic, psk: psk(credentialHash(bearer), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
  }) };
  const botPath = `/api/bots/${bot}`;
  const threadPath = `/api/threads/${thread}`;
  const allow = { ok: true, outcome: "allowed-once" };
  const unavailable = { ok: true, outcome: "unavailable" };

  async function answer(phone, path, { behavior = "allow", wrongToken } = {}) {
    const session = await phone.connect(phone.token);
    const post = (path, body, token = phone.token) => http(session, "POST", path, {
      token, headers: { "content-type": "application/json" }, body: JSON.stringify(body),
    });
    const history = async () => {
      const response = await http(session, "GET", `${threadPath}/messages`, { token: phone.token });
      assert.equal(response.status, 200, response.body.toString());
      return json(response).messages;
    };
    try {
      const snapshot = await http(session, "GET", snapshotPath, { token: phone.token });
      assert.equal(snapshot.status, 200, snapshot.body.toString());
      const { cursor } = json(snapshot);
      const accepted = await post(`${botPath}/messages`, { threadId: thread, text: "Open a fixture tool card", sendId: randomUUID() });
      assert.equal(accepted.status, 202, accepted.body.toString());
      const opened = await replay(session, phone.token, cursor, (frame) =>
        frame.kind === "message" && frame.threadId === thread && frame.message?.card?.tool === "Bash");
      const pending = opened.at(-1).message;
      const body = { threadId: thread, requestId: pending.card.requestId, behavior };
      if (wrongToken) {
        assert.equal((await post(path, body, "")).status, 401);
        assert.equal((await post(path, body, wrongToken)).status, 401);
        const wrongThread = await post(`/api/threads/${firstTask}/respond`, body);
        assert.equal(wrongThread.status, 200);
        assert.deepEqual(json(wrongThread), unavailable);
        assert.equal((await post(`${botPath}/respond`, { ...body, threadId: null })).status, 400);
        assert.equal((await post(path, { ...body, rememberCommand: true })).status, 403);
        assert.equal((await post(path, { ...body, always: true })).status, 403);
        const forged = await request(rust.url, path, {
          method: "POST", body: JSON.stringify(body), headers: {
            "content-type": "application/json", "x-openmausbot-companion": "1",
            "x-openmausbot-companion-device": "fixture", "x-openmausbot-companion-auth": phone.token,
          },
        });
        assert.equal(forged.status, 403);
        const votes = await Promise.all([post(path, body), post(`${botPath}/respond`, body)]);
        assert.ok(votes.every(({ status }) => status === 200));
        assert.deepEqual(votes.map((vote) => json(vote)).sort((a, b) => a.outcome.localeCompare(b.outcome)), [allow, unavailable]);
      } else {
        const result = await post(path, body);
        assert.equal(result.status, 200, result.body.toString());
        assert.deepEqual(json(result), behavior === "allow" ? allow : { ok: true, outcome: "rejected" });
      }
      const patched = await replay(session, phone.token, cursor, (frame) =>
        frame.kind === "message.patch" && frame.threadId === thread && frame.message?.id === pending.id && frame.message.card?.answered);
      assert.equal(patched.at(-1).message.card.answered, behavior);
      const settlement = await waitFor(async () => {
        const rows = await history();
        if (!rows.some((row) => row.text === reply && row.parentId === pending.id)) return false;
        const card = rows.find(({ id }) => id === pending.id)?.card;
        return card && { id: pending.id, requestId: card.requestId, answered: card.answered };
      }, 4_000);
      const readPath = `${botPath}/read`;
      assert.equal((await post(readPath, {})).status, 409);
      assert.equal((await post(readPath, { threadId: "missing" })).status, 404);
      if (wrongToken) assert.equal((await post(readPath, { threadId: thread }, wrongToken)).status, 401);
      const read = await post(readPath, { threadId: thread });
      assert.equal(read.status, 200, read.body.toString());
      const readBot = json(read).bot;
      assert.equal(readBot.threadId, thread);
      const readTask = readBot.tasks.find((task) => task.threadId === thread);
      assert.equal(readTask.unread, false);
      assert.ok((await history()).some(({ id }) => id === readTask.lastReadMessageId));
      assert.equal(readTask.resumeCursors, undefined);
      return settlement;
    } finally {
      session.shutdown();
    }
  }

  assert.equal((await answer(nodePhone, `${botPath}/respond`)).answered, "allow");
  const denied = await answer(transitional, `${botPath}/respond`, { behavior: "deny" });
  const allowed = await answer(direct, `${threadPath}/respond`, { wrongToken: otherToken });
  assert.equal(denied.answered, "deny");
  assert.equal(allowed.answered, "allow");
  const decisions = (await readFile(join(root, "fixture-engine-permissions.jsonl"), "utf8")).trim().split("\n").map(JSON.parse);
  assert.deepEqual(decisions.map(({ answer }) => [answer.behavior, answer.updatedInput]),
    [["deny", undefined], ["allow", asks[0].input]]);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reverted = await nodeFixture(t, root, owner, {}, (_config, dir) => {
    cpSync(join(root, "decisions"), join(dir, "decisions"), { recursive: true });
  });
  const saved = await request(reverted.info.url, `${threadPath}/messages`);
  assert.equal(saved.status, 200);
  for (const { id, answered } of [denied, allowed]) {
    assert.equal(saved.body.messages.find((row) => row.id === id)?.card.answered, answered);
  }
  const activity = await request(reverted.info.url, "/api/admin-activity?what=approvals", {
    headers: { [tokenHeader]: owner },
  });
  assert.equal(activity.status, 200);
  assert.deepEqual(activity.body.entries.map(({ requestId, threadId, who, what }) => [requestId, threadId, who, what]), [
    [allowed.requestId, thread, "This computer", "user-approved"],
    [denied.requestId, thread, "This computer", "user-denied"],
  ]);
});

test("owned SQLite snapshot, task POST, SSE and restart match Node", { skip: process.platform === "win32", timeout: 60_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-task-"));
  t.after(() => removeTempDir(root));
  const seedSendId = randomUUID();
  const seed = await store(root, "seed-http", seedSendId);
  const database = new DatabaseSync(join(root, "registry.db"));
  try {
    const { cursor } = database.prepare("SELECT json_extract(record, '$.resumeCursors.claude') AS cursor FROM threads WHERE owner_id = ? AND json_extract(record, '$.title') = ?")
      .get(seed.bot, "First Node task");
    assert.equal(cursor, "fixture-private-provider-cursor");
    database.exec(`CREATE TRIGGER fixture_reject_task BEFORE INSERT ON threads
      WHEN json_extract(NEW.record, '$.title') = 'Rejected by SQLite'
      BEGIN SELECT RAISE(ABORT, 'fixture rejected insert'); END;`);
  } finally {
    database.close();
  }
  const owner = randomBytes(32).toString("base64url");
  const node = (await nodeFixture(t, root, owner)).info.url;
  const { status, body: { cursor: nodeCursor, ...snapshot } } = await request(node, snapshotPath);
  assert.equal(status, 200);
  assert.equal(snapshot.bots[0].id, seed.bot);
  await writeFile(join(root, "environment-id"), randomUUID());
  const { child, url: rust } = await rustFixture(t, root, owner);
  const headers = { [tokenHeader]: owner, origin: rust, "sec-fetch-site": "same-origin" };
  assert.equal((await request(rust, "/api/auth/session", { headers })).status, 200);
  const browser = { origin: rust, "sec-fetch-site": "same-origin" };
  assert.equal((await request(rust, snapshotPath, { headers: browser })).status, 401);
  const initial = await request(rust, snapshotPath, { headers });
  assert.equal(initial.status, 200);
  const { cursor: rustCursor, ...projected } = initial.body;
  assert.deepEqual(projected, snapshot);
  assert.deepEqual(projected.bots[0].messages.map((line) => line.text), ["Persisted request", "Persisted reply"]);
  assert.equal(projected.bots[0].activeLeafId, projected.bots[0].messages.at(-1).id);
  assert.doesNotMatch(JSON.stringify(projected), /resumeCursors|fixture-private-provider-cursor/);
  const path = `/api/bots/${seed.bot}/tasks`;
  const post = (base, { token = owner, origin = base, content = {} } = {}) => request(base, path, {
    method: "POST",
    headers: { [tokenHeader]: token, origin, "content-type": "application/json" },
    body: JSON.stringify({ title: "Which task survives?", select: false, approvalMode: "ask", ...content }),
  });
  for (const token of ["", randomBytes(32).toString("base64url")]) {
    const expected = await post(node, { token });
    assert.equal(expected.status, 403);
    assert.deepEqual(await post(rust, { token }), expected);
  }
  assert.equal((await post(rust, { origin: "https://fixture.invalid" })).status, 403);
  const full = await post(node, { content: { approvalMode: "full" } });
  assert.equal(full.status, 403);
  assert.deepEqual(await post(rust, { content: { approvalMode: "full" } }), full);
  for (const sendId of [null, false, "too-short", "a".repeat(81)]) {
    const options = { content: { sendId } };
    const invalid = await post(node, options);
    assert.equal(invalid.status, 400);
    assert.deepEqual(await post(rust, options), invalid);
  }
  const repeatSeed = { content: { sendId: seedSendId, title: "Do not duplicate the Node task" } };
  const originalNodeTask = await post(node, repeatSeed);
  assert.equal(originalNodeTask.status, 200);
  assert.equal(originalNodeTask.body.task.threadId, seed.firstTask);
  assert.deepEqual(await post(rust, repeatSeed), originalNodeTask);
  const firstSendId = randomUUID();
  assert.equal((await post(rust, { content: { sendId: firstSendId, title: "Rejected by SQLite" } })).status, 500);
  assert.deepEqual(await request(rust, snapshotPath), initial);
  const badTicket = "/api/events?frames=thread&ticket=not-a-stream-ticket";
  const rejectedTicket = await request(node, badTicket);
  assert.equal(rejectedTicket.status, 401);
  assert.deepEqual(await request(rust, badTicket), rejectedTicket);

  const expected = await post(node, { content: { sendId: firstSendId } });
  const actual = await post(rust, { content: { sendId: firstSendId } });
  assert.equal(expected.status, 201);
  assert.equal(actual.status, 201);
  assert.equal(actual.body.bot.threadId, seed.active);
  assert.deepEqual(normalize(actual.body, actual.body.task), normalize(expected.body, expected.body.task));

  const open = (base, cursor) => openSse(`${base}/api/events?frames=thread&since=${encodeURIComponent(cursor)}`);
  const oracle = await open(node, nodeCursor);
  t.after(() => oracle.close());
  const candidate = await open(rust, rustCursor);
  t.after(() => candidate.close());
  const changed = (task) => (frame) => frame.kind === "bot" && frame.bot.id === seed.bot &&
    frame.bot.tasks.some((thread) => thread.threadId === task.threadId);
  assert.equal((await candidate.until((frame) => frame.kind === "hello")).resumed, true);
  const wanted = await oracle.until(changed(expected.body.task));
  const published = await candidate.until(changed(actual.body.task));
  assert.deepEqual(normalize(published.bot, actual.body.task), normalize(wanted.bot, expected.body.task));

  const updated = await request(rust, snapshotPath);
  assert.equal(updated.body.cursor, `${rustCursor.split(":")[0]}:${published.seq}`);
  assert.deepEqual(updated.body.bots[0].tasks[0], actual.body.task);
  const liveSend = { content: { title: "Live second task", sendId: randomUUID() } };
  const nextNode = await post(node, liveSend);
  const concurrent = await Promise.all([post(rust, liveSend), post(rust, liveSend)]);
  const [duplicate, nextRust] = concurrent.sort((a, b) => a.status - b.status);
  assert.equal(duplicate.status, 200);
  assert.deepEqual(duplicate.body, nextRust.body);
  assert.equal(nextNode.status, 201);
  assert.equal(nextRust.status, 201);
  const live = await candidate.until(changed(nextRust.body.task));
  const nodeLive = await oracle.until(changed(nextNode.body.task));
  assert.equal(live.seq, published.seq + 1);
  assert.deepEqual(normalize(live.bot, nextRust.body.task).tasks[0],
    normalize(nodeLive.bot, nextNode.body.task).tasks[0]);
  assert.deepEqual(candidate.frames.filter(changed(actual.body.task)).map((frame) => frame.seq),
    [published.seq, live.seq]);

  const retry = { content: { ...liveSend.content, title: "Ignored on retry" } };
  assert.deepEqual(await post(rust, retry), { status: 200, body: nextRust.body });
  const lastSnapshot = await request(rust, snapshotPath);
  assert.equal(lastSnapshot.body.cursor, `${rustCursor.split(":")[0]}:${live.seq}`);

  const streamEnded = assert.rejects(candidate.until(() => false, 2_000), /SSE stream closed/);
  await waitForExit(child, { signal: "SIGTERM", graceMs: 2_000 });
  await streamEnded;
  assert.equal(child.exitCode, 0);
  const lease = join(root, "openmausbot-server.lease");
  await assert.rejects(access(lease), { code: "ENOENT" });

  const directRestart = await rustFixture(t, root, owner);
  const afterStop = await request(directRestart.url, snapshotPath);
  const beforeStop = await request(node, snapshotPath);
  assert.deepEqual(await post(directRestart.url, retry), { status: 200, body: nextRust.body });
  assert.deepEqual(await request(directRestart.url, snapshotPath), afterStop);
  assert.deepEqual(afterStop.body.bots[0].tasks.slice(0, 2).map((task) => task.threadId),
    [nextRust.body.task.threadId, actual.body.task.threadId]);
  assert.deepEqual(afterStop.body.bots[0].messages, beforeStop.body.bots[0].messages);
  await waitForExit(directRestart.child, { signal: "SIGKILL" });
  assert.equal(directRestart.child.signalCode, "SIGKILL");
  await access(lease);

  const reopened = await store(root, "write", "Node after HTTP write");
  assert.deepEqual(reopened.previous.slice(0, 2).map((task) => task.threadId),
    [nextRust.body.task.threadId, actual.body.task.threadId]);
  assert.equal(reopened.active, seed.active);
  assert.ok(!reopened.previous.some((task) => task.title === "Rejected by SQLite"));
  assert.equal(reopened.task.title, "Node after HTTP write");

  await assert.rejects(access(lease), { code: "ENOENT" });
  const restartedNode = (await nodeFixture(t, root, owner)).info.url;
  const restarted = await rustFixture(t, root, owner);
  const reloaded = await request(restarted.url, snapshotPath);
  assert.equal(reloaded.status, 200);
  const persisted = await request(restartedNode, snapshotPath);
  assert.equal(persisted.status, 200);
  assert.deepEqual(reloaded.body, { ...persisted.body, cursor: reloaded.body.cursor });
  const nodeRetry = await post(restartedNode, retry);
  assert.equal(nodeRetry.status, 200);
  assert.deepEqual(nodeRetry.body.task, nextRust.body.task);
  assert.deepEqual(await post(restarted.url, retry), nodeRetry);
  assert.deepEqual(await request(restarted.url, snapshotPath), reloaded);
  assert.notEqual(reloaded.body.cursor.split(":")[0], rustCursor.split(":")[0]);
  assert.deepEqual(reloaded.body.bots[0].tasks.slice(0, 3).map((task) => task.threadId),
    [reopened.task.threadId, nextRust.body.task.threadId, actual.body.task.threadId]);
  assert.deepEqual(reloaded.body.bots[0].messages, initial.body.bots[0].messages);
  const previousEpoch = await open(restarted.url, updated.body.cursor);
  t.after(() => previousEpoch.close());
  assert.equal((await previousEpoch.until((frame) => frame.kind === "hello")).resumed, false);
  previousEpoch.close();

  const unfinished = httpRequest(restarted.url + path, {
    method: "POST",
    headers: { [tokenHeader]: owner, "content-type": "application/json", "content-length": "128", expect: "100-continue" },
  });
  t.after(() => unfinished.destroy());
  unfinished.on("error", () => {});
  const readingBody = once(unfinished, "continue", { signal: AbortSignal.timeout(2_000) });
  unfinished.flushHeaders();
  await readingBody;
  unfinished.write('{"title":"Incomplete during shutdown"');
  await waitForExit(restarted.child, { signal: "SIGINT", graceMs: 10_000 });
  assert.equal(restarted.child.exitCode, 0);
  await assert.rejects(access(lease), { code: "ENOENT" });
  const afterPartial = await store(root, "read");
  assert.deepEqual(afterPartial.previous.map((task) => task.threadId),
    reloaded.body.bots[0].tasks.map((task) => task.threadId));

  async function refused(overrides, diagnostic) {
    await assert.rejects(run(binary, [], {
      env: { OMB_DESKTOP_PARENT: "1", OMB_DATA_DIR: root, OMB_CONTRACT_TASK_WRITES: "1", ...overrides },
      timeout: 5_000,
    }), (error) => {
      assert.match(error.stderr, diagnostic);
      assert.doesNotMatch(error.stdout, /openmausbot server on/);
      return true;
    });
  }
  await refused({ OMB_CONTRACT_SNAPSHOT: join(root, "unused.json") }, /task fixture loads storage and cannot accept a snapshot file/);
  const stop = join(root, "registry-stop.json");
  await writeFile(stop, "{}");
  await refused({}, /workspace requires registry recovery/);
  await assert.rejects(access(lease), { code: "ENOENT" });
  await unlink(stop);

  const legacy = join(root, `messages-${seed.active}.json`);
  await writeFile(legacy, "[]");
  await refused({}, /unsupported task fixture workspace/);
  await assert.rejects(access(lease), { code: "ENOENT" });
  await unlink(legacy);
  assert.equal((await store(root, "read")).active, seed.active);
});

const productionTaskCreate = process.env.OMB_RUST_TASK_CREATE_BIN;

async function askTaskParity(t, format, select = false, implicit = false) {
  const root = await mkdtemp(join(tmpdir(), "omb-task-create-default-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seededId = randomUUID();
  const operation = implicit ? format === 2 ? "seed-task-defaults-inline" : "seed-task-defaults"
    : format === 2 ? "seed-switched-inline" : select ? "seed-switched" : "seed-http";
  const seed = await store(root, operation, seededId);
  const owner = randomBytes(32).toString("base64url");
  const reference = await nodeFixture(t, root, owner);
  const node = reference.info.url;
  await writeFile(join(root, "environment-id"), randomUUID());
  const launchRust = (dispatch = "0") => rustFixture(t, root, owner, {
    OMB_CLAUDE_DISPATCH: dispatch, HOME: root, PATH: "/usr/bin:/bin",
  }, undefined, productionTaskCreate);
  rust = await launchRust();
  const path = `/api/bots/${seed.bot}/tasks`;
  const requestTask = async (base, method, path, body, token = owner) => {
    const options = {
      method, headers: { origin: base, [tokenHeader]: token, "content-type": "application/json" },
      body: JSON.stringify(body), signal: AbortSignal.timeout(5_000),
    };
    const response = await fetch(base + path, options);
    const text = await response.text();
    return { status: response.status, body: text ? JSON.parse(text) : null };
  };
  const post = (base, sendId, title = "A new conversation", token) => requestTask(base, "POST", path,
    { ...(implicit ? {} : { select, approvalMode: "ask" }), sendId, title }, token);
  const sendId = randomUUID();
  const checkAdmission = async () => {
    for (const [id, token, status] of [[sendId, "bad-fixture-token", 403], [null, owner, 400], [seededId, owner, 200]]) {
      const expected = await post(node, id, undefined, token);
      assert.equal(expected.status, status);
      assert.deepEqual(await post(rust.url, id, undefined, token), expected);
    }
  };
  await checkAdmission();
  if (implicit) {
    for (const badSelect of [null, "false"]) {
      const body = { select: badSelect, sendId };
      const rejected = await requestTask(node, "POST", path, body);
      assert.deepEqual(rejected, { status: 400, body: { error: "select must be a boolean" } });
      assert.deepEqual(await requestTask(rust.url, "POST", path, body), rejected);
    }
  }
  const endpoints = [node, rust.url];
  const feeds = await Promise.all(endpoints.map((base) => openSse(base + "/api/events?frames=thread")));
  t.after(() => feeds.forEach((feed) => feed.close()));
  await Promise.all(feeds.map((feed) => feed.until((frame) => frame.kind === "hello")));
  const before = (await request(node, snapshotPath)).body.bots.find(({ id }) => id === seed.bot);
  const expected = await post(node, sendId);
  const replies = await Promise.all([post(rust.url, sendId), post(rust.url, sendId)]);
  const [duplicate, actual] = replies.sort((a, b) => a.status - b.status);
  assert.equal(expected.status, 201);
  assert.equal(actual.status, 201);
  assert.deepEqual(duplicate, { status: 200, body: actual.body });
  assert.deepEqual(normalize(actual.body, actual.body.task), normalize(expected.body, expected.body.task));
  assert.equal(actual.body.bot.threadId, select ? actual.body.task.threadId : seed.active);
  assert.equal(actual.body.bot.mainThreadId, before.mainThreadId);
  if (implicit) {
    assert.equal(expected.body.task.approvalMode, "custom");
    assert.deepEqual(expected.body.task.alwaysAllow, ["Read"]);
    assert.deepEqual(expected.body.task.modelSelection, before.modelSelection);
    assert.equal(expected.body.task.followsBotModel, true);
  }
  if (select) {
    assert.ok(before.messages.some(({ text }) => text === "Already selected in Node"));
    const started = (await request(rust.url, snapshotPath)).body.bots.find(({ id }) => id === seed.bot);
    assert.equal(started.threadId, actual.body.task.threadId);
    assert.deepEqual(started.messages, []);
  }
  const tasks = [expected.body.task, actual.body.task];
  const frames = await Promise.all(feeds.map((feed, index) => feed.until((frame) => frame.kind === "bot" &&
    frame.bot.tasks.some((task) => task.threadId === tasks[index].threadId))));
  assert.deepEqual(normalize(frames[1].bot, tasks[1]), normalize(frames[0].bot, tasks[0]));
  const saved = (dir, thread) => {
    const db = new DatabaseSync(join(dir, "registry.db"), { readOnly: true });
    try {
      const row = db.prepare("SELECT record FROM threads WHERE thread_id = ? AND deleted_at IS NULL").get(thread);
      return row && JSON.parse(row.record);
    } finally { db.close(); }
  };
  const stored = [await waitFor(() => saved(reference.info.dataDir, tasks[0].threadId), 10_000), saved(root, tasks[1].threadId)];
  assert.deepEqual(normalize(stored[1], tasks[1]), normalize(stored[0], tasks[0]));
  const readBots = async (dir) => JSON.parse(await readFile(join(dir, "bots.json"), "utf8"));
  if (select) {
    for (const [index, dir] of [reference.info.dataDir, root].entries()) {
      const record = (await readBots(dir)).find(({ id }) => id === seed.bot);
      assert.equal(record.threadId, tasks[index].threadId);
      if (format === 2) assert.deepEqual(record.resumeCursors, {});
      else assert.equal(Object.hasOwn(record, "resumeCursors"), false);
    }
  }
  if (format === 2) {
    const rosters = await Promise.all([reference.info.dataDir, root].map(readBots));
    assert.deepEqual(normalize(rosters[1], tasks[1]), normalize(rosters[0], tasks[0]));
    for (const [index, roster] of rosters.entries()) {
      const bot = roster.find(({ id }) => id === seed.bot);
      assert.equal(bot.threadId, select ? tasks[index].threadId : seed.active);
      assert.deepEqual(bot.tasks[0], stored[index]);
      assert.deepEqual(Object.keys(bot.tasks[0]), Object.keys(stored[index]));
    }
    assert.deepEqual(Object.keys(stored[1]), Object.keys(stored[0]));
    feeds[1].close();
    await waitForExit(rust.child, { signal: "SIGTERM" });
    rust = await launchRust("1");
    endpoints[1] = rust.url;
  }
  const renamed = await Promise.all(endpoints.map((base, index) => requestTask(base, "PATCH", `${path}/${tasks[index].threadId}`, { title: "Renamed before restart" })));
  for (const result of renamed) assert.equal(result.status, 200);
  assert.deepEqual(normalize(renamed[1].body, tasks[1]), normalize(renamed[0].body, tasks[0]));
  if (select) {
    const switched = await Promise.all(endpoints.map((base) =>
      requestTask(base, "POST", `${path}/${seed.active}?seen=0`, {})));
    for (const result of switched) assert.equal(result.status, 200);
    assert.deepEqual(normalize(switched[1].body, tasks[1]), normalize(switched[0].body, tasks[0]));
  }
  const again = await post(node, sendId, "Ignored on retry");
  assert.equal(again.status, 200);
  assert.equal(again.body.task.title, "Renamed before restart");
  feeds.forEach((feed) => feed.close());
  await waitForExit(rust.child, { signal: "SIGTERM" });
  rust = await launchRust();
  const retry = await post(rust.url, sendId, "Ignored on retry");
  assert.equal(retry.status, 200);
  if (select) assert.equal(retry.body.bot.threadId, seed.active);
  assert.deepEqual(normalize(retry.body, tasks[1]), normalize(again.body, tasks[0]));
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = (await nodeFixture(t, root, owner)).info.url;
  assert.deepEqual(await post(reopened, sendId, "Ignored on retry"), retry);
}

test("default unselected Ask task creation matches pinned Node", {
  skip: process.platform === "win32" || !productionTaskCreate, timeout: 45_000,
}, (t) => askTaskParity(t, 3));

test("default unselected Ask task creation matches pinned Node on format 2", {
  skip: process.platform === "win32" || !productionTaskCreate, timeout: 45_000,
}, (t) => askTaskParity(t, 2));

for (const format of [2, 3]) {
  test(`default selected Ask task creation matches pinned Node on format ${format}`, {
    skip: process.platform === "win32" || !productionTaskCreate, timeout: 45_000,
  }, (t) => askTaskParity(t, format, true));
  test(`default implicit task creation matches pinned Node on format ${format}`, {
    skip: process.platform === "win32" || !productionTaskCreate, timeout: 45_000,
  }, (t) => askTaskParity(t, format, true, true));
}

test("default implicit task creation uses a saved model pick like pinned Node", {
  skip: process.platform === "win32" || !productionTaskCreate, timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-task-model-pick-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-task-defaults-picked", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const node = (await nodeFixture(t, root, owner)).info.url;
  await writeFile(join(root, "environment-id"), randomUUID());
  rust = await rustFixture(t, root, owner, { HOME: root, PATH: "/usr/bin:/bin" }, undefined, productionTaskCreate);
  const post = (base) => request(base, `/api/bots/${seed.bot}/tasks`, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify({ title: "Use the saved pick" }),
  });
  const expected = await post(node);
  assert.equal(expected.status, 201);
  assert.deepEqual(expected.body.task.modelSelection, { instanceId: "claude", model: "claude-opus-5" });
  const actual = await post(rust.url);
  const ids = new Set([expected.body.task.threadId, actual.body.task.threadId]);
  const same = (value) => JSON.parse(JSON.stringify(value, (key, entry) =>
    ids.has(entry) ? "<created>" : ["createdAt", "updatedAt", "creationKey"].includes(key) ? 0 : entry));
  assert.deepEqual(same(actual), same(expected));
});

test("paired phones rename, pin and archive an existing conversation through either Companion", {
  skip: process.platform === "win32", timeout: 40_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-mobile-thread-metadata-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-message-pin", randomUUID());
  const messages = new DatabaseSync(join(root, "messages.db"), { readOnly: true });
  const message = messages.prepare("SELECT id FROM messages WHERE thread_id = ?").get(seed.firstTask).id;
  messages.close();
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  const node = await nodeFixture(t, root, owner, { OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken });
  const nodePhone = await pairReferencePhone(t, node.info.url, companionToken);
  const fleet = join(root, "companion");
  const script = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
  const { stdout } = await run(process.execPath, [script, "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: fleet }, timeout: 10_000,
  });
  const { key, token, otherToken } = JSON.parse(stdout);
  rust = await rustFixture(t, root, owner, {
    OMB_CONTRACT_COMPANION_DIR: fleet, OMB_CONTRACT_ENGINE_NODE: process.execPath,
    OMB_CONTRACT_ENGINE_REPLY: "Phone edit reply",
  }, companionToken);
  const transitional = await pairReferencePhone(t, rust.url, companionToken);
  const remoteStatic = Buffer.from(key, "base64url");
  const direct = { token, connect: (bearer) => dial({
    url: rust.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
    remoteStatic, psk: psk(credentialHash(bearer), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
  }) };
  const botPath = `/api/bots/${seed.bot}/tasks`;
  const path = `${botPath}/${seed.firstTask}`;
  const task = (bot) => bot.tasks.find(({ threadId }) => threadId === seed.firstTask);
  const noProviderCursor = (value) => {
    const encoded = JSON.stringify(value);
    assert.doesNotMatch(encoded, /resumeCursors|fixture-private-provider-cursor/);
  };

  async function edit(phone, payload, probe = false) {
    const session = await phone.connect(phone.token);
    const send = (route, body, bearer = phone.token) => http(session, "PATCH", route, {
      token: bearer, headers: { "content-type": "application/json" }, body: JSON.stringify(body),
    });
    try {
      const snapshot = await http(session, "GET", snapshotPath, { token: phone.token });
      assert.equal(snapshot.status, 200);
      const { cursor } = json(snapshot);
      if (probe) {
        assert.equal((await send(path, payload, "")).status, 401);
        assert.equal((await send(path, payload, otherToken)).status, 401);
        assert.equal((await send(path + "/settings", payload)).status, 404);
        assert.equal((await send(botPath + "/missing", payload)).status, 404);
        assert.equal((await send(path, { title: "Too large", extra: "x".repeat(8192) })).status, 413);
        const unsupported = await send(path, { ...payload, approvalMode: "full" });
        assert.deepEqual({ status: unsupported.status, body: json(unsupported) }, {
          status: 400, body: { error: "unsupported thread setting" },
        });
        const afterDenied = await http(session, "GET", snapshotPath, { token: phone.token });
        assert.deepEqual(json(afterDenied), json(snapshot));
      }
      const response = await send(path, payload);
      assert.equal(response.status, 200, response.body.toString());
      assert.equal(response.headers["cache-control"], "private, no-store");
      const body = json(response);
      assert.equal(body.bot.threadId, seed.active);
      assert.equal(body.task.title, payload.title);
      assert.equal(body.task.pinned, payload.pinned || undefined);
      assert.equal(body.task.archivedAt, payload.archivedAt ?? undefined);
      assert.equal(body.task.snoozedUntil, payload.snoozedUntil ?? undefined);
      assert.equal(body.task.link, payload.link ?? undefined);
      assert.equal(body.task.linkAuto, payload.link === null ? false : undefined);
      assert.equal(body.task.pinnedMessageId, payload.pinnedMessageId ?? undefined);
      noProviderCursor(body);
      const frames = await replay(session, phone.token, cursor, (frame) =>
        frame.kind === "bot" && task(frame.bot)?.title === payload.title);
      const update = frames.at(-1);
      assert.equal(update.tasksPartial, true);
      assert.equal(update.bot.tasks.length, 1);
      assert.equal(task(update.bot).pinned, payload.pinned || undefined);
      assert.equal(task(update.bot).archivedAt, payload.archivedAt ?? undefined);
      assert.equal(task(update.bot).snoozedUntil, payload.snoozedUntil ?? undefined);
      assert.equal(task(update.bot).link, payload.link ?? undefined);
      assert.equal(task(update.bot).pinnedMessageId, payload.pinnedMessageId ?? undefined);
      noProviderCursor(update);
      return { body, update: { ...update, seq: 0 } };
    } finally {
      session.shutdown();
    }
  }

  const viaBridge = { title: "Archived via the Node Companion", pinned: true, archivedAt: 0, snoozedUntil: 0, pinnedMessageId: message, link: "https://example.test/review" };
  assert.deepEqual(await edit(transitional, viaBridge), await edit(nodePhone, viaBridge));
  const viaRust = { title: "Restored via the Rust Companion", pinned: false, archivedAt: null, snoozedUntil: null, pinnedMessageId: null, link: null };
  assert.deepEqual(await edit(direct, viaRust, true), await edit(nodePhone, viaRust));

  const branchPath = `/api/bots/${seed.bot}/active-branch`;
  async function selectBranch(phone, probe = false) {
    const session = await phone.connect(phone.token);
    const select = (body, bearer = phone.token) => http(session, "POST", branchPath, {
      token: bearer, headers: { "content-type": "application/json" }, body: JSON.stringify(body),
    });
    try {
      const target = { threadId: seed.firstTask, messageId: message };
      if (probe) {
        assert.equal((await select(target, otherToken)).status, 401);
        assert.equal((await select({ ...target, payload: "x".repeat(8192) })).status, 413);
      }
      const unpinned = await select({ messageId: message });
      assert.equal(unpinned.status, 409);
      const snapshot = await http(session, "GET", snapshotPath, { token: phone.token });
      const reply = await select(target);
      assert.equal(reply.status, 200, reply.body.toString());
      assert.deepEqual(json(reply), { activeLeafId: message });
      const frames = await replay(session, phone.token, json(snapshot).cursor, (frame) =>
        frame.kind === "thread" && frame.threadId === seed.firstTask);
      const update = frames.at(-1);
      assert.equal(update.activeLeafId, message);
      return { unpinned: json(unpinned), reply: json(reply), update: { ...update, seq: 0 } };
    } finally {
      session.shutdown();
    }
  }
  const nodeBranch = await selectBranch(nodePhone);
  assert.deepEqual(await selectBranch(transitional), nodeBranch);
  assert.deepEqual(await selectBranch(direct, true), nodeBranch);

  const editPath = `/api/bots/${seed.bot}/messages/${message}/edit`;
  const editId = randomUUID();
  const editInput = {
    threadId: seed.firstTask, text: "New words from the phone", sendId: editId,
    dataContext: { cardId: "c_12", draftSql: "select 1 -- " + " ".repeat(10_000) },
  };
  async function editRequest(phone, probe = false) {
    const session = await phone.connect(phone.token);
    const send = (input, bearer = phone.token) => http(session, "POST", editPath, {
      token: bearer, headers: { "content-type": "application/json" }, body: JSON.stringify(input),
    });
    try {
      if (probe) {
        assert.equal((await send(editInput, otherToken)).status, 401);
        const { threadId: _threadId, ...unpinned } = editInput;
        assert.equal((await send(unpinned)).status, 409);
      }
      const response = await send(editInput);
      assert.equal(response.status, 202, response.body.toString());
      assert.equal(response.headers["cache-control"], "private, no-store");
      const { ok, message: fork, threadId } = json(response);
      assert.equal(ok, true);
      assert.equal(threadId, undefined);
      assert.equal(fork.text, editInput.text);
      assert.deepEqual(fork.dataContext, editInput.dataContext);
      assert.equal(fork.parentId, null);
      return fork.id;
    } finally {
      session.shutdown();
    }
  }
  await editRequest(nodePhone);
  const phoneEdit = await editRequest(direct, true);
  assert.equal(await editRequest(transitional), phoneEdit);
  const pagePath = `/api/threads/${seed.firstTask}/messages`;
  await waitFor(async () => (await request(rust.url, pagePath)).body.messages.some((row) =>
    row.requestMessageId === phoneEdit && row.turnSucceeded === true), 4_000);

  const forged = await request(rust.url, path, {
    method: "PATCH", body: JSON.stringify({ title: "Forged" }), headers: {
      "content-type": "application/json", "x-openmausbot-companion": "1",
      "x-openmausbot-companion-device": "fixture", "x-openmausbot-companion-auth": token,
    },
  });
  assert.equal(forged.status, 403);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = await nodeFixture(t, root, owner);
  const saved = await request(reopened.info.url, snapshotPath);
  assert.equal(task(saved.body.bots[0]).title, viaRust.title);
  assert.equal(task(saved.body.bots[0]).pinned, undefined);
  assert.equal(task(saved.body.bots[0]).archivedAt, undefined);
  assert.equal(task(saved.body.bots[0]).pinnedMessageId, undefined);
  const savedRows = (await request(reopened.info.url, pagePath)).body.messages;
  assert.equal(savedRows.filter((row) => row.sendId === editId).length, 1);
  const savedEdit = savedRows.find((row) => row.sendId === editId);
  assert.equal(savedEdit.id, phoneEdit);
  assert.deepEqual(savedEdit.dataContext, editInput.dataContext);
});

async function messagePinParity(t, format, executable) {
  const root = await mkdtemp(join(tmpdir(), "omb-message-pin-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, format === 2 ? "seed-message-pin-inline" : "seed-message-pin", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const reference = await nodeFixture(t, root, owner);
  const node = reference.info.url;
  const env = executable === binary ? {} : { HOME: root, PATH: "/usr/bin:/bin",
    ...(format === 2 ? { OMB_CLAUDE_DISPATCH: "1" } : {}) };
  const storedPins = async (dir) => {
    const record = JSON.parse(await readFile(join(dir, "bots.json"), "utf8")).find(({ id }) => id === seed.bot);
    let tasks = record.tasks;
    if (format === 3) {
      const registry = new DatabaseSync(join(dir, "registry.db"), { readOnly: true });
      try {
        tasks = registry.prepare("SELECT record FROM threads WHERE owner_id = ? AND deleted_at IS NULL ORDER BY seq")
          .all(seed.bot).map(({ record }) => JSON.parse(record));
      } finally { registry.close(); }
    }
    return { active: record.threadId, main: record.mainThreadKept?.id, pinnedMessageId: record.pinnedMessageId,
      tasks: tasks.map(({ threadId, pinned, pinnedMessageId }) => ({ threadId, pinned, pinnedMessageId })) };
  };
  const path = (thread) => `/api/bots/${seed.bot}/tasks/${thread}`;
  const patch = (base, thread, body) => request(base, path(thread), {
    method: "PATCH", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const select = (base, thread) => request(base, path(thread) + "?messages=50&seen=0", {
    method: "POST", headers: { origin: base, [tokenHeader]: owner },
  });
  const beforeNode = await request(node, snapshotPath);
  const initial = beforeNode.body.bots[0].pinnedMessageId;
  assert.equal(beforeNode.body.bots[0].messages.find((message) => message.id === initial)?.text, "Persisted request");
  rust = await rustFixture(t, root, owner, env, undefined, executable);
  const beforeRust = await request(rust.url, snapshotPath);
  assert.equal(beforeRust.status, 200);
  assert.deepEqual(beforeRust.body.bots[0], beforeNode.body.bots[0]);

  const sqlite = new DatabaseSync(join(root, "messages.db"), { readOnly: true });
  const other = sqlite.prepare("SELECT id FROM messages WHERE thread_id = ?").get(seed.firstTask).id;
  sqlite.close();
  for (const input of [other, "unknown-message", true]) {
    const expected = await patch(node, seed.active, { title: "Do not apply", pinnedMessageId: input });
    assert.equal(expected.status, 400);
    assert.deepEqual(await patch(rust.url, seed.active, { title: "Do not apply", pinnedMessageId: input }), expected);
  }
  assert.deepEqual(await request(rust.url, snapshotPath), beforeRust);

  const streams = await Promise.all([node, rust.url].map((base) => openSse(base + "/api/events?frames=thread")));
  t.after(() => streams.forEach((stream) => stream.close()));
  await Promise.all(streams.map((stream) => stream.until((frame) => frame.kind === "hello")));
  const rosterPath = join(root, "bots.json");
  const roster = await readFile(rosterPath, "utf8");
  const inactive = { pinnedMessageId: other, pinned: true };
  const expected = await patch(node, seed.firstTask, inactive);
  assert.equal(expected.status, 200);
  assert.equal(expected.body.task.pinnedMessageId, other);
  assert.equal(expected.body.bot.pinnedMessageId, initial);
  assert.deepEqual(await patch(rust.url, seed.firstTask, inactive), expected);
  if (executable === binary) {
    assert.equal(await readFile(rosterPath, "utf8"), roster);
  } else if (format === 2) {
    const saved = JSON.parse(await readFile(rosterPath, "utf8"));
    const task = saved[0].tasks.find((row) => row.threadId === seed.firstTask);
    assert.equal(task.pinnedMessageId, other);
    assert.equal(task.pinned, true);
    assert.equal(saved[0].pinnedMessageId, (await storedPins(reference.info.dataDir)).pinnedMessageId);
  }
  const [nodeFrame, rustFrame] = await Promise.all(streams.map((stream) => stream.until(
    (frame) => frame.kind === "bot" && frame.bot.tasks.some((task) => task.pinnedMessageId === other),
  )));
  assert.deepEqual({ ...rustFrame, seq: 0 }, { ...nodeFrame, seq: 0 });
  streams.forEach((stream) => stream.close());

  const choose = await select(node, seed.firstTask);
  assert.equal(choose.body.bot.pinnedMessageId, other);
  assert.deepEqual(await select(rust.url, seed.firstTask), choose);
  const selectedPin = JSON.parse(await readFile(rosterPath, "utf8"))[0].pinnedMessageId;
  if (format === 3) {
    assert.equal(selectedPin, undefined);
  } else {
    const selectedNode = await waitFor(async () => {
      const record = await storedPins(reference.info.dataDir);
      return record.active === seed.firstTask && record;
    });
    assert.equal(selectedNode.pinnedMessageId, other);
    assert.equal(selectedPin, selectedNode.pinnedMessageId);
  }
  const beforeFailure = await request(rust.url, snapshotPath);
  if (format === 3) {
    const registry = new DatabaseSync(join(root, "registry.db"));
    try {
      registry.exec("CREATE TRIGGER reject_pin BEFORE UPDATE OF record ON threads BEGIN SELECT RAISE(ABORT, 'fixture rejected clearing pin'); END;");
      assert.equal((await patch(rust.url, seed.firstTask, { pinnedMessageId: "" })).status, 500);
    } finally {
      registry.exec("DROP TRIGGER reject_pin");
      registry.close();
    }
  } else {
    await rename(rosterPath, rosterPath + ".save");
    try {
      assert.equal((await patch(rust.url, seed.firstTask, { pinnedMessageId: "" })).status, 500);
    } finally {
      await rename(rosterPath + ".save", rosterPath);
    }
  }
  assert.deepEqual(await request(rust.url, snapshotPath), beforeFailure);
  const cleared = await patch(node, seed.firstTask, { pinnedMessageId: "" });
  assert.equal(cleared.body.bot.pinnedMessageId, undefined);
  assert.equal(cleared.body.task.pinnedMessageId, undefined);
  assert.deepEqual(await patch(rust.url, seed.firstTask, { pinnedMessageId: "" }), cleared);
  if (format === 2) assert.equal((await storedPins(root)).pinnedMessageId, undefined);
  const reselect = await select(node, seed.active);
  assert.equal(reselect.body.bot.pinnedMessageId, initial);
  assert.deepEqual(await select(rust.url, seed.active), reselect);
  assert.deepEqual(await patch(rust.url, seed.active, { pinnedMessageId: null }),
    await patch(node, seed.active, { pinnedMessageId: null }));
  assert.deepEqual(await patch(rust.url, seed.firstTask, inactive), await patch(node, seed.firstTask, inactive));

  await waitForExit(rust.child, { signal: "SIGTERM" });
  rust = await rustFixture(t, root, owner, env, undefined, executable);
  assert.deepEqual((await request(rust.url, snapshotPath)).body.bots[0], (await request(node, snapshotPath)).body.bots[0]);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const lastNodeSnapshot = (await request(node, snapshotPath)).body.bots[0];
  if (executable !== binary) {
    const savedNode = await storedPins(reference.info.dataDir);
    assert.deepEqual(await storedPins(root), savedNode);
  }
  const reopened = (await nodeFixture(t, root, owner)).info.url;
  assert.deepEqual((await request(reopened, snapshotPath)).body.bots[0], lastNodeSnapshot);
  const continued = await patch(reopened, seed.active, { pinnedMessageId: initial });
  assert.equal(continued.status, 200);
  assert.equal(continued.body.bot.pinnedMessageId, initial);
}
test("message pins belong to their conversation and follow its selection through Node rollback", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => messagePinParity(t, 3, binary));

const productionMessagePin = process.env.OMB_RUST_MESSAGE_PIN_BIN;
for (const format of [2, 3]) {
  test(`default message pin follows selection and survives Node reopen on format ${format}`, {
    skip: process.platform === "win32" || !productionMessagePin, timeout: 45_000,
  }, (t) => messagePinParity(t, format, productionMessagePin));
}

test("desktop renames and pins a saved conversation without moving it", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-thread-metadata-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-switched", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const node = (await nodeFixture(t, root, owner)).info.url;
  rust = await rustFixture(t, root, owner);
  const patch = (base, thread, body, token = owner) => request(base, `/api/bots/${seed.bot}/tasks/${thread}`, {
    method: "PATCH", headers: { origin: base, [tokenHeader]: token, "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const lookup = (bot, thread) => bot.tasks.find((task) => task.threadId === thread);
  const streams = await Promise.all([node, rust.url].map((base) => openSse(base + "/api/events?frames=thread")));
  t.after(() => streams.forEach((stream) => stream.close()));
  await Promise.all(streams.map((stream) => stream.until((frame) => frame.kind === "hello")));
  const before = await request(rust.url, snapshotPath);
  const beforeNode = await request(node, snapshotPath);

  for (const [thread, body] of [
    ["missing", { title: "Other" }], [seed.firstTask, { title: null }], [seed.firstTask, { pinned: "true" }],
    [seed.firstTask, { approval: "full" }], [seed.firstTask, []],
  ]) {
    const expected = await patch(node, thread, body);
    assert.ok(expected.status >= 400);
    assert.deepEqual(await patch(rust.url, thread, body), expected);
  }
  assert.equal((await patch(rust.url, seed.firstTask, { title: "Denied" }, "wrong")).status, 403);
  const db = new DatabaseSync(join(root, "registry.db"));
  try {
    db.exec("CREATE TRIGGER reject_metadata BEFORE UPDATE OF record ON threads BEGIN SELECT RAISE(ABORT, 'fixture rejected metadata'); END;");
    assert.equal((await patch(rust.url, seed.firstTask, { title: "Rolled back", pinned: true })).status, 500);
  } finally {
    db.exec("DROP TRIGGER reject_metadata");
    db.close();
  }
  assert.deepEqual(await request(rust.url, snapshotPath), before);

  for (const [body, expectedTitle, pinned] of [
    [{ title: "\uFEFF  " + "😀".repeat(41) + "  ", pinned: true }, "😀".repeat(40), true],
    [{ title: "   ", pinned: false }, "New thread", undefined],
    [{ title: "Keep after restart", pinned: true }, "Keep after restart", true],
  ]) {
    const expected = await patch(node, seed.firstTask, body);
    assert.equal(expected.status, 200);
    const result = await patch(rust.url, seed.firstTask, body);
    assert.deepEqual(result, expected);
    assert.equal(result.body.bot.threadId, seed.active);
    assert.equal(result.body.bot.mainThreadId, before.body.bots[0].mainThreadId);
    assert.equal(result.body.task.title, expectedTitle);
    assert.equal(result.body.task.titleMode, "manual");
    assert.equal(result.body.task.pinned, pinned);
    const isUpdate = (frame) => frame.kind === "bot" && lookup(frame.bot, seed.firstTask)?.title === expectedTitle;
    const [oracle, actual] = await Promise.all(streams.map((stream) => stream.until(isUpdate)));
    assert.deepEqual({ ...actual, seq: 0 }, { ...oracle, seq: 0 });
  }

  const main = before.body.bots[0].mainThreadId;
  const expectedMain = await patch(node, main, { pinned: true });
  assert.equal(expectedMain.body.task.title, "New thread");
  assert.equal(lookup(expectedMain.body.bot, main).title, "Main");
  assert.deepEqual(await patch(rust.url, main, { pinned: true }), expectedMain);

  const wholeStreams = await Promise.all([
    [node, beforeNode.body.cursor], [rust.url, before.body.cursor],
  ].map(([base, cursor]) => openSse(base + "/api/events?since=" + encodeURIComponent(cursor))));
  t.after(() => wholeStreams.forEach((stream) => stream.close()));
  for (const stream of wholeStreams) {
    assert.equal((await stream.until((frame) => frame.kind === "hello")).resumed, false);
  }
  for (const base of [node, rust.url]) {
    assert.equal((await patch(base, seed.active, { title: "Current conversation" })).status, 200);
  }
  const whole = await Promise.all(wholeStreams.map((stream) => stream.until(
    (frame) => frame.kind === "bot" && lookup(frame.bot, seed.active)?.title === "Current conversation",
  )));
  assert.equal(whole[1].tasksPartial, undefined);
  assert.deepEqual({ ...whole[1], seq: 0 }, { ...whole[0], seq: 0 });
  wholeStreams.forEach((stream) => stream.close());

  streams[1].close();
  await waitForExit(rust.child, { signal: "SIGTERM" });
  rust = await rustFixture(t, root, owner);
  const after = await request(rust.url, snapshotPath);
  assert.equal(lookup(after.body.bots[0], seed.firstTask).pinned, true);
  assert.equal(lookup(after.body.bots[0], seed.firstTask).title, "Keep after restart");
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = await nodeFixture(t, root, owner);
  const next = await patch(reopened.info.url, seed.firstTask, { pinned: false });
  assert.equal(next.status, 200);
  assert.equal(next.body.task.pinned, undefined);
  assert.equal(next.body.task.title, "Keep after restart");
});

test("Rust opens an archived Node conversation without making it main or unread", {
  skip: process.platform === "win32", timeout: 40_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-archived-conversation-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-archived", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const node = (await nodeFixture(t, root, owner)).info.url;
  const nodeSnapshot = await request(node, snapshotPath);
  assert.equal(nodeSnapshot.status, 200);
  const expected = nodeSnapshot.body.bots[0];
  const task = (bot) => bot.tasks.find(({ threadId }) => threadId === seed.archived);
  assert.equal(task(expected).archivedAt, 0);
  assert.equal(task(expected).unread, true);
  assert.equal(task(expected).title, "New thread");
  assert.equal(expected.unread, false);
  assert.equal(expected.mainThreadId, seed.active);
  assert.equal(expected.threadId, seed.active);

  rust = await rustFixture(t, root, owner);
  const initial = await request(rust.url, snapshotPath);
  assert.equal(initial.status, 200);
  assert.deepEqual(initial.body.bots[0], expected);
  const choose = (base) => request(base, `/api/bots/${seed.bot}/tasks/${seed.archived}?messages=50&seen=0`, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner },
  });
  const read = (base) => request(base, `/api/bots/${seed.bot}/read`, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify({ threadId: seed.archived }),
  });
  const chosen = await choose(node);
  assert.equal(chosen.status, 200);
  assert.ok(chosen.body.bot.messages.some(({ text }) => text === "Persisted reply"));
  assert.deepEqual(await choose(rust.url), chosen);
  const marked = await read(node);
  assert.equal(marked.status, 200);
  assert.deepEqual(await read(rust.url), marked);
  assert.equal(task(marked.body.bot).unread, false);
  assert.equal(task(marked.body.bot).archivedAt, 0);

  const markUnread = (base) => request(base, `/api/bots/${seed.bot}`, {
    method: "PATCH", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify({ unread: true }),
  });
  const unread = await markUnread(node);
  assert.equal(unread.status, 200);
  assert.equal(unread.body.bot.unread, true);
  assert.equal(task(unread.body.bot).unread, false);
  assert.equal(unread.body.bot.tasks.find(({ threadId }) => threadId === seed.active).unread, true);
  assert.deepEqual(await markUnread(rust.url), unread);

  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = await nodeFixture(t, root, owner);
  const saved = await request(reopened.info.url, snapshotPath);
  assert.equal(task(saved.body.bots[0]).unread, false);
  assert.equal(task(saved.body.bots[0]).archivedAt, 0);
  assert.equal(saved.body.bots[0].mainThreadId, seed.active);
});

async function archiveParity(t, format, executable) {
  const root = await mkdtemp(join(tmpdir(), "omb-archive-write-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, format === 2 ? "seed-switched-inline" : "seed-switched", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const node = (await nodeFixture(t, root, owner)).info.url;
  const env = format === 2 ? { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: "/usr/bin:/bin" } : {};
  rust = await rustFixture(t, root, owner, env, undefined, executable);
  const before = await request(rust.url, snapshotPath);
  const main = before.body.bots[0].mainThreadId;
  assert.notEqual(main, seed.firstTask);
  assert.notEqual(main, seed.active);
  const patch = (base, body, thread = main) => request(base, `/api/bots/${seed.bot}/tasks/${thread}`, {
    method: "PATCH", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: typeof body === "string" ? body : JSON.stringify(body),
  });
  for (const archivedAt of [-1, "0", false]) {
    const expected = await patch(node, { archivedAt });
    assert.equal(expected.status, 400);
    assert.deepEqual(await patch(rust.url, { archivedAt }), expected);
  }

  if (format === 3) {
    const db = new DatabaseSync(join(root, "registry.db"));
    try {
      db.exec(`CREATE TRIGGER reject_archive BEFORE INSERT ON registry_meta WHEN NEW.key = 'undo'
        BEGIN SELECT RAISE(ABORT, 'fixture rejected archive journal'); END;`);
      const saved = () => db.prepare("SELECT record FROM threads WHERE thread_id = ?").get(main).record;
      const original = saved();
      assert.equal((await patch(rust.url, { archivedAt: 0, pinned: true })).status, 500);
      assert.equal(saved(), original);
    } finally {
      db.exec("DROP TRIGGER reject_archive");
      db.close();
    }
  } else {
    const roster = join(root, "bots.json");
    const original = await readFile(roster, "utf8");
    await rename(roster, roster + ".saved");
    try {
      assert.equal((await patch(rust.url, { archivedAt: 0, pinned: true })).status, 500);
    } finally {
      await rename(roster + ".saved", roster);
    }
    assert.equal(await readFile(roster, "utf8"), original);
  }
  assert.deepEqual(await request(rust.url, snapshotPath), before);

  const streams = await Promise.all([node, rust.url].map((base) => openSse(base + "/api/events?frames=thread")));
  t.after(() => streams.forEach((stream) => stream.close()));
  await Promise.all(streams.map((stream) => stream.until((frame) => frame.kind === "hello")));
  const archive = executable === binary ? { archivedAt: 0, pinned: true } : '{"archivedAt":-0,"pinned":true}';
  const expected = await patch(node, archive);
  assert.equal(expected.status, 200);
  assert.equal(expected.body.task.archivedAt, 0);
  assert.equal(expected.body.task.title, "New thread");
  assert.equal(expected.body.bot.threadId, seed.active);
  assert.equal(expected.body.bot.mainThreadId, seed.active);
  assert.equal(expected.body.bot.tasks.find((task) => task.threadId === seed.firstTask).title, "First Node task");
  assert.deepEqual(await patch(rust.url, archive), expected);
  const [nodeEvent, rustEvent] = await Promise.all(streams.map((stream) => stream.until(
    (frame) => frame.kind === "bot" && frame.bot.tasks.some((task) => task.threadId === main && task.archivedAt === 0),
  )));
  assert.deepEqual({ ...rustEvent, seq: 0 }, { ...nodeEvent, seq: 0 });
  streams.forEach((stream) => stream.close());

  await waitForExit(rust.child, { signal: "SIGTERM" });
  rust = await rustFixture(t, root, owner, env, undefined, executable);
  const afterRestart = await request(rust.url, snapshotPath);
  assert.equal(afterRestart.body.bots[0].mainThreadId, seed.active);

  const restore = { archivedAt: null, pinned: false };
  const restored = await patch(node, restore);
  assert.equal(restored.status, 200);
  assert.equal(restored.body.task.archivedAt, undefined);
  assert.equal(restored.body.bot.mainThreadId, seed.active);
  assert.deepEqual(await patch(rust.url, restore), restored);

  for (const thread of [seed.firstTask, seed.active, main]) {
    const closed = await patch(node, { archivedAt: 1.5 }, thread);
    assert.equal(closed.status, 200);
    assert.equal(closed.body.bot.threadId, seed.active);
    assert.deepEqual(await patch(rust.url, { archivedAt: 1.5 }, thread), closed);
  }
  const allArchived = await request(node, snapshotPath);
  assert.ok(allArchived.body.bots[0].tasks.every((task) => task.archivedAt === 1.5));
  assert.deepEqual((await request(rust.url, snapshotPath)).body.bots[0], allArchived.body.bots[0]);
  const reactivated = await patch(node, { archivedAt: null });
  assert.equal(reactivated.status, 200);
  assert.equal(reactivated.body.bot.mainThreadId, main);
  assert.deepEqual(await patch(rust.url, { archivedAt: null }), reactivated);

  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = await nodeFixture(t, root, owner);
  const saved = await request(reopened.info.url, snapshotPath);
  assert.equal(saved.status, 200);
  assert.deepEqual(saved.body.bots[0], (await request(node, snapshotPath)).body.bots[0]);
}
test("desktop archives and restores the main conversation across Rust restart and Node switchback", {
  skip: process.platform === "win32", timeout: 45_000,
}, (t) => archiveParity(t, 3, binary));

const productionArchive = process.env.OMB_RUST_ARCHIVE_BIN;
for (const format of [2, 3]) {
  test(`default archive and restore follows Node through restart on format ${format}`, {
    skip: process.platform === "win32" || !productionArchive, timeout: 45_000,
  }, (t) => archiveParity(t, format, productionArchive));
}

async function linkParity(t, format, executable) {
  const production = executable !== binary;
  const root = await mkdtemp(join(tmpdir(), "omb-thread-link-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, format === 2 ? "seed-switched-inline" : "seed-switched", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const links = ["https://github.com/o/r/pull/12", "https://gitlab.example/g/p/-/merge_requests/3"];
  const replies = [
    ["First https://github.com/o/r/pull/1", `Later ${links[0]} followed by https://github.com/o/r/pull/25x`],
    `Moved to ${links[1]}`,
    "Manual stays over https://github.com/o/r/pull/30",
    "Cleared stays over https://github.com/o/r/pull/31",
  ];
  const engine = (label) => ({
    FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify(replies),
    FAKE_CLAUDE_REPLY_STATE: join(root, `reply-count-${label}`),
  });
  const reference = await nodeFixture(t, root, owner, engine("node"));
  const node = reference.info.url;
  const cli = join(root, "claude");
  const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
  const launchRust = async (turn) => {
    if (!production) return rustFixture(t, root, owner, {
      FAKE_CLAUDE_REPLIES: JSON.stringify([replies[turn]]), OMB_CONTRACT_ENGINE_NODE: process.execPath,
    });
    await writeFile(cli, `#!/bin/sh\nexport FAKE_CLAUDE_TOOL_CALLS='[]'\nexport FAKE_CLAUDE_REPLIES=${quote(JSON.stringify([replies[turn]]))}\nexec ${quote(process.execPath)} ${quote(upstreamPath("server/testing/fake-claude-cli.ts"))} "$@"\n`, { mode: 0o700 });
    await writeFile(join(root, "config.json"), JSON.stringify({ instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } } }));
    return rustFixture(t, root, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: "/usr/bin:/bin" }, undefined, executable);
  };
  rust = await launchRust(0);
  if (production) {
    // The first start reads Claude's models through its CLI after the port opens. The list is saved and its `config`
    // frame published in one step, so a snapshot taken once the list exists has a settled cursor.
    await waitFor(() => stat(join(root, "providers/engine-models/claude.json")).catch(() => false), 10_000);
  }
  const botPath = `/api/bots/${seed.bot}`;
  const taskPath = (id) => `${botPath}/tasks/${id}`;
  const call = (base, path, method, body) => request(base, path, {
    method, headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const patch = (base, link, id = seed.active) => call(base, taskPath(id), "PATCH", { link });
  const active = (bot) => bot.tasks.find(({ threadId }) => threadId === seed.active);
  const view = async (base) => (await request(base, snapshotPath)).body.bots[0];
  const original = await request(rust.url, snapshotPath);
  const savedTask = async (directory) => {
    if (format === 2) {
      const bots = JSON.parse(await readFile(join(directory, "bots.json"), "utf8"));
      return active(bots.find((bot) => bot.id === seed.bot));
    }
    const db = new DatabaseSync(join(directory, "registry.db"), { readOnly: true });
    try {
      return JSON.parse(db.prepare("SELECT record FROM threads WHERE thread_id = ?").get(seed.active).record);
    } finally {
      db.close();
    }
  };
  for (const invalid of ["", "javascript:alert(1)", "file:///example", "ftp://example.test", "not a url",
    7, `https://example.test/${"a".repeat(2048)}`, `https://example.test/${"é".repeat(1000)}`]) {
    const expected = await patch(node, invalid);
    assert.equal(expected.status, 400);
    assert.deepEqual(await patch(rust.url, invalid), expected);
  }
  assert.deepEqual(await request(rust.url, snapshotPath), original);

  const endpoints = [node, rust.url];
  const events = await Promise.all(endpoints.map((base) => openSse(base + "/api/events?frames=thread")));
  t.after(() => events.forEach((stream) => stream.close()));
  await Promise.all(events.map((stream) => stream.until((frame) => frame.kind === "hello")));
  const restartRust = async (turn) => {
    events[1].close();
    await waitForExit(rust.child, { signal: "SIGTERM" });
    rust = await launchRust(turn);
    endpoints[1] = rust.url;
    events[1] = await openSse(rust.url + "/api/events?frames=thread");
    await events[1].until((frame) => frame.kind === "hello");
  };
  const run = async (index, turn, link, auto) => {
    const base = endpoints[index];
    assert.equal((await call(base, botPath + "/messages", "POST", {
      threadId: seed.active, text: "Continue link fixture", sendId: randomUUID(),
    })).status, 202);
    const lastReply = [replies[turn]].flat().at(-1);
    let bot;
    const task = await waitFor(async () => {
      bot = await view(base);
      return !active(bot).busy && bot.messages.some((message) => message.text === lastReply
        && message.turnSucceeded === true) && active(bot);
    }, 5_000).catch((error) => {
      throw new Error(`Backend ${index} turn ${turn}: ${JSON.stringify(bot?.messages.slice(-4).map(({ kind, text, turnSucceeded }) => ({ kind, text, turnSucceeded })))}`, { cause: error });
    });
    assert.equal(task.link, link);
    assert.equal(task.linkAuto, auto);
  };
  for (const [turn, suggestion] of links.entries()) {
    if (turn > 0) await restartRust(turn);
    await Promise.all(endpoints.map((_, i) => run(i, turn, suggestion, true)));
    if (production) {
      const frames = await Promise.all(events.map((stream) => stream.until(
        (frame) => frame.kind === "bot" && active(frame.bot)?.link === suggestion,
      )));
      for (const frame of frames) assert.equal(active(frame.bot).linkAuto, true);
      for (const directory of [reference.info.dataDir, root]) {
        const saved = await savedTask(directory);
        assert.equal(saved.link, suggestion);
        assert.equal(saved.linkAuto, true);
      }
      for (const base of endpoints) {
        const renamed = await call(base, taskPath(seed.active), "PATCH", { title: `Linked turn ${turn + 1}` });
        assert.equal(renamed.status, 200);
        assert.equal(renamed.body.task.link, suggestion);
        assert.equal(renamed.body.task.linkAuto, true);
      }
    }
  }
  const manual = "https://xn--bcher-kva.example/caf%C3%A9";
  for (const base of endpoints) {
    const response = await patch(base, "  HTTPS://BÜCHER.example:443/a/../café  ");
    assert.equal(response.status, 200);
    assert.equal(response.body.task.link, manual);
    assert.equal(response.body.task.linkAuto, undefined);
  }
  const [nodeEvent, rustEvent] = await Promise.all(events.map((stream) => stream.until(
    (frame) => frame.kind === "bot" && active(frame.bot)?.link === manual,
  )));
  assert.equal(nodeEvent.tasksPartial, true);
  assert.equal(rustEvent.tasksPartial, true);
  assert.equal(active(rustEvent.bot).linkAuto, active(nodeEvent.bot).linkAuto);
  await restartRust(2);
  await Promise.all(endpoints.map((_, i) => run(i, 2, manual, undefined)));

  for (const base of endpoints) {
    const removed = await patch(base, null);
    assert.equal(removed.status, 200);
    assert.equal(removed.body.task.link, undefined);
    assert.equal(removed.body.task.linkAuto, false);
  }
  await restartRust(3);
  await Promise.all(endpoints.map((_, i) => run(i, 3, undefined, false)));
  events.forEach((stream) => stream.close());
  for (const base of endpoints) {
    const inactive = await patch(base, "http://example.test", seed.firstTask);
    assert.equal(inactive.body.task.link, "http://example.test/");
    assert.equal(active(inactive.body.bot).link, undefined);
  }

  await waitForExit(rust.child, { signal: "SIGTERM" });
  rust = production ? await launchRust(3) : await rustFixture(t, root, owner);
  assert.equal(active(await view(rust.url)).linkAuto, false);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = (await nodeFixture(t, root, owner)).info.url;
  assert.equal(active(await view(reopened)).linkAuto, false);
  assert.equal((await view(reopened)).tasks.find((task) => task.threadId === seed.firstTask).link, "http://example.test/");
}

test("conversation links follow successful replies until the person sets or clears one", {
  skip: process.platform === "win32", timeout: 55_000,
}, (t) => linkParity(t, 3, binary));

const productionLink = process.env.OMB_RUST_LINK_BIN;
for (const format of [2, 3]) {
  test(`default conversation links follow successful replies through restart on format ${format}`, {
    skip: process.platform === "win32" || !productionLink, timeout: 90_000,
  }, (t) => linkParity(t, format, productionLink));
}

test("conversation snoozes expire in cached snapshots and wake on unread activity", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-thread-snooze-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-switched", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const node = (await nodeFixture(t, root, owner)).info.url;
  rust = await rustFixture(t, root, owner);
  const botPath = `/api/bots/${seed.bot}`;
  const taskPath = (id) => `${botPath}/tasks/${id}`;
  const patch = (base, path, body) => request(base, path, {
    method: "PATCH", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const task = (bot, id = seed.active) => bot.tasks.find(({ threadId }) => threadId === id);
  for (const invalid of [-1, false, "later", {}]) {
    const expected = await patch(node, taskPath(seed.active), { snoozedUntil: invalid });
    assert.equal(expected.status, 400);
    assert.deepEqual(await patch(rust.url, taskPath(seed.active), { snoozedUntil: invalid }), expected);
  }

  const compare = async (id, value) => {
    const body = { snoozedUntil: value };
    const expected = await patch(node, taskPath(id), body);
    assert.equal(expected.status, 200);
    assert.deepEqual(await patch(rust.url, taskPath(id), body), expected);
    return expected.body;
  };
  assert.equal((await compare(seed.active, 1)).task.snoozedUntil, undefined);
  assert.equal((await compare(seed.firstTask, 0)).task.snoozedUntil, 0);
  const streams = await Promise.all([node, rust.url].map((base) => openSse(base + "/api/events?frames=thread")));
  t.after(() => streams.forEach((stream) => stream.close()));
  await Promise.all(streams.map((stream) => stream.until((frame) => frame.kind === "hello")));
  const until = Date.now() + 2_000;
  assert.equal((await compare(seed.active, until)).task.snoozedUntil, until);
  const [oracle, actual] = await Promise.all(streams.map((stream) => stream.until(
    (frame) => frame.kind === "bot" && task(frame.bot)?.snoozedUntil === until,
  )));
  assert.deepEqual({ ...actual, seq: 0 }, { ...oracle, seq: 0 });
  streams.forEach((stream) => stream.close());

  const before = await request(rust.url, snapshotPath);
  assert.equal(task(before.body.bots[0]).snoozedUntil, until);
  const expired = await waitFor(async () => {
    const snapshot = await request(rust.url, snapshotPath);
    return task(snapshot.body.bots[0]).snoozedUntil === undefined && snapshot;
  }, 5_000);
  assert.equal(expired.body.cursor, before.body.cursor);
  assert.equal(task(expired.body.bots[0], seed.firstTask).snoozedUntil, 0);
  const nodeExpired = await request(node, snapshotPath);
  assert.deepEqual(expired.body.bots[0], nodeExpired.body.bots[0]);
  const singleBot = await request(rust.url, botPath + "?messages=10");
  assert.equal(singleBot.status, 200);
  assert.equal(task(singleBot.body.bot).snoozedUntil, undefined);
  const db = new DatabaseSync(join(root, "registry.db"), { readOnly: true });
  try {
    assert.equal(db.prepare("SELECT json_extract(record, '$.snoozedUntil') AS until FROM threads WHERE thread_id = ?")
      .get(seed.active).until, until);
  } finally {
    db.close();
  }

  const mark = async (unread) => {
    const expected = await patch(node, botPath, { unread });
    assert.equal(expected.status, 200);
    assert.deepEqual(await patch(rust.url, botPath, { unread }), expected);
    return task(expected.body.bot);
  };
  const later = Date.now() + 60_000;
  await compare(seed.active, later);
  assert.equal((await mark(true)).snoozedUntil, later);
  assert.equal((await compare(seed.active, 0)).task.snoozedUntil, 0);
  assert.equal((await mark(false)).snoozedUntil, 0);
  assert.equal((await mark(true)).snoozedUntil, undefined);
  assert.equal((await compare(seed.active, null)).task.snoozedUntil, undefined);

  await waitForExit(rust.child, { signal: "SIGTERM" });
  rust = await rustFixture(t, root, owner);
  assert.equal(task((await request(rust.url, snapshotPath)).body.bots[0], seed.firstTask).snoozedUntil, 0);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = (await nodeFixture(t, root, owner)).info.url;
  assert.deepEqual((await request(reopened, snapshotPath)).body.bots[0], (await request(node, snapshotPath)).body.bots[0]);
  assert.equal(task((await patch(reopened, taskPath(seed.firstTask), { snoozedUntil: null })).body.bot, seed.firstTask).snoozedUntil, undefined);
});

for (const format of [2, 3]) {
  test(`default snooze expiration and clearing matches Node through restart on format ${format}`, {
    skip: process.platform === "win32" || !productionArchive, timeout: 45_000,
  }, async (t) => {
    const root = await mkdtemp(join(tmpdir(), "omb-default-snooze-"));
    let rust;
    t.after(async () => {
      await waitForExit(rust?.child, { signal: "SIGTERM" });
      await removeTempDir(root);
    });
    const seed = await store(root, format === 2 ? "seed-switched-inline" : "seed-switched", randomUUID());
    await writeFile(join(root, "environment-id"), randomUUID());
    const owner = randomBytes(32).toString("base64url");
    const reference = await nodeFixture(t, root, owner);
    const node = reference.info.url;
    const launchRust = () => rustFixture(t, root, owner, {
      OMB_CLAUDE_DISPATCH: format === 2 ? "1" : "0", HOME: root, PATH: "/usr/bin:/bin",
    }, undefined, productionArchive);
    rust = await launchRust();
    const streams = await Promise.all([node, rust.url].map((base) => openSse(base + "/api/events?frames=thread")));
    t.after(() => streams.forEach((stream) => stream.close()));
    await Promise.all(streams.map((stream) => stream.until((frame) => frame.kind === "hello")));
    const patch = (base, id, text) => request(base, `/api/bots/${seed.bot}/tasks/${id}`, {
      method: "PATCH", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
      body: text,
    });
    const compare = async (id, text, status = 200) => {
      const expected = await patch(node, id, text);
      assert.equal(expected.status, status);
      assert.deepEqual(await patch(rust.url, id, text), expected);
      return expected.body;
    };
    const saved = async (dir, id) => {
      if (format === 2) {
        const roster = JSON.parse(await readFile(join(dir, "bots.json"), "utf8"));
        return roster.find((bot) => bot.id === seed.bot).tasks.find((task) => task.threadId === id).snoozedUntil;
      }
      const db = new DatabaseSync(join(dir, "registry.db"), { readOnly: true });
      try {
        return JSON.parse(db.prepare("SELECT record FROM threads WHERE thread_id = ?").get(id).record).snoozedUntil;
      } finally { db.close(); }
    };
    for (const invalid of [-1, false, "later", {}]) {
      await compare(seed.active, JSON.stringify({ snoozedUntil: invalid }), 400);
    }
    assert.equal((await compare(seed.firstTask, '{"snoozedUntil":-0}')).task.snoozedUntil, 0);
    assert.equal(await saved(root, seed.firstTask), 0);
    const until = Date.now() + 2_000;
    assert.equal((await compare(seed.active, JSON.stringify({ snoozedUntil: until }))).task.snoozedUntil, until);
    const [oracle, actual] = await Promise.all(streams.map((stream) => stream.until(
      (frame) => frame.kind === "bot" && frame.bot.tasks.some((task) => task.threadId === seed.active && task.snoozedUntil === until),
    )));
    assert.deepEqual({ ...actual, seq: 0 }, { ...oracle, seq: 0 });
    streams.forEach((stream) => stream.close());
    const active = (snapshot) => snapshot.body.bots[0].tasks.find((task) => task.threadId === seed.active);
    const before = await request(rust.url, snapshotPath);
    assert.equal(active(before).snoozedUntil, until);
    const expired = await waitFor(async () => {
      const snapshot = await request(rust.url, snapshotPath);
      return active(snapshot).snoozedUntil === undefined && snapshot;
    });
    assert.equal(expired.body.cursor, before.body.cursor);
    assert.deepEqual(expired.body.bots[0], (await request(node, snapshotPath)).body.bots[0]);
    assert.equal(await saved(root, seed.active), until);
    assert.equal(await saved(reference.info.dataDir, seed.active), until);
    assert.equal((await compare(seed.active, '{"snoozedUntil":null}')).task.snoozedUntil, undefined);
    assert.equal(await saved(root, seed.active), undefined);
    await waitForExit(rust.child, { signal: "SIGTERM" });
    rust = await launchRust();
    const expected = (await request(node, snapshotPath)).body.bots[0];
    assert.deepEqual((await request(rust.url, snapshotPath)).body.bots[0], expected);
    await waitForExit(rust.child, { signal: "SIGTERM" });
    const reopened = (await nodeFixture(t, root, owner)).info.url;
    assert.deepEqual((await request(reopened, snapshotPath)).body.bots[0], expected);
  });
}

for (const format of [2, 3]) {
  test(`default snooze wakes on a successful reply and stays awake after renaming on format ${format}`, {
    skip: process.platform === "win32" || !productionArchive, timeout: 45_000,
  }, async (t) => {
    const root = await mkdtemp(join(tmpdir(), "omb-snooze-wake-"));
    let rust;
    t.after(async () => {
      await waitForExit(rust?.child, { signal: "SIGTERM" });
      await removeTempDir(root);
    });
    const seed = await store(root, format === 2 ? "seed-switched-inline" : "seed-switched", randomUUID());
    await writeFile(join(root, "environment-id"), randomUUID());
    const owner = randomBytes(32).toString("base64url");
    const release = [join(root, "release-node"), join(root, "release-rust")];
    const reference = await nodeFixture(t, root, owner, {
      FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: release[0], FAKE_CLAUDE_TOOL_CALLS: "[]",
    });
    const cli = join(root, "claude");
    const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
    await writeFile(cli, `#!/bin/sh\nexport FAKE_CLAUDE_TOOL_CALLS='[]'\nexport FAKE_CLAUDE_MODE=hang\nexport FAKE_CLAUDE_RELEASE=${quote(release[1])}\nexec ${quote(process.execPath)} ${quote(upstreamPath("server/testing/fake-claude-cli.ts"))} "$@"\n`, { mode: 0o700 });
    await writeFile(join(root, "config.json"), JSON.stringify({ instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } } }));
    const launchRust = () => rustFixture(t, root, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: "/usr/bin:/bin" }, undefined, productionArchive);
    rust = await launchRust();
    const botPath = `/api/bots/${seed.bot}`;
    const taskPath = `${botPath}/tasks/${seed.active}`;
    const active = (bot) => bot.tasks.find(({ threadId }) => threadId === seed.active);
    const view = async (base) => active((await request(base, snapshotPath)).body.bots[0]);
    const call = (base, path, method, body) => request(base, path, {
      method, headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" }, body: JSON.stringify(body),
    });
    const endpoints = [reference.info.url, rust.url];
    const streams = await Promise.all(endpoints.map((base) => openSse(base + "/api/events?frames=thread")));
    t.after(() => streams.forEach((stream) => stream.close()));
    await Promise.all(streams.map((stream) => stream.until((frame) => frame.kind === "hello")));
    const awake = (task) => ({ unread: task.unread, snoozedUntil: task.snoozedUntil });
    for (const [index, base] of endpoints.entries()) {
      const sent = await call(base, `${botPath}/messages`, "POST", { threadId: seed.active, text: "Wake for the reply", sendId: randomUUID() });
      assert.equal(sent.status, 202);
      await streams[index].until((frame) => frame.kind === "runtime" && frame.event.type === "turn.started");
      const snoozed = await call(base, taskPath, "PATCH", { snoozedUntil: 0 });
      assert.equal(snoozed.status, 200);
      assert.equal(snoozed.body.task.snoozedUntil, 0);
      await writeFile(release[index], "release");
      await streams[index].until((frame) => frame.kind === "runtime" && frame.event.type === "turn.completed" && frame.event.ok);
      const expected = { unread: true, snoozedUntil: undefined };
      const snapshot = await waitFor(async () => {
        const task = await view(base);
        return task.unread === true && task;
      }, 3_000);
      assert.deepEqual(awake(snapshot), expected);
      const renamed = await call(base, taskPath, "PATCH", { title: "Already awake" });
      assert.equal(renamed.status, 200);
      assert.deepEqual(awake(renamed.body.task), expected);
      assert.deepEqual(awake(await view(base)), expected);
    }
    const expected = awake(await view(reference.info.url));
    await waitForExit(rust.child, { signal: "SIGTERM" });
    rust = await launchRust();
    assert.deepEqual(awake(await view(rust.url)), expected);
    await waitForExit(rust.child, { signal: "SIGTERM" });
    const reopened = (await nodeFixture(t, root, owner)).info.url;
    assert.deepEqual(awake(await view(reopened)), expected);
  });
}

test("desktop chooses and clears main without switching the active conversation", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-main-choice-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-archived", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const node = (await nodeFixture(t, root, owner)).info.url;
  rust = await rustFixture(t, root, owner);
  const patch = (base, mainThreadChoice, token = owner) => request(base, `/api/bots/${seed.bot}`, {
    method: "PATCH", headers: { origin: base, [tokenHeader]: token, "content-type": "application/json" },
    body: JSON.stringify({ mainThreadChoice }),
  });
  const before = await request(rust.url, snapshotPath);
  assert.equal(before.body.bots[0].mainThreadId, seed.active);
  assert.equal(before.body.bots[0].mainThreadId, (await request(node, snapshotPath)).body.bots[0].mainThreadId);

  for (const invalid of [seed.archived, randomUUID(), 7, ""]) {
    const expected = await patch(node, invalid);
    assert.equal(expected.status, 400);
    assert.deepEqual(await patch(rust.url, invalid), expected);
  }
  assert.equal((await patch(rust.url, seed.active, "wrong")).status, 403);
  const botFile = join(root, "bots.json");
  const original = await readFile(botFile, "utf8");
  const db = new DatabaseSync(join(root, "registry.db"));
  try {
    db.exec(`CREATE TRIGGER reject_main BEFORE INSERT ON registry_meta WHEN NEW.key = 'undo'
      BEGIN SELECT RAISE(ABORT, 'fixture rejected main choice journal'); END;`);
    assert.equal((await patch(rust.url, seed.active)).status, 500);
    assert.equal(await readFile(botFile, "utf8"), original);
  } finally {
    db.exec("DROP TRIGGER reject_main");
    db.close();
  }
  assert.deepEqual(await request(rust.url, snapshotPath), before);

  const stream = await Promise.all([node, rust.url].map((base) => openSse(base + "/api/events?frames=thread")));
  t.after(() => stream.forEach((client) => client.close()));
  await Promise.all(stream.map((client) => client.until((frame) => frame.kind === "hello")));
  for (const choice of [seed.active, seed.firstTask, null]) {
    const expected = await patch(node, choice);
    assert.equal(expected.status, 200);
    assert.equal(expected.body.bot.threadId, seed.active);
    assert.deepEqual(await patch(rust.url, choice), expected);
    const [stored] = JSON.parse(await readFile(botFile, "utf8"));
    assert.equal(stored.mainThreadChoice, choice ?? undefined);
    assert.equal(stored.mainThreadKept, undefined);
    const [oracle, actual] = await Promise.all(stream.map((client) => client.until(
      (frame) => frame.kind === "bot" && frame.bot.mainThreadId === expected.body.bot.mainThreadId,
    )));
    assert.deepEqual({ ...actual, seq: 0 }, { ...oracle, seq: 0 });
  }
  stream.forEach((client) => client.close());

  assert.deepEqual(await patch(rust.url, seed.active), await patch(node, seed.active));
  const archiveSelected = (base, archivedAt) => request(base, `/api/bots/${seed.bot}/tasks/${seed.active}`, {
    method: "PATCH", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify({ archivedAt }),
  });
  for (const archivedAt of [10, null]) {
    const expected = await archiveSelected(node, archivedAt);
    assert.equal(expected.status, 200);
    assert.equal(expected.body.bot.mainThreadId, seed.firstTask);
    assert.deepEqual(await archiveSelected(rust.url, archivedAt), expected);
    const [stored] = JSON.parse(await readFile(botFile, "utf8"));
    assert.equal(stored.mainThreadChoice, seed.active);
    assert.deepEqual(stored.mainThreadKept, { id: seed.firstTask, under: seed.active });
  }
  assert.deepEqual(await patch(rust.url, seed.firstTask), await patch(node, seed.firstTask));
  await waitForExit(rust.child, { signal: "SIGTERM" });
  rust = await rustFixture(t, root, owner);
  assert.equal((await request(rust.url, snapshotPath)).body.bots[0].mainThreadId, seed.firstTask);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = await nodeFixture(t, root, owner);
  assert.deepEqual((await request(reopened.info.url, snapshotPath)).body.bots[0], (await request(node, snapshotPath)).body.bots[0]);
  assert.deepEqual(await patch(reopened.info.url, null), await patch(node, null));
});

test("desktop switches a saved conversation and Node reopens the Rust selection", {
  skip: process.platform === "win32", timeout: 35_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-switch-thread-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-switched", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const companion = randomBytes(32).toString("base64url");
  const notifications = new DatabaseSync(join(root, "messages.db"));
  try {
    const add = notifications.prepare(`INSERT INTO notification_log
      (id, at, kind, bot_id, bot_name, thread_id, title, body, avatar_url, read)
      VALUES (?, ?, 'done', ?, 'Fixture Starter', ?, 'Finished', 'Reply ready', ?, ?)`);
    add.run("earlier", 100, seed.bot, seed.firstTask, null, 0);
    add.run("later", 100, seed.bot, seed.firstTask, "/avatar.png", 0);
    add.run("already-read", 200, seed.bot, seed.firstTask, null, 1);
    add.run("different-thread", 300, seed.bot, seed.active, null, 0);
  } finally {
    notifications.close();
  }
  const node = (await nodeFixture(t, root, owner)).info.url;
  const privateDb = new DatabaseSync(join(root, "messages.db"));
  try {
    privateDb.prepare(`INSERT INTO notification_log
      (id, at, kind, bot_id, bot_name, thread_id, title, body, for_person)
      VALUES ('hosted-private', 400, 'mention', ?, 'Fixture Starter', ?, 'Private', 'For a different person', 'person-key')`)
      .run(seed.bot, seed.firstTask);
  } finally {
    privateDb.close();
  }
  rust = await rustFixture(t, root, owner, {}, companion);
  const feed = (base) => request(base, "/api/notifications");
  const before = await feed(node);
  assert.equal(before.status, 200);
  assert.deepEqual(before.body.notifications.map(({ id }) => id), ["different-thread", "already-read", "later", "earlier"]);
  const rustFeed = await fetch(rust.url + "/api/notifications");
  assert.equal(rustFeed.status, 200);
  assert.deepEqual(await rustFeed.json(), before.body);
  const phoneHeaders = {
    "x-openmausbot-companion": "1", "x-openmausbot-companion-device": "fixture",
    "x-openmausbot-companion-auth": companion,
  };
  assert.equal((await fetch(rust.url + "/api/notifications", { headers: phoneHeaders })).status, 404);
  const baseline = await request(rust.url, snapshotPath);
  const main = baseline.body.bots[0].mainThreadId;
  assert.notEqual(main, seed.active);
  const go = (base, id, query) => request(base, `/api/bots/${seed.bot}/tasks/${id}${query}`, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner },
  });
  const [nodeEvents, rustEvents] = await Promise.all([node, rust.url].map((base) => openSse(base + "/api/events?frames=thread")));
  const phoneEvents = await openSse(rust.url + "/api/events?frames=thread", phoneHeaders);
  t.after(() => { nodeEvents.close(); rustEvents.close(); phoneEvents.close(); });
  await Promise.all([nodeEvents, rustEvents, phoneEvents].map((events) => events.until((frame) => frame.kind === "hello")));
  const denied = await fetch(`${rust.url}/api/bots/${seed.bot}/tasks/${main}`, { method: "POST", headers: { origin: rust.url } });
  assert.equal(denied.status, 403);
  for (const [id, query] of [[main, "?messages=-1"], ["missing", "?messages=0"]]) {
    const expected = await go(node, id, query);
    assert.deepEqual(await go(rust.url, id, query), expected);
  }
  const db = new DatabaseSync(join(root, "registry.db"));
  try {
    db.exec("CREATE TRIGGER reject_switch BEFORE UPDATE ON registry_meta WHEN NEW.key = 'generation' BEGIN SELECT RAISE(ABORT, 'fixture rejected selection'); END;");
    assert.equal((await go(rust.url, seed.firstTask, "?messages=80")).status, 500);
  } finally {
    db.exec("DROP TRIGGER reject_switch");
    db.close();
  }
  assert.deepEqual(await request(rust.url, snapshotPath), baseline);
  assert.deepEqual(await feed(rust.url), before);
  for (const base of [node, rust.url]) {
    assert.equal((await go(base, seed.firstTask, "?messages=0&seen=0")).status, 200);
    assert.deepEqual(await feed(base), before);
  }
  for (const [id, query] of [[main, "?messages=80&seen=0"], [seed.firstTask, "?messages=0"], [seed.active, "?messages=0&seen=0"], [main, ""], [main, "?messages=0x0"]]) {
    const expected = await go(node, id, query);
    assert.equal(expected.status, 200);
    assert.deepEqual(await go(rust.url, id, query), expected);
    if (id === seed.firstTask) {
      const [storedBot] = JSON.parse(await readFile(join(root, "bots.json"), "utf8"));
      assert.equal(storedBot.resumeCursors.claude, "fixture-private-provider-cursor");
      assert.equal(expected.body.bot.resumeCursors, undefined);
    }
  }
  const changed = (frame) => frame.kind === "bot" && frame.bot?.threadId === main;
  assert.deepEqual((await rustEvents.until(changed)).bot, (await nodeEvents.until(changed)).bot);
  const notificationRead = (frame) => frame.kind === "notifications.read";
  for (const events of [nodeEvents, rustEvents]) {
    const frame = await events.until(notificationRead);
    assert.equal(frame.threadId, seed.firstTask);
    assert.deepEqual(frame.ids, ["later", "earlier"]);
  }
  for (const [base, events] of [[node, nodeEvents], [rust.url, rustEvents]]) {
    const old = events.frames.length;
    assert.equal((await go(base, seed.firstTask, "?messages=0")).status, 200);
    assert.equal((await go(base, main, "?messages=0&seen=0")).status, 200);
    await events.until((frame) => changed(frame) && events.frames.indexOf(frame) >= old);
    assert.equal(events.frames.filter(notificationRead).length, 1);
  }
  await phoneEvents.until((frame) => frame.kind === "bot" && frame.bot?.threadId === seed.active);
  assert.deepEqual(phoneEvents.frames.filter(notificationRead), []);
  const after = await feed(node);
  assert.deepEqual(await feed(rust.url), after);
  assert.deepEqual(after.body.notifications.map(({ id, read }) => [id, read]), [
    ["different-thread", false], ["already-read", true], ["later", true], ["earlier", true],
  ]);
  rustEvents.close();
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const storedNotifications = new DatabaseSync(join(root, "messages.db"));
  try {
    assert.equal(storedNotifications.prepare("SELECT read FROM notification_log WHERE id = 'hosted-private'").get().read, 0);
    storedNotifications.exec("DELETE FROM notification_log WHERE id = 'hosted-private'");
  } finally {
    storedNotifications.close();
  }
  const rollback = await nodeFixture(t, root, owner);
  assert.deepEqual(await feed(rollback.info.url), after);
  const reopened = await store(root, "inspect-chat");
  assert.equal(reopened.active, main);
  assert.ok(reopened.messages.some((row) => row.text === "Persisted reply"));
});

test("desktop presence activation matches Node through either Companion and leaves state untouched", {
  skip: process.platform === "win32", timeout: 60_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-presence-active-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-history", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  await writeFile(join(root, "brief.json"), JSON.stringify({
    version: 1, important: [], dismissed: [], preps: [], lastActiveAt: Date.now() - 4 * 3_600_000,
  }));
  const node = await nodeFixture(t, root, owner, { OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken });
  const nodePhone = await pairReferencePhone(t, node.info.url, companionToken);
  const fleet = join(root, "companion");
  const script = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
  const { stdout } = await run(process.execPath, [script, "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: fleet }, timeout: 10_000,
  });
  const { key, token, otherToken } = JSON.parse(stdout);
  rust = await rustFixture(t, root, owner, {
    OMB_CONTRACT_COMPANION_DIR: fleet, OMB_CONTRACT_ENGINE_NODE: process.execPath,
    OMB_CONTRACT_ENGINE_REPLY: "Presence reply",
  }, companionToken);
  const transitional = await pairReferencePhone(t, rust.url, companionToken);
  const remoteStatic = Buffer.from(key, "base64url");
  const direct = { token, connect: (bearer) => dial({
    url: rust.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
    remoteStatic, psk: psk(credentialHash(bearer), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
  }) };
  const post = (base, body, headers = {}) => {
    const merged = { origin: base, [tokenHeader]: owner, "content-type": "application/json", ...headers };
    for (const key of Object.keys(merged)) if (merged[key] === undefined) delete merged[key];
    return request(base, "/api/presence/active", { method: "POST", headers: merged, body });
  };
  const compare = async (label, body, headers) => {
    const expected = await post(node.info.url, body, headers);
    const actual = await post(rust.url, body, headers);
    assert.equal(actual.status, expected.status, label);
    assert.deepEqual(actual.body, expected.body, label);
    return expected.body;
  };
  const snapshot = (base) => request(base, snapshotPath);
  const strip = (body) => {
    const { cursor: _cursor, ...rest } = body;
    return rest;
  };
  const before = await snapshot(node.info.url);
  assert.equal(before.status, 200);
  assert.deepEqual(strip((await snapshot(rust.url)).body), strip(before.body));
  // Away for hours: the same pre-seeded timestamp answers a return on both backends, then settles again.
  const away = JSON.stringify({ source: "desktop" });
  assert.deepEqual(await compare("away return", away), { ok: true, returned: true });
  assert.deepEqual(await compare("settled return", away), { ok: true, returned: false });
  const pad = "x".repeat(4096 - Buffer.byteLength('{"source":"desktop","pad":""}'));
  const bodies = [
    ["phone source", JSON.stringify({ source: "phone" })],
    ["open thread typing", JSON.stringify({ source: "desktop", threadId: seed.active, typing: true })],
    ["typing string stays false", JSON.stringify({ threadId: seed.active, typing: "yes" })],
    ["ill-formed thread", JSON.stringify({ threadId: "../etc" })],
    ["unknown thread", JSON.stringify({ threadId: "missing-thread-1" })],
    ["language and zone", JSON.stringify({ language: "de-DE", timeZone: "Asia/Kolkata" })],
    ["unreadable zone and language", JSON.stringify({ timeZone: "Not/A Zone; drop", language: "<script>" })],
    ["empty object", JSON.stringify({})],
    ["empty body", ""],
    ["array body", "[1]"],
    ["broken json", "{oops"],
    ["oversize body", JSON.stringify({ pad: "x".repeat(5000) })],
    ["4096 byte body", `{"source":"desktop","pad":"${pad}"}`],
    ["4097 byte body", `{"source":"desktop","pad":"${pad}x"}`],
  ];
  for (const [label, body] of bodies) {
    await compare(label, body);
  }
  assert.equal(Buffer.byteLength(`{"source":"desktop","pad":"${pad}"}`), 4096);
  await compare("no content type", JSON.stringify({ source: "desktop" }), { "content-type": undefined });
  const guest = { origin: undefined, [tokenHeader]: undefined, "content-type": "application/json" };
  assert.deepEqual(await compare("guest refused", JSON.stringify({ source: "desktop" }), guest), await compare("guest refused again", JSON.stringify({ source: "desktop" }), guest));
  await compare("wrong owner token", JSON.stringify({ source: "desktop" }), { [tokenHeader]: "wrong" });
  await compare("cross origin", JSON.stringify({ source: "desktop" }), { origin: "https://other.invalid" });
  await compare("missing origin", JSON.stringify({ source: "desktop" }), { origin: undefined });
  for (const method of ["GET", "PUT"]) {
    const expected = await request(node.info.url, "/api/presence/active", { method, headers: { origin: node.info.url, [tokenHeader]: owner } });
    const actual = await request(rust.url, "/api/presence/active", { method, headers: { origin: rust.url, [tokenHeader]: owner } });
    assert.equal(actual.status, expected.status, method);
    assert.deepEqual(actual.body, expected.body, method);
  }
  const ping = async (phone, payload, probe = false) => {
    const session = await phone.connect(phone.token);
    try {
      const send = (body, auth) => http(session, "POST", "/api/presence/active", {
        token: auth === undefined ? phone.token : auth, headers: { "content-type": "application/json" }, body,
      });
      if (probe) {
        assert.equal((await send(payload, otherToken)).status, 401);
        assert.equal((await send(payload, "")).status, 401);
      }
      const response = await send(payload);
      return { status: response.status, body: json(response) };
    } finally {
      session.shutdown();
    }
  };
  const phoneBodies = [
    JSON.stringify({ source: "phone", threadId: seed.active, typing: true }),
    JSON.stringify({ source: "desktop", language: "pt-BR" }),
    JSON.stringify({ threadId: "../etc" }),
    "{oops",
  ];
  for (const [index, payload] of phoneBodies.entries()) {
    const oracle = await ping(nodePhone, payload, index === 0);
    assert.deepEqual(await ping(transitional, payload, index === 0), oracle, `transitional ${payload}`);
    assert.deepEqual(await ping(direct, payload, index === 0), oracle, `direct ${payload}`);
  }
  const after = await snapshot(node.info.url);
  assert.deepEqual(strip((await snapshot(rust.url)).body), strip(after.body));
  assert.deepEqual(strip(after.body), strip(before.body));
  const brief = JSON.parse(await readFile(join(root, "brief.json"), "utf8"));
  assert.equal(brief.version, 1);
  assert.equal(brief.language, "pt-br");
  assert.equal(brief.timeZone, "Asia/Kolkata");
  assert.ok(typeof brief.lastActiveAt === "number" && brief.lastActiveAt > Date.now() - 3_600_000);
  const people = JSON.parse(await readFile(join(root, "person-languages.json"), "utf8"));
  assert.equal(people.version, 1);
  assert.deepEqual(Object.keys(people.people), ["this-computer"]);
  assert.equal(people.people["this-computer"].language, "pt-br");
  assert.ok(typeof people.people["this-computer"].at === "number");
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const rollback = await nodeFixture(t, root, owner);
  assert.deepEqual(strip((await snapshot(rollback.info.url)).body), strip(after.body));
  assert.deepEqual((await post(rollback.info.url, away)).body, { ok: true, returned: false });
});

test("desktop notification actions match Node and leave imported private notifications untouched", {
  skip: process.platform === "win32", timeout: 35_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-notifications-panel-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-switched", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const companion = randomBytes(32).toString("base64url");
  const notifications = new DatabaseSync(join(root, "messages.db"));
  try {
    const add = notifications.prepare(`INSERT INTO notification_log
      (id, at, kind, bot_id, bot_name, thread_id, title, body, avatar_url, read)
      VALUES (?, ?, 'done', ?, 'Fixture Starter', ?, 'Finished', 'Reply ready', ?, ?)`);
    add.run("older-different", 99, seed.bot, seed.active, null, 0);
    add.run("earlier", 100, seed.bot, seed.firstTask, null, 0);
    add.run("already-read", 200, seed.bot, seed.firstTask, null, 1);
    add.run("different-thread", 300, seed.bot, seed.active, null, 0);
  } finally {
    notifications.close();
  }
  const node = (await nodeFixture(t, root, owner)).info.url;
  const privateDb = new DatabaseSync(join(root, "messages.db"));
  try {
    privateDb.prepare(`INSERT INTO notification_log
      (id, at, kind, bot_id, bot_name, thread_id, title, body, for_person)
      VALUES ('hosted-private', 400, 'mention', ?, 'Fixture Starter', ?, 'Private', 'For a different person', 'person-key')`)
      .run(seed.bot, seed.firstTask);
  } finally {
    privateDb.close();
  }
  rust = await rustFixture(t, root, owner, {}, companion);
  const feed = (base) => request(base, "/api/notifications");
  const before = await feed(node);
  assert.equal(before.status, 200);
  assert.deepEqual(await feed(rust.url), before);
  const phoneHeaders = {
    "x-openmausbot-companion": "1", "x-openmausbot-companion-device": "fixture",
    "x-openmausbot-companion-auth": companion,
  };
  const notificationPost = (base, path) => fetch(base + "/api/notifications/" + path, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner },
  });
  const apply = async (path, status) => {
    const oracle = await notificationPost(node, path);
    const result = await notificationPost(rust.url, path);
    assert.equal(oracle.status, status, path);
    assert.equal(result.status, status, path);
    assert.deepEqual(await result.json(), await oracle.json(), path);
    const state = await feed(node);
    assert.deepEqual(await feed(rust.url), state, path);
    return state.body.notifications;
  };
  const deny = (headers) => fetch(rust.url + "/api/notifications/clear", { method: "POST", headers });
  assert.equal((await deny({ origin: rust.url })).status, 403);
  assert.equal((await deny({ origin: "https://other.invalid", [tokenHeader]: owner })).status, 403);
  assert.equal((await deny(phoneHeaders)).status, 403);
  assert.deepEqual(await feed(rust.url), before);

  const faults = new DatabaseSync(join(root, "messages.db"));
  try {
    faults.exec(`CREATE TRIGGER reject_notification_clear BEFORE DELETE ON notification_log
      WHEN (SELECT count(*) FROM notification_log WHERE id IN ('earlier', 'older-different')) = 1
      BEGIN SELECT RAISE(FAIL, 'fixture rejected notification clear'); END;`);
    assert.equal((await notificationPost(rust.url, "clear?before=101")).status, 500);
    assert.deepEqual(await feed(rust.url), before);
  } finally {
    faults.exec("DROP TRIGGER reject_notification_clear");
    faults.close();
  }

  await apply("hosted-private/read", 404);
  await apply("missing/read", 404);
  const readOne = await apply("different-thread/read", 200);
  assert.equal(readOne.find((entry) => entry.id === "different-thread").read, true);
  assert.equal(readOne.find((entry) => entry.id === "older-different").read, false);
  assert.deepEqual(await apply("different-thread/read", 200), readOne);
  const readAll = await apply("read-all", 200);
  assert.ok(readAll.every((entry) => entry.read));
  assert.deepEqual(await apply("read-all", 200), readAll);
  for (const invalid of ["NaN", "Infinity", "oops"]) {
    assert.deepEqual(await apply(`clear?before=${invalid}`, 400), readAll);
  }
  assert.deepEqual((await apply("clear?before=1e2", 200)).map(({ id }) => id), [
    "different-thread", "already-read", "earlier",
  ]);
  assert.deepEqual((await apply("clear?before=0x65", 200)).map(({ id }) => id), ["different-thread", "already-read"]);
  assert.deepEqual(await apply("clear", 200), []);
  assert.deepEqual(await apply("clear", 200), []);
  const emptied = await feed(node);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const storedNotifications = new DatabaseSync(join(root, "messages.db"));
  try {
    assert.deepEqual(storedNotifications.prepare("SELECT id, read FROM notification_log").all().map(({ id, read }) => [id, read]), [
      ["hosted-private", 0],
    ]);
    storedNotifications.exec("DELETE FROM notification_log WHERE id = 'hosted-private'");
  } finally {
    storedNotifications.close();
  }
  const rollback = await nodeFixture(t, root, owner);
  assert.deepEqual(await feed(rollback.info.url), emptied);
});

test("bot read uses the active branch, preserves a held mark on seen, and survives Node switchback", {
  skip: process.platform === "win32", timeout: 35_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-thread-read-"));
  t.after(() => removeTempDir(root));
  const seed = await store(root, "seed-history", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const messages = new DatabaseSync(join(root, "messages.db"));
  let rootRequest;
  try {
    rootRequest = messages.prepare("SELECT id FROM messages WHERE thread_id = ? AND role = 'user'").get(seed.active).id;
    messages.prepare(`INSERT INTO notification_log (id, at, kind, bot_id, bot_name, thread_id, title, body)
      VALUES ('thread-notice', 100, 'done', ?, 'Fixture Starter', ?, 'Finished', 'Reply ready')`).run(seed.bot, seed.firstTask);
  } finally {
    messages.close();
  }
  const db = new DatabaseSync(join(root, "registry.db"));
  try {
    db.prepare(`UPDATE threads SET record = json_set(record, '$.unread', json('true'), '$.heldUnread', ?)
      WHERE owner_id = ? AND thread_id = ?`).run("seed-line-39", seed.bot, seed.firstTask);
    db.prepare(`UPDATE threads SET record = json_set(record, '$.unread', json('true'), '$.heldUnread', ?)
      WHERE owner_id = ? AND thread_id = ?`).run(rootRequest, seed.bot, seed.active);
  } finally {
    db.close();
  }
  const node = (await nodeFixture(t, root, owner)).info.url;
  const rust = await rustFixture(t, root, owner);
  const events = await Promise.all([node, rust.url].map((url) => openSse(url + "/api/events?frames=thread")));
  t.after(() => events.forEach((stream) => stream.close()));
  await Promise.all(events.map((stream) => stream.until((frame) => frame.kind === "hello")));
  const notices = (url) => request(url, "/api/notifications");
  const route = `/api/bots/${seed.bot}/read`;
  const mark = (url, data) => fetch(url + route, {
    method: "POST", headers: { origin: url, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify(data),
  });
  const compare = async (data, status) => {
    const [expected, actual] = await Promise.all([mark(node, data), mark(rust.url, data)]);
    assert.equal(expected.status, status, JSON.stringify(data));
    assert.equal(actual.status, status, JSON.stringify(data));
    const body = await actual.json();
    assert.deepEqual(body, await expected.json(), JSON.stringify(data));
    return body.bot;
  };
  await compare({ threadId: null }, 400);
  await compare({ threadId: "missing" }, 404);
  const task = (bot, id) => bot.tasks.find((entry) => entry.threadId === id);
  const held = await compare({ threadId: seed.firstTask, reason: "seen" }, 200);
  assert.equal(task(held, seed.firstTask).heldUnread, "seed-line-39");
  assert.equal(task(held, seed.firstTask).unread, true);
  assert.equal(held.threadId, seed.active);

  const faults = new DatabaseSync(join(root, "registry.db"));
  try {
    faults.exec(`CREATE TRIGGER reject_thread_read BEFORE UPDATE ON registry_meta
      WHEN NEW.key = 'generation' BEGIN SELECT RAISE(ABORT, 'fixture rejected read'); END;`);
    assert.equal((await mark(rust.url, { threadId: seed.firstTask })).status, 500);
  } finally {
    faults.exec("DROP TRIGGER reject_thread_read");
    faults.close();
  }
  assert.deepEqual(await compare({ threadId: seed.firstTask, reason: "seen" }, 200), held);

  for (const url of [node, rust.url]) {
    const { body } = await notices(url);
    assert.equal(body.notifications[0].read, false);
  }
  const marked = await compare({ threadId: seed.firstTask }, 200);
  assert.equal(task(marked, seed.firstTask).heldUnread, undefined);
  assert.equal(task(marked, seed.firstTask).unread, false);
  assert.equal(task(marked, seed.firstTask).lastReadMessageId, "seed-line-40");
  assert.equal(marked.unread, true);
  for (const stream of events) {
    const read = await stream.until((frame) => frame.kind === "notifications.read");
    assert.equal(read.threadId, seed.firstTask);
    assert.deepEqual(read.ids, ["thread-notice"]);
  }
  assert.deepEqual(await compare({ threadId: seed.firstTask }, 200), marked);
  const complete = await compare({ reason: "seen" }, 200);
  assert.equal(complete.unread, false);
  assert.equal(task(complete, seed.active).heldUnread, undefined);
  assert.ok(task(complete, seed.active).lastReadMessageId);
  assert.deepEqual(await compare(undefined, 200), complete);
  events.forEach((stream) => stream.close());
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const rollback = await nodeFixture(t, root, owner);
  const reopened = await request(rollback.info.url, `/api/bots/${seed.bot}?messages=0`);
  assert.deepEqual(reopened.body.bot.tasks, complete.tasks);
});

for (const format of [3, 2]) {
test(`choosing a conversation version on format ${format} persists its leaf and protects a busy thread`, {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-active-branch-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, format === 2 ? "seed-history-inline" : "seed-history", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const hang = (name) => ({
    FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: join(root, name), FAKE_CLAUDE_TOOL_CALLS: "[]",
  });
  const large = new DatabaseSync(join(root, "messages.db"));
  try {
    large.prepare(`WITH RECURSIVE lines(n) AS (VALUES(0) UNION ALL SELECT n + 1 FROM lines WHERE n < 50000)
      INSERT INTO messages(thread_id, id, at, role, kind, json)
      SELECT ?, 'long-' || n, min(n, 49999), 'bot', 'text',
        json_object('id', 'long-' || n, 'at', min(n, 49999), 'role', 'bot', 'kind', 'text',
          'parentId', CASE WHEN n > 0 THEN 'long-' || min(n - 1, 49998) END)
      FROM lines`).run(seed.firstTask);
  } finally {
    large.close();
  }
  const node = (await nodeFixture(t, root, owner, hang("node-release"))).info.url;
  const productionBranch = process.env.OMB_RUST_BRANCH_BIN;
  if (productionBranch) {
    const cli = join(root, "fake-claude");
    const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
    await writeFile(cli, `#!/bin/sh\nexport FAKE_CLAUDE_MODE=hang\nexport FAKE_CLAUDE_TOOL_CALLS='[]'\nexport FAKE_CLAUDE_LAUNCHES=${quote(join(root, "launches.jsonl"))}\nexec ${quote(process.execPath)} ${quote(upstreamPath("server/testing/fake-claude-cli.ts"))} "$@"\n`, { mode: 0o700 });
    await writeFile(join(root, "config.json"), JSON.stringify({
      instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
    }));
  }
  const startRust = (...args) => productionBranch
    ? rustFixture(...args.slice(0, 3), { ...args[3], OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH }, undefined, productionBranch)
    : rustFixture(...args);
  rust = await startRust(t, root, owner, {
    ...hang("rust-release"), OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "Fixture reply",
  });
  const bot = `/api/bots/${seed.bot}`;
  const post = (base, suffix, body, token = owner) => request(base, bot + suffix, {
    method: "POST", headers: { origin: base, [tokenHeader]: token, "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const branch = (base, messageId, threadId = seed.firstTask) =>
    post(base, "/active-branch", { threadId, messageId });
  const transcript = `/api/threads/${seed.firstTask}/messages?limit=20`;
  for (const [message, thread] of [["missing", seed.firstTask], ["alternate-screen", seed.active],
    ["alternate-screen", "wrong-thread"], ["alternate-screen", null]]) {
    assert.deepEqual(await branch(rust.url, message, thread), await branch(node, message, thread));
  }
  assert.equal((await post(rust.url, "/active-branch", { threadId: seed.firstTask, messageId: "alternate-step" }, "wrong")).status, 403);

  const registry = new DatabaseSync(join(root, format === 2 ? "messages.db" : "registry.db"));
  try {
    registry.exec(`CREATE TRIGGER reject_branch BEFORE UPDATE ${format === 2 ? "ON thread_state" : "OF record ON threads"}
      BEGIN SELECT RAISE(ABORT, 'fixture rejected rewind'); END;`);
    assert.equal((await branch(rust.url, "alternate-step")).status, 500);
    assert.equal((await request(rust.url, transcript)).body.activeLeafId, "seed-line-40");
  } finally {
    registry.exec("DROP TRIGGER reject_branch");
    registry.close();
  }

  for (const base of [node, rust.url]) {
    assert.equal((await post(base, `/tasks/${seed.firstTask}?messages=0&seen=0`, {})).status, 200);
  }
  const streams = await Promise.all([node, rust.url].map((base) => openSse(base + "/api/events?frames=thread")));
  t.after(() => streams.forEach((stream) => stream.close()));
  await Promise.all(streams.map((stream) => stream.until((frame) => frame.kind === "hello")));
  for (const [message, leaf] of [["long-0", "long-50000"], ["seed-line-26", "seed-line-224"], ["seed-line-25", "alternate-screen"]]) {
    const expected = { status: 200, body: { activeLeafId: leaf } };
    for (const [index, base] of [node, rust.url].entries()) {
      assert.deepEqual(await branch(base, message), expected);
      const snapshot = (await request(base, snapshotPath)).body.bots[0];
      assert.equal(snapshot.activeLeafId, leaf);
      assert.equal(snapshot.rewound, true);
      assert.equal(snapshot.tasks.find((task) => task.threadId === seed.firstTask).rewound, true);
      assert.equal((await request(base, transcript)).body.activeLeafId, leaf);
      const event = await streams[index].until((frame) => frame.kind === "thread" && frame.activeLeafId === leaf);
      assert.equal(event.threadId, seed.firstTask);
    }
  }
  await waitForExit(rust.child, { signal: "SIGTERM" });
  rust = await startRust(t, root, owner);
  assert.equal((await request(rust.url, transcript)).body.activeLeafId, "alternate-screen");
  assert.equal((await request(rust.url, snapshotPath)).body.bots[0].rewound, true);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = await nodeFixture(t, root, owner);
  assert.equal((await request(reopened.info.url, transcript)).body.activeLeafId, "alternate-screen");
  const continued = await post(reopened.info.url, "/messages", { threadId: seed.firstTask, text: "Continue after rollback", sendId: randomUUID() });
  assert.equal(continued.status, 202, `${JSON.stringify(continued.body)} (${reopened.info.logPath})`);
  assert.equal(continued.body.message.parentId, "alternate-screen");

  rust = await startRust(t, root, owner, {
    ...hang("rust-release"), OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "Fixture reply",
  });
  for (const base of [node, rust.url]) {
    const started = await post(base, "/messages", { threadId: seed.firstTask, text: "Continue", sendId: randomUUID() });
    assert.equal(started.status, 202);
    assert.equal(started.body.message.parentId, "alternate-screen");
    assert.equal((await request(base, snapshotPath)).body.bots[0].busy, true,
      JSON.stringify((await request(base, transcript)).body));
  }
  if (productionBranch) await waitFor(async () => {
    const launches = await readFile(join(root, "launches.jsonl"), "utf8").catch(() => "");
    return launches.split("\n").some((line) => line && JSON.parse(line).argv.includes("stream-json"));
  }, 10_000);
  const expected = await branch(node, "seed-line-26");
  assert.equal(expected.status, 409);
  assert.deepEqual(await branch(rust.url, "seed-line-26"), expected,
    JSON.stringify({ transcript: (await request(rust.url, transcript)).body, launches: productionBranch ? await readFile(join(root, "launches.jsonl"), "utf8").catch(() => "none") : null }));
  for (const base of [node, rust.url]) {
    assert.equal((await post(base, "/interrupt", { threadId: seed.firstTask })).status, 200);
    await waitFor(async () => !(await request(base, snapshotPath)).body.bots[0].busy, 3_000);
    assert.deepEqual(await branch(base, "seed-line-26"), {
      status: 200, body: { activeLeafId: "seed-line-224" },
    });
  }
});

}

for (const format of [3, 2]) {
test(`editing a request on format ${format} reruns a sibling once and Node can retry the Rust receipt`, {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-edit-request-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, format === 2 ? "seed-history-inline" : "seed-history", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const release = [join(root, "node-release"), join(root, "rust-release")];
  const engine = (index) => ({
    FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: release[index], FAKE_CLAUDE_TOOL_CALLS: "[]",
  });
  const node = (await nodeFixture(t, root, owner, engine(0))).info.url;
  const productionEdit = process.env.OMB_RUST_EDIT_BIN;
  if (productionEdit) {
    const cli = join(root, "fake-claude");
    const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
    await writeFile(cli, `#!/bin/sh\nexport FAKE_CLAUDE_MODE=hang\nexport FAKE_CLAUDE_RELEASE=${quote(release[1])}\nexport FAKE_CLAUDE_TOOL_CALLS='[]'\nexport FAKE_CLAUDE_REPLIES='["Fork reply"]'\nexport FAKE_CLAUDE_LAUNCHES=${quote(join(root, "fixture-engine-launches.jsonl"))}\nexec ${quote(process.execPath)} ${quote(upstreamPath("server/testing/fake-claude-cli.ts"))} "$@"\n`, { mode: 0o700 });
    await writeFile(join(root, "config.json"), JSON.stringify({ instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } } }));
  }
  const startRust = () => rustFixture(t, root, owner, productionEdit ? { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH } : {

    ...engine(1), OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "Fork reply",
  }, undefined, productionEdit ?? binary);
  rust = await startRust();
  const bot = `/api/bots/${seed.bot}`;
  const sendId = randomUUID();
  const input = { threadId: seed.firstTask, text: "  Revise the request  ", sendId };
  const edit = (base, body = input, message = "seed-line-26", token = owner) =>
    request(base, `${bot}/messages/${message}/edit`, {
      method: "POST", headers: { origin: base, [tokenHeader]: token, "content-type": "application/json" },
      body: JSON.stringify(body),
    });
  const page = `/api/threads/${seed.firstTask}/messages?limit=200`;
  for (const malformed of [{ ...input, text: 42 }, { ...input, text: "bad\0suffix" }, { ...input, sendId: "short" }]) {
    const expected = await edit(node, malformed);
    assert.equal(expected.status, 400);
    assert.deepEqual(await edit(rust.url, malformed), expected);
  }
  for (const [message, body] of [["seed-line-27", input], ["seed-line-26", { ...input, threadId: seed.active }]]) {
    const expected = await edit(node, body, message);
    assert.equal(expected.status, 404);
    assert.deepEqual(await edit(rust.url, body, message), expected);
  }
  assert.equal((await edit(rust.url, input, "seed-line-26", "wrong")).status, 403);
  const registry = new DatabaseSync(join(root, format === 2 ? "messages.db" : "registry.db"));
  try {
    registry.exec(`CREATE TRIGGER reject_edit BEFORE UPDATE ${format === 2 ? "ON thread_state" : "OF record ON threads"}
      BEGIN SELECT RAISE(ABORT, 'fixture rejected edit marker'); END;`);
    assert.equal((await edit(rust.url)).status, 500);
    assert.equal((await request(rust.url, page)).body.activeLeafId, "seed-line-40");
    assert.equal((await request(rust.url, page)).body.messages.some((row) => row.sendId === sendId), false);
  } finally {
    registry.exec("DROP TRIGGER reject_edit");
    registry.close();
  }

  const streams = await Promise.all([node, rust.url].map((base) => openSse(base + "/api/events?frames=thread")));
  t.after(() => streams.forEach((stream) => stream.close()));
  await Promise.all(streams.map((stream) => stream.until((frame) => frame.kind === "hello")));
  const starts = [];
  for (const [index, base] of [node, rust.url].entries()) {
    const [a, b] = await Promise.all([edit(base), edit(base)]);
    assert.equal(a.status, 202, JSON.stringify(a.body));
    assert.equal(b.status, 202, JSON.stringify(b.body));
    assert.equal(a.body.message.id, b.body.message.id);
    assert.equal(a.body.threadId, undefined);
    assert.equal(a.body.message.parentId, "seed-line-25");
    assert.equal(a.body.message.text, input.text.trim());
    starts.push(a.body.message);
    const pointer = await streams[index].until((frame) => frame.kind === "thread" && frame.activeLeafId === a.body.message.id);
    assert.equal(pointer.threadId, seed.firstTask);
  }
  for (const [body, message] of [[{ ...input, text: "Other words" }, "seed-line-26"], [input, "seed-line-28"],
    [{ ...input, sendId: randomUUID() }, "seed-line-26"]]) {
    const expected = await edit(node, body, message);
    assert.equal(expected.status, 409);
    assert.deepEqual(await edit(rust.url, body, message), expected);
  }
  await Promise.all(release.map((file) => writeFile(file, "release")));
  await waitFor(async () => {
    const transcript = (await request(rust.url, page)).body.messages;
    return transcript.some((row) => row.role === "bot" && row.requestMessageId === starts[1].id && row.turnSucceeded === true);
  }, 4_000);
  const launches = (await readFile(join(root, "fixture-engine-launches.jsonl"), "utf8")).trim().split("\n")
    .filter((line) => !productionEdit || (JSON.parse(line).argv.includes("stream-json") && !JSON.parse(line).argv.includes("--no-session-persistence")));
  assert.equal(launches.length, 1);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  rust = await startRust();
  const restartReceipt = await edit(rust.url);
  assert.equal(restartReceipt.status, 202);
  assert.equal(restartReceipt.body.message.id, starts[1].id);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = await nodeFixture(t, root, owner);
  const receipt = await edit(reopened.info.url);
  assert.equal(receipt.status, 202);
  assert.equal(receipt.body.message.id, starts[1].id);
  const saved = (await request(reopened.info.url, page)).body.messages;
  assert.equal(saved.filter((row) => row.sendId === sendId).length, 1);
  const original = (await request(reopened.info.url, page + "&around=seed-line-26")).body.messages;
  assert.equal(original.find((row) => row.id === "seed-line-26").text, "Line 26");
  assert.ok(saved.some((row) => row.role === "bot" && row.parentId === starts[1].id));
});

}

test("desktop Bot API key changes remain private and Node can use or revoke the same keys", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-bot-api-keys-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const startedAt = new Date();
  const owner = randomBytes(32).toString("base64url");
  const seed = await store(root, "seed-http", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const file = join(root, "bot-api.json");
  const node = () => new BotApiManager({ file });
  const manager = node();
  const previous = manager.enable(seed.bot).key;
  manager.setActsAsOwner(seed.bot, true);
  manager.record(seed.bot, { outcome: "accepted", statusCode: 200, threadId: seed.active, preview: "Archived call" });
  manager.enable("some-other-bot");
  const original = JSON.parse(await readFile(file, "utf8"));

  rust = await rustFixture(t, root, owner, {}, undefined, productionBotApi);
  const endpoint = `/api/bots/${seed.bot}/bot-api`;
  const api = (suffix = "", body, token = owner, method = body === undefined ? "GET" : "POST") =>
    request(rust.url, endpoint + suffix, {
      method, headers: { origin: rust.url, [tokenHeader]: token, "content-type": "application/json" },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });

  assert.equal((await api("", undefined, "wrong")).status, 403);
  assert.equal((await request(rust.url, endpoint)).status, 403);
  assert.equal((await api("/new-key", {}, "wrong")).status, 403);
  assert.equal((await api("", { enabled: "false" })).status, 400);
  assert.equal((await api("/acts-as-owner", { enabled: true })).status, 403);
  const shown = await api();
  assert.equal(shown.status, 200);
  const status = shown.body;
  assert.equal(status.enabled, true);
  assert.equal(status.canTakeCalls, false);
  assert.equal(status.canManage, true);
  assert.equal(status.keyCreatedAt, manager.status(seed.bot).keyCreatedAt);
  assert.equal(status.callCount, 1);
  assert.equal(status.calls[0].preview, "Archived call");
  assert.ok(!JSON.stringify(status).includes(hashBotApiKey(previous)));
  assert.equal(status.key, undefined);
  assert.equal((await api("", { enabled: true })).body.key, undefined);
  assert.deepEqual(JSON.parse(await readFile(file, "utf8")), original);

  const rotation = await fetch(rust.url + endpoint + "/new-key", {
    method: "POST", headers: { origin: rust.url, [tokenHeader]: owner },
  });
  assert.equal(rotation.status, 200);
  assert.equal(rotation.headers.get("cache-control"), "private, no-store");
  const rotated = await rotation.json();
  const current = rotated.key;
  assert.match(current, /^bak_[A-Za-z0-9_-]{43}$/);
  assert.equal(rotated.callCount, 1);
  const saved = await readFile(file, "utf8");
  assert.ok(!saved.includes(current));
  assert.ok(!saved.includes(previous));
  assert.equal((await stat(file)).mode & 0o777, 0o600);
  const record = JSON.parse(saved);
  assert.equal(record.bots.find((bot) => bot.botId === seed.bot).actsAsOwner, undefined);
  assert.deepEqual(record.bots.find((bot) => bot.botId === "some-other-bot"), original.bots[0]);
  assert.deepEqual(record.attempts, original.attempts);
  assert.equal(node().authorize(seed.bot, previous), false);
  assert.equal(node().authorize(seed.bot, current), true);

  assert.equal((await api("", { enabled: false })).body.enabled, false);
  assert.equal(node().authorize(seed.bot, current), false);
  assert.equal((await api("/new-key", undefined, owner, "POST")).status, 409);
  const [enabled, duplicate] = await Promise.all([api("", { enabled: true }), api("", { enabled: true })]);
  assert.equal(enabled.status, 200);
  assert.equal(duplicate.status, 200);
  const keys = [enabled.body.key, duplicate.body.key].filter(Boolean);
  assert.equal(keys.length, 1);
  assert.equal(node().authorize(seed.bot, keys[0]), true);
  assert.equal(node().status(seed.bot).callCount, 0);
  assert.equal((await api()).body.key, undefined);

  const rollbackFile = await readFile(file);
  const invalidFiles = [
    '{"version":1,"bots":[{"botId":"unreadable"}]}',
    JSON.stringify({ ...original, attempts: [{ ...original.attempts[0], asOwner: null }] }),
  ];
  for (const invalid of invalidFiles) {
    await writeFile(file, invalid);
    assert.equal((await api("", { enabled: true })).status, 503);
    assert.equal((await readFile(file, "utf8")), invalid);
  }
  const parked = join(root, "parked-settings.json");
  await rename(file, parked);
  await symlink(parked, file);
  assert.equal((await api("", { enabled: false })).status, 503);
  assert.equal(await readlink(file), parked);
  assert.equal((await readFile(parked, "utf8")), invalidFiles.at(-1));
  await unlink(file);
  await writeFile(parked, rollbackFile);
  await link(parked, file);
  assert.equal((await api("", { enabled: false })).status, 503);
  assert.equal((await stat(file)).nlink, 2);
  assert.deepEqual(await readFile(parked), rollbackFile);

  await waitForExit(rust.child, { signal: "SIGTERM" });
  await unlink(file);
  await writeFile(file, rollbackFile, { mode: 0o600 });
  const rollback = node();
  assert.equal(rollback.authorize(seed.bot, keys[0]), true);
  assert.equal(rollback.disable(seed.bot), true);
  const nodeKey = rollback.enable(seed.bot).key;
  rollback.setActsAsOwner(seed.bot, true);
  rust = await rustFixture(t, root, owner, {}, undefined, productionBotApi);
  assert.equal((await api("/acts-as-owner", { enabled: false })).status, 200);
  assert.equal(node().actsAsOwner(seed.bot), false);
  assert.equal(node().authorize(seed.bot, keys[0]), false);
  assert.equal(node().authorize(seed.bot, nodeKey), true);

  const activityPath = join(root, "admin-activity");
  const journal = readAdminActivityRange(root, { from: startedAt, to: new Date() });
  assert.deepEqual(journal.map((row) => row.action), [
    "bot-api.new-key", "bot-api.acts-as-owner.off", "bot-api.off", "bot-api.on", "bot-api.acts-as-owner.off",
  ]);
  for (const row of journal) {
    assert.equal(row.category, "bot-api");
    assert.deepEqual(row.target, { kind: "bot", id: seed.bot, name: "Fixture Starter" });
    assert.deepEqual(row.actor, { kind: "loopback" });
  }
  assert.equal(activityEntries([], journal, { what: "bot-api", who: "This computer" }).length, 5);
  const files = await readdir(activityPath);
  for (const name of files) {
    assert.match(name, /^\d{4}-\d{2}\.ndjson$/);
    const path = join(activityPath, name);
    const data = await readFile(path, "utf8");
    assert.equal((await stat(path)).mode & 0o777, 0o600);
    for (const secret of [previous, current, keys[0], nodeKey]) {
      assert.ok(!data.includes(secret));
      assert.ok(!data.includes(hashBotApiKey(secret)));
    }
  }

  const reopened = await nodeFixture(t, root, owner, {}, (_config, directory) => {
    cpSync(activityPath, join(directory, "admin-activity"), { recursive: true });
  });
  const page = await request(reopened.info.url, "/api/admin-activity?what=bot-api", {
    headers: { [tokenHeader]: owner },
  });
  assert.equal(page.status, 200, JSON.stringify(page.body));
  assert.equal(page.body.total, journal.length);
  assert.deepEqual(page.body.entries, activityEntries([], journal, { what: "bot-api" }));
  const rustActivity = await request(rust.url, "/api/admin-activity?what=bot-api", {
    headers: { [tokenHeader]: owner },
  });
  assert.equal(rustActivity.status, 200);
  assert.deepEqual(rustActivity.body.entries, page.body.entries);
  const activityCsvPath = "/api/admin-activity.csv?what=bot-api";
  const reports = await Promise.all([rust.url, reopened.info.url].map(async (base) => {
    const response = await fetch(base + activityCsvPath, {
      headers: { [tokenHeader]: owner }, signal: AbortSignal.timeout(5_000),
    });
    assert.equal(response.status, 200);
    return response.text();
  }));
  assert.equal(reports[0], reports[1]);

  const intactActivity = join(root, "parked-activity");
  const other = join(root, "unrelated-directory");
  await mkdir(other);
  await rename(activityPath, intactActivity);
  await symlink(other, activityPath);
  assert.equal((await api("", { enabled: false })).status, 200);
  assert.equal(node().authorize(seed.bot, nodeKey), false);
  assert.deepEqual(await readdir(other), []);
  assert.deepEqual(await readdir(intactActivity), files);

});

test("desktop Bot API switch validation matches pinned Node", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-bot-api-validation-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const owner = randomBytes(32).toString("base64url");
  const { bot } = await store(root, "seed-http", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const node = (await nodeFixture(t, root, owner)).info.url;
  rust = await rustFixture(t, root, owner, {}, undefined, productionBotApi);
  const invalid = (url, suffix, body) => request(url, `/api/bots/${bot}/bot-api${suffix}`, {
    method: "POST", headers: { origin: url, [tokenHeader]: owner, "content-type": "application/json" },
    body,
  });
  for (const suffix of ["", "/acts-as-owner"]) {
    for (const body of [{ enabled: "false" }, { enabled: 1 }, { enabled: null }, {}, [], null, "false"]) {
      const expected = await invalid(node, suffix, JSON.stringify(body));
      assert.equal(expected.status, 400, JSON.stringify(expected));
      assert.deepEqual(await invalid(rust.url, suffix, JSON.stringify(body)), expected);
    }
    const nonUtf8 = Buffer.concat([Buffer.from('{"enabled":"'), Buffer.from([0xff]), Buffer.from('"}')]);
    for (const body of ["", "{", "   ", "\uFEFF{}", nonUtf8]) {
      const expected = await invalid(node, suffix, body);
      assert.equal(expected.status, 400, JSON.stringify(expected));
      assert.deepEqual(await invalid(rust.url, suffix, body), expected);
    }
    for (const [size, status] of [[1_000_000, 400], [1_000_001, 413]]) {
      const body = "{}".padEnd(size);
      const expected = await invalid(node, suffix, body);
      assert.equal(expected.status, status, JSON.stringify(expected));
      assert.deepEqual(await invalid(rust.url, suffix, body), expected, `${suffix || "/"} at ${size} bytes`);
    }
  }
});

test("Bot API transcripts remain readable without admitting execution or consuming their queues", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-bot-api-boundary-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const owner = randomBytes(32).toString("base64url");
  const seed = await store(root, "seed-bot-api-threads", randomUUID());
  const release = join(root, "release");
  await writeFile(release, "finish");
  await writeFile(join(root, "environment-id"), randomUUID());
  const node = (await nodeFixture(t, root, owner)).info.url;
  const queue = new DatabaseSync(join(root, "messages.db"));
  const queued = [];
  const push = (thread, status, text) => {
    const id = randomUUID(), sendId = randomUUID();
    const payload = JSON.stringify({ text, sendId, queuedAt: Date.now() });
    queue.prepare("INSERT INTO chat_followups VALUES (?, 'bot', ?, ?, ?, ?, ?)")
      .run(id, seed.bot, thread, sendId, status, payload);
    return { id, sendId, status, payload };
  };
  try {
    for (const { threadId } of seed.apiThreads) {
      queued.push(push(threadId, "pending", "Leave this call queued"));
      queued.push(push(threadId, "dispatching", "Leave this for Node recovery"));
    }
    push(seed.active, "pending", "Run the local work at startup");
  } finally {
    queue.close();
  }

  rust = await rustFixture(t, root, owner, {
    OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "Unused",
    FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: release,
  });
  const page = (url, thread) => request(url, `/api/threads/${thread}/messages`);
  await waitFor(async () => (await page(rust.url, seed.active)).body.messages.some((row) => row.turnSucceeded === true), 5_000);
  const [nodeProfile, rustProfile] = await Promise.all([node, rust.url].map(async (url) =>
    (await request(url, snapshotPath)).body.bots.find((bot) => bot.id === seed.bot)));
  const send = (route, threadId, input) => request(rust.url, `/api/bots/${seed.bot}/${route}`, {
    method: "POST", headers: { origin: rust.url, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify({ threadId, ...input }),
  });
  for (const [index, { threadId, message }] of seed.apiThreads.entries()) {
    const markers = (profile) => {
      const { botApi, botApiAsOwner, outside, approvalMode } = profile.tasks.find((task) => task.threadId === threadId);
      return { botApi, botApiAsOwner, outside, approvalMode };
    };
    assert.deepEqual(markers(rustProfile), markers(nodeProfile));
    assert.equal(markers(rustProfile).botApi, true);
    const original = await page(node, threadId);
    assert.deepEqual(await page(rust.url, threadId), original);

    for (const [route, payload] of [
      ["messages", { text: "Send into the API thread" }],
      ["messages", { text: "Steer into the API thread", followUp: "steer" }],
      ["messages", { text: "Restart the API thread", followUp: "restart" }],
      [`messages/${message.id}/edit`, { text: message.text }],
      [`messages/${message.id}/edit`, { text: "Edit the caller's words" }],
      [`queue/${queued[index * 2].id}/steer`, {}],
    ]) {
      const attempted = await send(route, threadId, { ...payload, sendId: randomUUID() });
      assert.deepEqual(attempted, { status: 409, body: { error: "Bot API conversation requires Node execution" } });
    }
    assert.deepEqual(await page(rust.url, threadId), original);
  }
  const launches = (await readFile(join(root, "fixture-engine-launches.jsonl"), "utf8")).trim().split("\n");
  assert.equal(launches.length, 1);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const durable = new DatabaseSync(join(root, "messages.db"), { readOnly: true });
  try {
    for (const { id, status, payload } of queued) {
      const row = durable.prepare("SELECT status, payload FROM chat_followups WHERE id = ?").get(id);
      assert.equal(row.status, status);
      assert.equal(row.payload, payload);
    }
  } finally {
    durable.close();
  }
});

for (const format of [3, 2]) {
test(`retry on format ${format} keeps an automation line and its wait identity only when the words match`, {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-automation-retry-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const owner = randomBytes(32).toString("base64url");
  for (const kind of ["node", "rust"]) {
    const directory = join(root, kind);
    await mkdir(directory);
    const seed = await store(directory, format === 2 ? "seed-automation-retry-inline" : "seed-automation-retry", randomUUID());
    await writeFile(join(directory, "environment-id"), randomUUID());
    const productionEdit = process.env.OMB_RUST_EDIT_BIN;
    if (kind === "rust" && productionEdit) {
      const cli = join(directory, "fake-claude");
      const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";
      await writeFile(cli, `#!/bin/sh\nexport FAKE_CLAUDE_TOOL_CALLS='[]'\nexport FAKE_CLAUDE_REPLIES='["Wait result"]'\nexport FAKE_CLAUDE_LAUNCHES=${quote(join(directory, "launches.jsonl"))}\nexec ${quote(process.execPath)} ${quote(upstreamPath("server/testing/fake-claude-cli.ts"))} "$@"\n`, { mode: 0o700 });
      await writeFile(join(directory, "config.json"), JSON.stringify({ instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } } }));
    }
    const startRust = () => rustFixture(t, directory, owner, productionEdit ? { OMB_CLAUDE_DISPATCH: "1", HOME: directory, PATH: process.env.PATH } : {
      OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "Wait result",
    }, undefined, productionEdit ?? binary);
    if (kind === "rust") rust = await startRust();
    const base = kind === "rust" ? rust.url
      : (await nodeFixture(t, directory, owner, { FAKE_CLAUDE_TOOL_CALLS: "[]" })).info.url;
    const path = `/api/bots/${seed.bot}/messages/${seed.automation.id}/edit`;
    const page = `/api/threads/${seed.active}/messages`;
    const send = (input, url = base) => request(url, path, {
      method: "POST", headers: { origin: url, [tokenHeader]: owner, "content-type": "application/json" },
      body: JSON.stringify({ threadId: seed.active, ...input }),
    });
    const stream = await openSse(base + "/api/events?frames=thread");
    try {
      const retry = { text: seed.automation.text.trim(), sendId: randomUUID(), waitId: "forged-wait" };
      const first = await send(retry);
      assert.equal(first.status, 202, JSON.stringify(first.body));
      const again = first.body.message;
      assert.equal(again.automated, true);
      assert.equal(again.waitId, seed.automation.waitId);
      assert.equal(again.parentId, seed.automation.parentId);
      const event = await stream.until((frame) => frame.kind === "message" && frame.message?.id === again.id);
      assert.equal(event.message.automated, true);
      assert.equal(event.message.waitId, seed.automation.waitId);
      assert.equal((await send(retry)).body.message.id, again.id);
      const finish = (id) => waitFor(async () => (await request(base, page)).body.messages.some(
        (row) => row.requestMessageId === id && row.turnSucceeded === true), 5_000);
      await finish(again.id);
      const edit = await send({ text: "Explain a different result", automated: true, waitId: "forged-wait" });
      assert.equal(edit.status, 202, JSON.stringify(edit.body));
      assert.equal(edit.body.message.automated, undefined);
      assert.equal(edit.body.message.waitId, undefined);
      assert.equal(edit.body.message.parentId, again.parentId);
      await finish(edit.body.message.id);

      let reopenedBase = base;
      if (kind === "rust") {
        if (productionEdit) {
          const launches = (await readFile(join(directory, "launches.jsonl"),"utf8")).trim().split("\n").map((line)=>JSON.parse(line)).filter(({argv})=>argv.includes("stream-json")&&!argv.includes("--no-session-persistence"));
          assert.equal(launches.length,2,"retry/edit dispatch exactly two turns");
        }
        await waitForExit(rust.child, { signal: "SIGTERM" });
        rust = await startRust();
        assert.equal((await send(retry,rust.url)).body.message.id,again.id);
        await waitForExit(rust.child, { signal: "SIGTERM" });
        reopenedBase = (await nodeFixture(t, directory, owner)).info.url;
      }
      const saved = (await request(reopenedBase, page)).body.messages;
      assert.equal(saved.filter((row) => row.sendId === retry.sendId).length, 1);
      const persisted = saved.find((row) => row.id === again.id);
      assert.equal(persisted.automated, true);
      assert.equal(persisted.waitId, seed.automation.waitId);
      assert.equal(saved.find((row) => row.id === edit.body.message.id).waitId, undefined);
      assert.equal(saved.find((row) => row.id === seed.automation.id).text, seed.automation.text);
      assert.equal((await send(retry, reopenedBase)).body.message.id, again.id);
    } finally {
      stream.close();
    }
  }
});

}

test("a persisted global pause refuses new direct chat before writing the transcript", {
  skip: process.platform === "win32", timeout: 30_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-paused-chat-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  await writeFile(join(root, "environment-id"), randomUUID());
  const paused = JSON.stringify({ v: 1, bots: [], departments: [], all: true });
  await writeFile(join(root, "paused-bots.json"), paused);
  const node = await nodeFixture(t, root, owner, { OMB_LANGUAGE: "en" }, (config, dir) => {
    config.language = "en";
    copyFileSync(join(root, "paused-bots.json"), join(dir, "paused-bots.json"));
  });
  const engineLog = join(root, "fixture-engine-launches.jsonl");
  rust = await rustFixture(t, root, owner, {
    OMB_CONTRACT_ENGINE_NODE: process.execPath,
    FAKE_CLAUDE_REPLIES: '["fixture reply"]',
  });
  const path = `/api/bots/${seed.bot}/messages`;
  const text = "Must not be appended while paused";
  const send = (base) => request(base, path, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify({ threadId: seed.active, text, sendId: randomUUID() }),
  });
  const expected = await send(node.info.url);
  assert.equal(expected.status, 409);
  assert.equal(expected.body.code, "bot_held");
  assert.deepEqual(await send(rust.url), expected);
  const history = await request(rust.url, `/api/threads/${seed.active}/messages`);
  assert.equal(history.status, 200);
  assert.ok(history.body.messages.every((row) => row.text !== text));
  assert.equal(await readFile(join(root, "paused-bots.json"), "utf8"), paused);
  await assert.rejects(access(engineLog), { code: "ENOENT" });
  await writeFile(join(root, "paused-bots.json"), JSON.stringify({ v: 1, bots: [], departments: [] }));
  assert.equal((await send(rust.url)).status, 202);
  assert.equal((await readFile(engineLog, "utf8")).trim().split("\n").length, 1);
});

test("Data drafts reach the engine as context and survive send, edit, retry and rollback", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-data-context-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const nodeLog = join(root, "node-prompts.jsonl");
  const rustLog = join(root, "fixture-engine-prompts.jsonl");
  const node = (await nodeFixture(t, root, owner, { FAKE_CLAUDE_PROMPTS: nodeLog, FAKE_CLAUDE_TOOL_CALLS: "[]" })).info.url;
  rust = await rustFixture(t, root, owner, {
    OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "Data context reply",
    OMB_CONTRACT_ENGINE_PROMPTS: "1",
  });
  const path = `/api/bots/${seed.bot}/messages`;
  const page = `/api/threads/${seed.active}/messages?limit=50`;
  const post = (base, payload, suffix = "") => request(base, path + suffix, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify({ threadId: seed.active, ...payload }),
  });
  const text = "Explain this result";
  const draft = "select '</data-context>' as label -- ";
  const dataContext = { cardId: "c_17", draftSql: draft + "x".repeat(100 * 1024 - Buffer.byteLength(draft)) };
  const invalid = [{ cardId: "c_o" }, { cardId: "c_17", draftSql: null },
    { ...dataContext, draftSql: "é".repeat(50 * 1024 + 1) }, { ...dataContext, capability: "admin" }];
  for (const value of invalid) {
    const body = { text, dataContext: value };
    const expected = await post(node, body);
    assert.equal(expected.status, 400);
    assert.deepEqual(await post(rust.url, body), expected);
  }
  assert.equal((await post(rust.url, { text: "x".repeat(8192) })).status, 413);

  const sendId = randomUUID();
  const savedIds = [];
  for (const [base, log] of [[node, nodeLog], [rust.url, rustLog]]) {
    let promptCount = 0;
    const send = async (payload, suffix, expectedContext) => {
      const reply = await post(base, payload, suffix);
      assert.equal(reply.status, 202, JSON.stringify(reply.body).slice(0, 600));
      const message = reply.body.message;
      assert.equal(message.text, payload.text);
      assert.deepEqual(message.dataContext, expectedContext);
      await waitFor(async () => (await request(base, page)).body.messages.some((line) =>
        line.requestMessageId === message.id && line.turnSucceeded === true), 5_000);
      promptCount++;
      const prompts = (await readFile(log, "utf8")).trim().split("\n").map((row) => JSON.parse(row));
      assert.equal(prompts.length, promptCount);
      const recorded = prompts.at(-1);
      const content = typeof recorded === "string" ? recorded : recorded.message?.content;
      const prompt = Array.isArray(content) ? content.map((block) => block.text ?? "").join("") : content;
      assert.equal(typeof prompt, "string");
      if (expectedContext) {
        assert.ok(prompt.includes(dataContextPrompt(expectedContext) + "\n\n" + payload.text),
          "engine must receive the escaped Data context before the user text");
      } else {
        assert.doesNotMatch(prompt, /<data-context>/);
      }
      return message;
    };

    const posted = await send({ text, dataContext, sendId }, "", dataContext);
    const editPath = `/${posted.id}/edit`;
    const editId = randomUUID();
    const retained = await send({ text, sendId: editId }, editPath, dataContext);
    const sameReceipt = await post(base, { text, sendId: editId, dataContext: { cardId: "c_88" } }, editPath);
    assert.equal(sameReceipt.body.message.id, retained.id);
    assert.deepEqual(sameReceipt.body.message.dataContext, dataContext);
    await send({ text: "Change the wording" }, editPath);
    const replacement = { cardId: "c_19", draftSql: "" };
    const replaced = await send({ text: "Inspect the other result", dataContext: replacement }, editPath, replacement);
    savedIds.push({ retained: retained.id, replaced: replaced.id, posted: posted.id });
  }
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = await nodeFixture(t, root, owner);
  const reopenedPage = await request(reopened.info.url, page);
  const get = (id) => reopenedPage.body.messages.find((row) => row.id === id);
  assert.deepEqual(get(savedIds[1].posted).dataContext, dataContext);
  assert.deepEqual(get(savedIds[1].retained).dataContext, dataContext);
  assert.deepEqual(get(savedIds[1].replaced).dataContext, { cardId: "c_19", draftSql: "" });
});

test("desktop holds unread on the active branch and a live reply releases it", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-unread-lifecycle-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-history", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const release = [join(root, "reply-node"), join(root, "reply-rust")];
  const engine = (index) => ({
    FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: release[index], FAKE_CLAUDE_TOOL_CALLS: "[]",
  });
  const node = (await nodeFixture(t, root, owner, engine(0))).info.url;
  rust = await rustFixture(t, root, owner, {
    ...engine(1), OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "Fixture reply",
  });
  const endpoints = [node, rust.url];
  const botPath = `/api/bots/${seed.bot}`;
  const change = (url, method, suffix, body) => fetch(url + botPath + suffix, {
    method, headers: { [tokenHeader]: owner, origin: url, "content-type": "application/json" },
    ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
  });
  const snooze = (url) => change(url, "PATCH", `/tasks/${seed.active}`, { snoozedUntil: 0 });
  const task = (bot) => bot.tasks.find(({ threadId }) => threadId === seed.active);
  const view = async (url) => (await request(url, snapshotPath)).body.bots.find(({ id }) => id === seed.bot);
  const streams = await Promise.all(endpoints.map((url) => openSse(url + "/api/events?frames=thread")));
  t.after(() => streams.forEach((stream) => stream.close()));
  await Promise.all(streams.map((stream) => stream.until((frame) => frame.kind === "hello")));
  const leaf = (await view(node)).activeLeafId;
  for (const [index, url] of endpoints.entries()) {
    const closedBranch = await change(url, "POST", `/tasks/${seed.firstTask}?messages=0&seen=0`, {});
    assert.equal(closedBranch.status, 200);
    const branchMark = await change(url, "PATCH", "", { unread: true });
    assert.equal(branchMark.status, 200);
    const branchTask = (await branchMark.json()).bot.tasks.find(({ threadId }) => threadId === seed.firstTask);
    assert.equal(branchTask.heldUnread, "seed-line-40");
    assert.equal((await change(url, "POST", "/read", { threadId: seed.firstTask })).status, 200);
    assert.equal((await change(url, "POST", `/tasks/${seed.active}?messages=0&seen=0`, {})).status, 200);
    const held = await change(url, "PATCH", "", { unread: true });
    assert.equal(held.status, 200);
    assert.equal(task((await held.json()).bot).heldUnread, leaf);
    assert.equal(task((await streams[index].until((frame) => frame.kind === "bot" &&
      frame.bot?.id === seed.bot && task(frame.bot)?.heldUnread === leaf)).bot).unread, true);
    assert.equal((await change(url, "POST", "/read", { reason: "seen" })).status, 200);
    assert.equal(task(await view(url)).heldUnread, leaf);
  }
  for (const [index, url] of endpoints.entries()) {
    const asleep = await snooze(url);
    assert.equal(asleep.status, 200);
    assert.equal((await asleep.json()).task.snoozedUntil, 0);
    const sent = await change(url, "POST", "/messages", { threadId: seed.active, text: "New work", sendId: randomUUID() });
    assert.equal(sent.status, 202);
    await streams[index].until((frame) => frame.kind === "runtime" && frame.event.type === "turn.started");
    await waitFor(async () => task(await view(url)).unread === false, 3_000);
    assert.equal(task(await view(url)).heldUnread, undefined);
    assert.equal(task(await view(url)).snoozedUntil, undefined);
    const held = await change(url, "PATCH", "", { unread: true });
    assert.equal(held.status, 200);
    assert.equal(task((await held.json()).bot).heldUnread, (await sent.json()).message.id);
    const snoozedDuringTurn = await snooze(url);
    assert.equal(snoozedDuringTurn.status, 200);
    assert.equal((await snoozedDuringTurn.json()).task.snoozedUntil, 0);
    await writeFile(release[index], "release");
    await streams[index].until((frame) => frame.kind === "runtime" && frame.event.type === "turn.completed" && frame.event.ok);
    await waitFor(async () => {
      const current = task(await view(url));
      return current.unread === true && current.heldUnread === undefined && current.snoozedUntil === undefined;
    }, 3_000);
  }
  const denied = await fetch(rust.url + botPath, { method: "PATCH",
    headers: { origin: rust.url, "content-type": "application/json" }, body: JSON.stringify({ unread: false }) });
  assert.equal(denied.status, 403);
  const unsupported = await change(rust.url, "PATCH", "", { unread: false, approvalMode: "full" });
  assert.equal(unsupported.status, 400);
  assert.equal(task(await view(rust.url)).unread, true);
  for (const url of endpoints) {
    const cleared = await change(url, "PATCH", "", { unread: false });
    assert.equal(cleared.status, 200);
    assert.equal(task((await cleared.json()).bot).unread, false);
    assert.equal(task(await view(url)).unread, false);
  }
  streams.forEach((stream) => stream.close());
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const rollback = (await nodeFixture(t, root, owner)).info.url;
  assert.equal(task(await view(rollback)).unread, false);
  assert.equal(task(await view(rollback)).heldUnread, undefined);
  assert.equal(task(await view(rollback)).snoozedUntil, undefined);
});

test("desktop startup opens a Node workspace with a selected conversation separate from main", {
  skip: process.platform === "win32", timeout: 35_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-snapshot-switched-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-switched", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const node = (await nodeFixture(t, root, owner)).info.url;
  const expected = await request(node, snapshotPath);
  assert.equal(expected.body.bots[0].threadId, seed.active);
  assert.notEqual(expected.body.bots[0].mainThreadId, seed.active);
  assert.equal(expected.body.bots[0].tasks.find((task) => task.threadId === seed.active).title, "New thread");
  const reply = "Reply belongs to the selected conversation";
  rust = await rustFixture(t, root, owner, {
    OMB_CONTRACT_ENGINE_NODE: process.execPath,
    OMB_CONTRACT_ENGINE_REPLY: reply,
  });
  const actual = await request(rust.url, snapshotPath);
  assert.equal(actual.status, 200);
  assert.deepEqual(actual.body, { ...expected.body, cursor: actual.body.cursor });
  const single = `/api/bots/${seed.bot}?messages=200`;
  assert.deepEqual(await request(rust.url, single), await request(node, single));
  const main = `/api/threads/${expected.body.bots[0].mainThreadId}/messages`;
  const untouched = await request(rust.url, main);
  const sent = await request(rust.url, `/api/bots/${seed.bot}/messages`, {
    method: "POST", headers: { [tokenHeader]: owner, origin: rust.url, "content-type": "application/json" },
    body: JSON.stringify({ threadId: seed.active, text: "Continue the selected conversation", sendId: randomUUID() }),
  });
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  const continued = (await request(rust.url, single)).body.bot;
  assert.equal(continued.threadId, seed.active);
  assert.equal(continued.mainThreadId, expected.body.bots[0].mainThreadId);
  assert.equal(continued.messages.at(-1).text, reply);
  assert.deepEqual(await request(rust.url, main), untouched);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const reopened = await store(root, "inspect-chat");
  assert.equal(reopened.active, seed.active);
  assert.equal(reopened.messages.at(-1).text, reply);
});

test("desktop startup opens the last bot at full depth and keeps the default snapshot cached", {
  skip: process.platform === "win32", timeout: 35_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-snapshot-open-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-snapshot", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const nodeRelease = join(root, "release-node-snapshot-turn");
  const node = (await nodeFixture(t, root, owner, {
    FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: nodeRelease, FAKE_CLAUDE_TOOL_CALLS: "[]",
  })).info.url;
  const companionToken = randomBytes(32).toString("base64url");
  const release = join(root, "release-snapshot-turn");
  rust = await rustFixture(t, root, owner, {
    OMB_CONTRACT_ENGINE_NODE: process.execPath, FAKE_CLAUDE_MODE: "hang",
    FAKE_CLAUDE_RELEASE: release, FAKE_CLAUDE_TOOL_CALLS: "[]",
    OMB_CONTRACT_ENGINE_REPLY: "Snapshot turn completed.",
  }, companionToken);
  const cached = await request(rust.url, snapshotPath);
  assert.equal(cached.body.bots[0].messages.length, 20);
  for (const ids of [seed.bot, `missing,${seed.bot},${seed.bot}`, "missing"]) {
    const path = snapshotPath + "&open=" + encodeURIComponent(ids);
    const expected = await request(node, path);
    assert.equal(expected.status, 200);
    assert.equal(expected.body.bots[0].messages.length, ids.includes(seed.bot) ? 200 : 20);
    const result = await fetch(rust.url + path);
    assert.equal(result.status, 200, path);
    const body = await result.json();
    assert.deepEqual(body, { ...expected.body, cursor: cached.body.cursor }, path);
  }
  for (const query of ["messages=0", "messages=", "messages=-0.0", "messages=0x0&tail=20&open=" + seed.bot]) {
    const path = `/api/bots?${query}`;
    const expected = await request(node, path);
    assert.equal(expected.status, 200);
    assert.equal(expected.body.bots[0].hasMore, true);
    assert.ok(expected.body.bots[0].activeLeafId);
    for (const room of expected.body.groups) {
      const populated = room.name === "Snapshot room";
      assert.equal(room.hasMore, populated);
      assert.equal(Boolean(room.activeLeafId), populated);
      assert.deepEqual(room.messages, []);
    }
    assert.equal(expected.body.groups.length, 2);
    const actual = await fetch(rust.url + path);
    assert.equal(actual.status, 200, path);
    assert.deepEqual(await actual.json(), { ...expected.body, cursor: cached.body.cursor }, path);
  }
  for (const query of ["messages=1", "messages=0x2", "messages=1e1&tail=20", "messages=50", "messages=201&tail=020"]) {
    const path = `/api/bots?${query}`;
    const expected = await request(node, path);
    assert.equal(expected.status, 200, path);
    if (query === "messages=50") {
      assert.equal(expected.body.bots[0].messages.length, 50);
      assert.equal(expected.body.bots[0].hasMore, true);
    }
    const actual = await fetch(rust.url + path);
    assert.equal(actual.status, 200, path);
    assert.deepEqual(await actual.json(), { ...expected.body, cursor: cached.body.cursor }, path);
  }
  assert.deepEqual(await request(rust.url, snapshotPath), cached);

  const botPath = `/api/bots/${seed.bot}`;
  for (const path of [botPath, `${botPath}?messages=0`, `${botPath}?messages=0x2`, `${botPath}?messages=200`,
    `${botPath}?messages=300`, `${botPath}?messages=-1`, "/api/bots/missing?messages=-1"]) {
    const expected = await request(node, path);
    const actual = await fetch(rust.url + path);
    assert.equal(actual.status, expected.status, path);
    assert.deepEqual(await actual.json(), expected.body, path);
  }
  const whole = (await request(rust.url, botPath)).body.bot;
  const thin = (await request(rust.url, `${botPath}?messages=200`)).body.bot;
  assert.ok(whole.messages.length > 200);
  assert.equal(whole.messages.at(-1).png, "c2NyZWVuIGZpeHR1cmU=");
  assert.equal(whole.messages.at(-2).tool.output.length, 1024);
  assert.equal(thin.messages.at(-1).hasImage, true);
  assert.equal(thin.messages.at(-1).png, undefined);
  assert.equal(thin.messages.at(-2).tool.output.length, 1000);
  const refusedBot = await request(rust.url, `${botPath}?messages=200`, { headers: { origin: "https://fixture.invalid" } });
  assert.deepEqual(refusedBot, await request(node, `${botPath}?messages=200`, { headers: { origin: "https://fixture.invalid" } }));
  const companionHeaders = {
    "x-openmausbot-companion": "1", "x-openmausbot-companion-device": "fixture",
    "x-openmausbot-companion-auth": companionToken,
  };
  assert.equal((await request(rust.url, snapshotPath, { headers: companionHeaders })).status, 200);
  assert.deepEqual(await request(rust.url, botPath, { headers: companionHeaders }), {
    status: 404, body: { error: "no such bot" },
  });

  const cli = upstreamPath("server/openmausbot.ts");
  for (const verb of ["bots", "channels"]) {
    const results = await Promise.all([node, rust.url].map(async (url) => {
      const { stdout } = await run(process.execPath, [cli, verb, "--json", "--url", url], {
        env: { HOME: root, PATH: process.env.PATH }, timeout: 10_000,
      });
      return JSON.parse(stdout);
    }));
    assert.deepEqual(results[1], results[0], verb);
  }

  const post = (url, path, data) => request(url, path, {
    method: "POST", headers: { [tokenHeader]: owner, origin: url, "content-type": "application/json" },
    body: data === undefined ? undefined : JSON.stringify(data),
  });
  const select = (url, thread, limit) => post(url, `/api/bots/${seed.bot}/tasks/${thread}?messages=${limit}`);
  const startTurn = (url) => post(url, `${botPath}/messages`, {
    threadId: seed.active, text: "Hold the snapshot writer", sendId: randomUUID(),
  });
  const stream = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => stream.close());
  await stream.until((event) => event.kind === "hello");
  const sent = await startTurn(rust.url);
  assert.equal(sent.status, 202, JSON.stringify(sent.body));
  await stream.until((event) => event.kind === "runtime" && event.event.type === "turn.started");
  const open = snapshotPath + "&open=" + seed.bot;
  const held = await request(rust.url, open);
  assert.equal(held.status, 200);
  assert.equal(held.body.bots[0].messages.length, 20);
  assert.equal(held.body.bots[0].hasMore, true);
  const page = await request(rust.url, `/api/threads/${seed.active}/messages?limit=200`);
  assert.equal(page.status, 200);
  assert.equal(page.body.messages.length, 200);
  assert.equal(page.body.messages.at(-1).text, "Hold the snapshot writer");
  const duringTurn = await select(rust.url, seed.firstTask, 0);
  assert.equal(duringTurn.status, 200);
  assert.equal(duringTurn.body.bot.threadId, seed.firstTask);
  const activity = (bot) => ({
    bot: [bot.busy, bot.activity],
    selected: bot.threadId,
    tasks: bot.tasks.map((task) => [task.threadId, task.busy, task.activity, Number.isFinite(task.turnStartedAt)]),
  });
  const activeState = activity(duringTurn.body.bot);
  assert.deepEqual(activeState.bot, [true, "working"]);
  assert.deepEqual(activeState.tasks.find(([id]) => id === seed.active), [seed.active, true, "working", true]);
  assert.deepEqual(activeState.tasks.find(([id]) => id === seed.firstTask), [seed.firstTask, false, "idle", false]);
  await stream.until((frame) => frame.kind === "bot" && frame.bot?.threadId === seed.firstTask);
  const back = await select(rust.url, seed.active, 80);
  assert.equal(back.status, 200);
  assert.equal(back.body.bot.busy, true);
  assert.equal(back.body.bot.messages.at(-1).text, "Hold the snapshot writer");
  const metadata = await request(rust.url, "/api/bots?messages=0");
  assert.equal(metadata.status, 200);
  assert.deepEqual(metadata.body.bots[0].messages, []);
  assert.equal(metadata.body.bots[0].hasMore, true);
  assert.equal(metadata.body.bots[0].activeLeafId, page.body.activeLeafId);
  const one = await request(rust.url, `${botPath}?messages=200`);
  assert.equal(one.status, 200);
  assert.deepEqual(one.body.bot, { ...metadata.body.bots[0], ...page.body });
  const switchAway = await select(rust.url, seed.firstTask, 0);
  assert.equal(switchAway.status, 200);
  await writeFile(release, "release");
  const completed = await stream.until((frame) => frame.kind === "runtime" && frame.event?.type === "turn.completed" && frame.event.ok);
  assert.equal(completed.event.threadId, seed.active);
  const stayed = await request(rust.url, snapshotPath);
  assert.equal(stayed.body.bots[0].threadId, seed.firstTask);
  assert.deepEqual(stayed.body.bots[0].messages, []);
  const settledState = activity(stayed.body.bots[0]);
  assert.deepEqual(settledState.bot, [false, "idle"]);
  assert.deepEqual(settledState.tasks.find(([id]) => id === seed.active), [seed.active, false, "idle", false]);
  const returned = await select(rust.url, seed.active, 80);
  assert.equal(returned.status, 200);
  assert.equal(returned.body.bot.messages.filter((row) => row.text === "released").length, 1);
  await waitFor(async () => (await request(rust.url, open)).body.bots[0].messages.length === 200, 5_000);

  const referenceStream = await openSse(node + "/api/events?frames=thread");
  t.after(() => referenceStream.close());
  await referenceStream.until((event) => event.kind === "hello");
  assert.equal((await startTurn(node)).status, 202);
  await referenceStream.until((frame) => frame.kind === "runtime" && frame.event?.type === "turn.started");
  const referenceAway = await select(node, seed.firstTask, 0);
  assert.equal(referenceAway.status, 200);
  assert.deepEqual(activity(referenceAway.body.bot), activeState);
  await writeFile(nodeRelease, "release");
  const referenceCompleted = await referenceStream.until((frame) =>
    frame.kind === "runtime" && frame.event?.type === "turn.completed" && frame.event.ok);
  assert.equal(referenceCompleted.event.threadId, completed.event.threadId);
  await waitFor(async () => (await request(node, snapshotPath)).body.bots[0].busy === false, 5_000);
  const referenceStayed = (await request(node, snapshotPath)).body.bots[0];
  assert.deepEqual(activity(referenceStayed), settledState);
  assert.deepEqual(referenceStayed.messages, stayed.body.bots[0].messages);
  const referenceReturned = await select(node, seed.active, 80);
  assert.equal(referenceReturned.status, 200);
  assert.equal(referenceReturned.body.bot.messages.filter((row) => row.text === "released").length, 1);
});

test("Rust pages real Node chat history with older branches and a fake engine reply", { skip: process.platform === "win32", timeout: 60_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-history-"));
  const rustChildren = [];
  t.after(async () => {
    for (const child of rustChildren) await waitForExit(child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-history", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const reply = "Reply produced by the fake engine";
  const oracle = await nodeFixture(t, root, owner, {
    FAKE_CLAUDE_MODE: "happy", FAKE_CLAUDE_TOOL_CALLS: "[]",
    FAKE_CLAUDE_REPLIES: JSON.stringify([reply]),
  });
  const node = oracle.info.url;
  const stream = await openSse(node + "/api/events?frames=thread");
  t.after(() => stream.close());
  await stream.until((frame) => frame.kind === "hello");
  const sent = await request(node, `/api/bots/${seed.bot}/messages`, {
    method: "POST",
    headers: { [tokenHeader]: owner, origin: node, "content-type": "application/json" },
    body: JSON.stringify({ threadId: seed.active, text: "Reply using the fixture.", sendId: randomUUID() }),
  });
  assert.equal(sent.status, 202);
  const answered = await stream.until((frame) => frame.kind === "message" && frame.threadId === seed.active && frame.message?.text === reply);
  await stream.until((frame) => frame.kind === "bot" && frame.seq > answered.seq && frame.bot?.id === seed.bot && frame.bot.busy === false);
  const nodeSnapshot = await request(node, snapshotPath);

  const history = (thread) => `/api/threads/${thread}/messages`;
  const branch = history(seed.firstTask);
  const active = history(seed.active);
  const paths = [active, `${active}?limit=2`, branch, `${branch}?limit=1000`,
    `${branch}?limit=0`, `${branch}?limit=0x2`, `${branch}?limit=1e1`,
    `${branch}?limit=3&before=seed-line-1`, `${branch}?limit=4&before=seed-line-225`,
    `${branch}?limit=4&around=seed-line-0`, `${branch}?limit=5&around=seed-line-40`,
    `${branch}?limit=3&around=alternate-screen`, `${branch}?limit=0&around=seed-line-0`,
    `${branch}?limit=10&before=${sent.body.message.id}`,
    `${branch}?limit=-1`, `${branch}?before=seed-line-10&around=seed-line-11`,
    history("missing-conversation")];
  const expected = [];
  for (const path of paths) expected.push(await request(node, path));
  assert.equal(expected[0].status, 200);
  assert.ok(expected[0].body.messages.some((row) => row.text === reply));
  assert.equal(expected[2].body.activeLeafId, "seed-line-40");
  assert.equal(expected[3].body.messages.length, 200);
  assert.equal(expected[3].body.messages.at(-1).hasImage, true);
  assert.equal(expected[3].body.messages.at(-1).png, undefined);
  assert.equal(expected[3].body.messages.at(-2).tool.output, "a".repeat(999));
  assert.equal(expected[3].body.messages.at(-2).tool.clipped, true);
  assert.equal(expected[13].status, 404);

  const shot = `/api/threads/${seed.firstTask}/messages/alternate-screen/image`;
  const nodeShot = await fetch(node + shot);
  assert.equal(nodeShot.status, 200);
  assert.equal(nodeShot.headers.get("content-type"), "image/png");
  const expectedShot = Buffer.from(await nodeShot.arrayBuffer());
  const step = `/api/threads/${seed.firstTask}/messages/alternate-step/tool`;
  const expectedStep = await request(node, step);
  const missingShot = `/api/threads/${seed.firstTask}/messages/missing/image`;
  const expectedMissing = await request(node, missingShot);

  stream.close();
  await waitForExit(oracle.child, { signal: "SIGTERM", graceMs: 10_000 });
  assert.equal(oracle.child.exitCode, 0);
  const rust = await rustFixture(t, oracle.info.dataDir, owner);
  rustChildren.push(rust.child);
  const rustSnapshot = await request(rust.url, snapshotPath);
  assert.deepEqual(rustSnapshot.body, { ...nodeSnapshot.body, cursor: rustSnapshot.body.cursor });
  for (const [index, path] of paths.entries()) {
    assert.deepEqual(await request(rust.url, path), expected[index], path);
  }
  const rustShot = await fetch(rust.url + shot);
  assert.equal(rustShot.status, 200);
  assert.equal(rustShot.headers.get("content-type"), "image/png");
  assert.deepEqual(Buffer.from(await rustShot.arrayBuffer()), expectedShot);
  assert.deepEqual(await request(rust.url, step), expectedStep);
  assert.deepEqual(await request(rust.url, missingShot), expectedMissing);
  const deniedHeaders = { origin: "https://fixture.invalid", "sec-fetch-site": "cross-site" };
  assert.equal((await request(rust.url, active, { headers: deniedHeaders })).status, 403);
  await waitForExit(rust.child, { signal: "SIGTERM" });

  const oversizedDb = new DatabaseSync(join(oracle.info.dataDir, "messages.db"));
  try {
    oversizedDb.prepare("UPDATE messages SET json = json_set(json, '$.text', ?) WHERE thread_id = ? AND id = ?")
      .run("x".repeat(1024 * 1024), seed.firstTask, "seed-line-40");
  } finally {
    oversizedDb.close();
  }
  const bounded = await rustFixture(t, oracle.info.dataDir, owner);
  rustChildren.push(bounded.child);
  assert.deepEqual(await request(bounded.url, `${branch}?limit=1&around=seed-line-40`), {
    status: 500, body: { error: "couldn't read that conversation" },
  });
  assert.deepEqual(await request(bounded.url, active), expected[0]);
  await waitForExit(bounded.child, { signal: "SIGTERM" });
});

test("Rust refuses Claude permission requests before interactive approval is available", { skip: process.platform === "win32", timeout: 35_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-claude-permission-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const ask = { tool_name: "Bash", input: { command: "echo fixture-approval" } };
  const reply = "A reply after the permission was denied";
  const env = { FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify([reply]) };
  const nodeLog = join(root, "node-permissions.jsonl");
  const node = await nodeFixture(t, root, owner, {
    ...env, FAKE_CLAUDE_PERMISSION_ASKS: JSON.stringify([ask]), FAKE_CLAUDE_PERMISSION_LOG: nodeLog,
  });
  const post = (base, route, body) => request(base, `/api/bots/${seed.bot}/${route}`, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify({ threadId: seed.active, ...body }),
  });
  const send = (base) => post(base, "messages", { text: "Ask before using a tool", sendId: randomUUID() });
  const readLog = async (path) => (await readFile(path, "utf8")).trim().split("\n").map(JSON.parse);
  const events = await openSse(node.info.url + "/api/events?frames=thread");
  try {
    assert.equal((await send(node.info.url)).status, 202);
    const frame = await events.until((frame) => frame.kind === "message" && frame.message?.card?.tool === ask.tool_name, 4_000);
    assert.ok(frame.message.card.requestId);
    const denied = await post(node.info.url, "respond", { requestId: frame.message.card.requestId, behavior: "deny" });
    assert.equal(denied.status, 200, JSON.stringify(denied.body));
    await events.until((frame) => frame.kind === "message" && frame.message?.text === reply, 4_000);
  } finally {
    events.close();
  }
  const [reference] = await readLog(nodeLog);
  assert.equal(reference.answer.behavior, "deny");

  await writeFile(join(root, "environment-id"), randomUUID());
  rust = await rustFixture(t, root, owner, {
    ...env, OMB_CONTRACT_ENGINE_NODE: process.execPath,
    FAKE_CLAUDE_PERMISSION_ASKS: JSON.stringify([ask, { server: "fixture", tool: "read", input: {} }]),
  });
  assert.equal((await send(rust.url)).status, 202);
  const rustLog = join(root, "fixture-engine-permissions.jsonl");
  const [denied] = await readLog(rustLog);
  assert.equal(denied.tool, reference.tool);
  assert.equal(denied.answer.behavior, reference.answer.behavior);
  assert.equal(denied.answer.updatedInput, undefined);
  const controlFrames = await readLog(join(root, "fixture-engine-control.jsonl"));
  assert.equal(controlFrames.length, 3);
  assert.ok(controlFrames.every((frame) => frame.type === "control_response" && typeof frame.response.request_id === "string"));
  assert.equal(new Set(controlFrames.map((frame) => frame.response.request_id)).size, 3);
  assert.deepEqual(controlFrames.map((frame) => [frame.response.subtype, frame.response.error]), [
    ["success", undefined], ["error", "unsupported engine control request"], ["error", "unsupported engine control request"],
  ]);
  const page = await request(rust.url, `/api/threads/${seed.active}/messages`);
  assert.equal(page.status, 200);
  assert.equal(page.body.messages.filter((row) => row.text === reply).length, 1);
});

test("decision history reads Node journals, keeps the newest rows in storage order, and denies remote readers", {
  skip: process.platform === "win32", timeout: 30_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-decision-read-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  const folder = join(root, "decisions");
  await writeFile(join(root, "environment-id"), randomUUID());
  await writeFile(join(root, "config.json"), JSON.stringify({ decisions: { retentionDays: 365 } }));
  const row = (id) => ({
    at: "2026-08-02T00:00:00.000Z", threadId: seed.active,
    decision: "user-denied", source: "user", requestId: String(id), futureField: { saved: true },
  });
  const legacyFiles = ["decisions.ndjson.1", "decisions.ndjson"];
  const lines = (rows) => rows.map((entry) => JSON.stringify(entry)).join("\n");
  const fakeSecret = "sk-live-abcdefghijklmnop1234";
  await mkdir(folder);
  await writeFile(join(root, legacyFiles[0]), lines([row("oldest")]));
  await writeFile(join(root, legacyFiles[1]), lines([{
    ...row("older"), botName: "=Fixture Bot", tool: "one,\"two\"", summary: `first\nexport STRIPE_API_KEY=${fakeSecret}`,
    actor: { kind: "session", label: "Fixture Owner", email: "fixture@example.test" }, unattended: true, via: "call",
    summaryParams: { password: "«redacted chars»", options: [{ name: "api_key", value: "fixture-opaque-value" }] },
  }]));
  await writeFile(join(folder, "2026-08.ndjson"), lines([
    { ...row("monthly"), at: "2026-08-02T16:59:59.999-07:00", actor: { kind: "worker" }, via: "reaction" },
    { ...row("out-of-range"), at: "2026-08-03T00:00:00.000Z" },
    { ...row("bad"), source: false },
    ...["+", "-", "@", "\t", "\r"].map((prefix, i) => ({ ...row(`formula-${i}`), rule: `${prefix}Fixture` })),
  ]) + "\n{torn\n");
  await writeFile(join(folder, "2026-09.ndjson"), lines(Array.from({ length: 205 }, (_, i) => row(i))));
  await writeFile(join(folder, "draft.ndjson"), lines([row("ignored")]));
  const activityFolder = join(root, "admin-activity");
  await mkdir(activityFolder);
  const event = (category, action, actor, details = {}) => ({ at: row(0).at, category, action, actor, ...details });
  await writeFile(join(activityFolder, "2026-08.ndjson"), lines([
    event("config", "config.update", { kind: "cli" }, {
      changed: ["services.token", "model"], before: { "services.token": "[hidden]", model: "first" },
      after: { "services.token": "[hidden]", model: "second" },
    }),
    event("bot-api", "bot-api.on", { kind: "loopback" }, { target: { kind: "bot", name: "Fixture", id: seed.bot } }),
    event("bot-api", "broken", "invalid actor"),
  ]) + "\n{torn\n");
  const node = await nodeFixture(t, root, owner, {}, (config, dir) => {
    config.decisions = { retentionDays: 365 };
    cpSync(folder, join(dir, "decisions"), { recursive: true });
    cpSync(activityFolder, join(dir, "admin-activity"), { recursive: true });
    for (const file of legacyFiles) copyFileSync(join(root, file), join(dir, file));
  });
  rust = await rustFixture(t, root, owner, {}, companionToken, productionJournal);
  const path = "/api/decisions";
  for (const query of ["", "?limit=999", "?limit=0x10", "?limit=1e0", "?limit=1&limit=0",
    "?limit=0", "?limit=", "?limit=-1", "?limit=1.5", "?limit=NaN", "?limit=Infinity"]) {
    const headers = { [tokenHeader]: owner };
    assert.deepEqual(await request(rust.url, path + query, { headers }), await request(node.info.url, path + query, { headers }), query);
  }
  assert.equal((await request(rust.url, path)).body.decisions.length, 200);
  assert.equal((await request(rust.url, path, { headers: { "sec-fetch-site": "same-origin" } })).status, 401);
  const desktop = await fetch(rust.url + path, {
    headers: { "sec-fetch-site": "same-origin", [tokenHeader]: owner }, signal: AbortSignal.timeout(5_000),
  });
  assert.equal(desktop.status, 200);
  assert.match(desktop.headers.get("cache-control"), /\bno-store\b/);
  assert.equal((await desktop.json()).decisions.length, 200);
  assert.equal((await request(rust.url, path, { headers: { origin: "https://outside.test" } })).status, 403);
  const paired = await request(rust.url, path, { headers: {
    "x-openmausbot-companion": "1", "x-openmausbot-companion-device": "phone", "x-openmausbot-companion-auth": companionToken,
  } });
  assert.ok([403, 404].includes(paired.status));
  assert.equal(paired.body.decisions, undefined);
  const csv = async (base, query, headers = { [tokenHeader]: owner }, route = path + ".csv") => {
    const res = await fetch(base + route + query, { headers, signal: AbortSignal.timeout(5_000) });
    const body = await res.text();
    return { status: res.status, type: res.headers.get("content-type"), disposition: res.headers.get("content-disposition"),
      cache: res.headers.get("cache-control"), body: !res.ok && body ? JSON.parse(body) : body };
  };
  const day = "?from=2026-08-02&to=2026-08-02";
  const exported = await csv(rust.url, day);
  assert.equal(exported.status, 200);
  assert.deepEqual({ ...exported, cache: "no-store" }, await csv(node.info.url, day));
  assert.match(exported.cache, /\bno-store\b/);
  assert.match(exported.body, /'=Fixture Bot/);
  for (const prefix of ["+", "-", "@", "\t", "\r"]) {
    assert.ok(exported.body.includes(`'${prefix}Fixture`), JSON.stringify(prefix));
  }
  assert.match(exported.body, /"one,""two"""/);
  assert.ok(exported.body.includes("Local service (by reaction)"));
  assert.ok(exported.body.includes(`«redacted ${fakeSecret.length} chars»`));
  assert.ok(!exported.body.includes(fakeSecret));
  assert.ok(!exported.body.includes("out-of-range"));
  for (const query of ["", "?from=&to=", "?from=2026-02-29", "?from=2028-02-29&to=2028-02-29",
    "?from=2026-01-01&to=2027-01-03",
    "?from=2026-08-03&to=2026-08-02", "?from=2026-8-2&to=2026-08-02"]) {
    const compare = ({ cache: _cache, ...page }) => page;
    assert.deepEqual(compare(await csv(rust.url, query)), compare(await csv(node.info.url, query)), query);
  }
  assert.equal((await csv(rust.url, day, { "sec-fetch-site": "same-origin" })).status, 401);
  assert.equal((await csv(rust.url, day, {
    "x-openmausbot-companion": "1", "x-openmausbot-companion-device": "phone", "x-openmausbot-companion-auth": companionToken,
  })).status, 403);
  const activityPath = "/api/admin-activity" + day;
  const getActivity = (base, suffix = "", headers = { [tokenHeader]: owner }) => request(base, activityPath + suffix, { headers });
  for (const suffix of ["", "&what=decisions", "&what=approvals", "&what=config", "&what=bot-api", "&what=everything",
    "&who=COMMAND", "&who=This+computer&limit=1", "&who=fixture%40example.test", "&limit=-1", "&limit=0x1"]) {
    const expected = await getActivity(node.info.url, suffix);
    const actual = await getActivity(rust.url, suffix);
    assert.deepEqual(actual, expected, suffix);
  }
  const activityPage = await getActivity(rust.url);
  assert.equal(activityPage.body.retentionDays, 365);
  assert.ok(!JSON.stringify(activityPage).includes(fakeSecret));
  assert.ok(!JSON.stringify(activityPage).includes("fixture-opaque-value"));
  const activityCsv = (base, suffix = "", headers) => csv(base, day + suffix, headers, "/api/admin-activity.csv");
  for (const suffix of ["", "&what=config", "&what=approvals", "&what=decisions", "&who=COMMAND", "&limit=1", "&what=everything"]) {
    const { cache, ...actual } = await activityCsv(rust.url, suffix);
    const { cache: referenceCache, ...expected } = await activityCsv(node.info.url, suffix);
    assert.deepEqual(actual, expected, suffix);
    if (actual.status === 200) {
      assert.match(cache, /\bno-store\b/);
      assert.match(referenceCache, /\bno-store\b/);
      assert.ok(!actual.body.includes(fakeSecret));
      assert.ok(!actual.body.includes("fixture-opaque-value"));
    }
  }
  const configCsv = await activityCsv(rust.url, "&what=config");
  assert.equal(configCsv.disposition, 'attachment; filename="activity-2026-08-02-2026-08-02.csv"');
  assert.match(configCsv.body, /\{""services\.token"":""\[hidden\]"",""model"":""second""\}/);
  assert.equal((await activityCsv(rust.url, "", { "sec-fetch-site": "same-origin" })).status, 401);
  assert.equal((await activityCsv(rust.url, "", {
    "x-openmausbot-companion": "1", "x-openmausbot-companion-device": "phone", "x-openmausbot-companion-auth": companionToken,
  })).status, 403);
  const defaults = await request(rust.url, "/api/admin-activity");
  assert.equal(defaults.status, 200);
  const defaultTo = new Date(defaults.body.to);
  assert.equal(defaults.body.from, new Date(defaultTo - 29 * 86_400_000).toISOString().slice(0, 10) + "T00:00:00.000Z");
  assert.deepEqual(await request(rust.url, "/api/admin-activity?from=2026-02-30"),
    await request(node.info.url, "/api/admin-activity?from=2026-02-30"));
  assert.equal((await getActivity(rust.url, "", { "sec-fetch-site": "same-origin" })).status, 401);
  assert.equal((await getActivity(rust.url, "", {
    "x-openmausbot-companion": "1", "x-openmausbot-companion-device": "phone", "x-openmausbot-companion-auth": companionToken,
  })).status, 403);

  for (const base of [node.info.url, rust.url]) {
    const local = { origin: base, [tokenHeader]: owner, "content-type": "application/json" };
    const peer = { "x-forwarded-for": "192.0.2.42", "x-forwarded-proto": "https", "content-type": "application/json" };
    for (const scope of ["client", "admin"]) {
      const offer = await request(base, "/api/auth/pairing", { method: "POST", headers: local, body: JSON.stringify({ scopes: [scope] }) });
      assert.equal(offer.status, 200);
      const pairedSession = await request(base, "/api/auth/pair", {
        method: "POST", headers: peer, body: JSON.stringify({ code: offer.body.code, label: "Journal reader", cookie: false, attemptId: randomUUID() }),
      });
      assert.equal(pairedSession.status, 200);
      const headers = { ...peer, authorization: `Bearer ${pairedSession.body.token}` };
      for (const route of [path + "?limit=1", path + ".csv" + day, activityPath, "/api/admin-activity.csv" + day]) {
        const res = await fetch(base + route, { headers, signal: AbortSignal.timeout(5_000) });
        const text = await res.text();
        if (scope === "client") {
          assert.equal(res.status, 403, route);
          assert.equal(JSON.parse(text).errorKey, "serverError.auth.lacksScope");
        } else {
          assert.equal(res.status, 200, route);
        }
      }
      assert.equal((await request(base, `/api/auth/sessions/${pairedSession.body.session.id}`, { method: "DELETE", headers: local })).status, 200);
      assert.equal((await request(base, path, { headers })).status, 401);
    }
  }

  const outside = join(root, "unrelated.ndjson");
  await writeFile(outside, lines([row("unrelated-private-record")]), { mode: 0o600 });
  await symlink(outside, join(folder, "2026-10.ndjson"));
  await link(outside, join(folder, "2026-11.ndjson"));
  const unrelatedAction = join(root, "unrelated-action.ndjson");
  await writeFile(unrelatedAction, lines([event("config", "unrelated-private-action", { kind: "cli" })]), { mode: 0o600 });
  await symlink(unrelatedAction, join(activityFolder, "2026-10.ndjson"));
  await link(unrelatedAction, join(activityFolder, "2026-11.ndjson"));
  const linkedRange = "?from=2026-08-01&to=2026-11-30";
  const allActivity = "/api/admin-activity" + linkedRange;
  assert.deepEqual(await request(rust.url, allActivity), await request(node.info.url, allActivity));
  assert.deepEqual(await csv(rust.url, linkedRange, undefined, "/api/admin-activity.csv"),
    { ...await csv(node.info.url, linkedRange, undefined, "/api/admin-activity.csv"), cache: "private, no-store" });
  const latest = await request(rust.url, path + "?limit=1");
  assert.deepEqual(latest, { status: 200, body: { decisions: [row(204)] } });
  const linkedExport = await csv(rust.url, linkedRange);
  assert.equal(linkedExport.status, 200);
  assert.equal(linkedExport.body, (await csv(node.info.url, linkedRange)).body);
  const huge = join(folder, "2026-12.ndjson");
  await writeFile(huge, "x".repeat(5 * 1024 * 1024) + "\n" + lines([row("after-huge")]));
  assert.deepEqual(await csv(rust.url, day), exported);
  assert.equal((await csv(rust.url, "?from=2026-08-01&to=2026-12-31")).status, 503);
  assert.equal((await csv(rust.url, "?from=2026-08-01&to=2026-12-31", undefined, "/api/admin-activity.csv")).status, 503);
  assert.deepEqual(await request(rust.url, path + "?limit=1"), { status: 200, body: { decisions: [row("after-huge")] } });
  assert.equal((await request(rust.url, path)).status, 503);
  await writeFile(huge, lines([{ ...row("oversized"), summary: "x".repeat(2 * 1024 * 1024) }]));
  assert.equal((await request(rust.url, path + "?limit=1")).status, 503);

});

test("journal retention expires whole UTC months and old legacy files on fixture startup", {
  skip: process.platform === "win32", timeout: 25_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-journal-retention-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  await writeFile(join(root, "config.json"), JSON.stringify({ decisions: { retentionDays: 365 } }));
  const now = new Date();
  const fileAt = (ago) => new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth() - ago, 1)).toISOString().slice(0, 7) + ".ndjson";
  const old = fileAt(3);
  const current = fileAt(0);
  const linked = fileAt(5);
  const hard = fileAt(6);
  const directoryName = fileAt(7);
  const unrelated = join(root, "unrelated.ndjson");
  await writeFile(unrelated, "unrelated bytes", { mode: 0o600 });
  const oldDate = new Date(now.getTime() - 90 * 86_400_000);
  await utimes(unrelated, oldDate, oldDate);
  for (const journal of ["decisions", "admin-activity"]) {
    const dir = join(root, journal);
    await mkdir(dir);
    for (const name of [old, current, "2026-00.ndjson", "notes.txt"]) {
      await writeFile(join(dir, name), name, { mode: 0o600 });
    }
    await symlink(unrelated, join(dir, linked));
    await link(unrelated, join(dir, hard));
    await mkdir(join(dir, directoryName));
  }
  const legacy = join(root, "decisions.ndjson.1");
  await writeFile(legacy, "old legacy");
  await utimes(legacy, oldDate, oldDate);
  await writeFile(join(root, "decisions.ndjson"), "new legacy");
  const owner = randomBytes(32).toString("base64url");
  const env = { OMB_DECISION_RETENTION_DAYS: "\uFEFF0x1e\u00a0" };
  const reference = await nodeFixture(t, root, owner, {}, (config, directory) => {
    config.decisions = { retentionDays: 30 };
    for (const journal of ["decisions", "admin-activity"]) {
      cpSync(join(root, journal), join(directory, journal), { recursive: true, filter: (source) => {
        return source === join(root, journal) || [old, current, "notes.txt"].some((name) => source === join(root, journal, name));
      } });
    }
  });
  await waitFor(async () => {
    const journals = await Promise.all(["decisions", "admin-activity"].map((kind) => readdir(join(reference.info.dataDir, kind))));
    return journals.every((names) => !names.includes(old) && names.includes(current) && names.includes("notes.txt"));
  });
  rust = await rustFixture(t, root, owner, env, undefined, productionJournal);
  for (const journal of ["decisions", "admin-activity"]) {
    const dir = join(root, journal);
    await assert.rejects(access(join(dir, old)), { code: "ENOENT" });
    for (const name of [current, "2026-00.ndjson", "notes.txt"]) {
      assert.equal(await readFile(join(dir, name), "utf8"), name);
    }
    assert.equal(await readlink(join(dir, linked)), unrelated);
    assert.equal(await readFile(join(dir, hard), "utf8"), "unrelated bytes");
    assert.equal((await stat(join(dir, directoryName))).isDirectory(), true);
  }
  await assert.rejects(access(legacy), { code: "ENOENT" });
  assert.equal(await readFile(join(root, "decisions.ndjson"), "utf8"), "new legacy");
  assert.equal(await readFile(unrelated, "utf8"), "unrelated bytes");
  assert.equal((await request(rust.url, "/api/admin-activity")).body.retentionDays, 30);
  if (productionJournal) {
    await waitForExit(rust.child, { signal: "SIGTERM" });
    const retained = join(root, "admin-activity", fileAt(18));
    await writeFile(retained, "history with unknown retention policy");
    await writeFile(join(root, "config.json"), "{invalid json");
    rust = await rustFixture(t, root, owner, {}, undefined, productionJournal);
    assert.equal((await request(rust.url, "/api/admin-activity")).status, 503);
    assert.equal(await readFile(retained, "utf8"), "history with unknown retention policy");
    return;
  }
  const late = join(root, "admin-activity", old);
  await writeFile(late, "imported old event", { mode: 0o600 });
  const update = (path, method, body) => request(rust.url, `/api/bots/${seed.bot}/bot-api${path}`, {
    method, headers: { [tokenHeader]: owner, "content-type": "application/json" }, body,
  });
  assert.equal((await update("", "POST", '{"enabled":true}')).status, 200);
  await assert.rejects(access(late), { code: "ENOENT" });
  await writeFile(late, "another imported old event", { mode: 0o600 });
  assert.equal((await update("/new-key", "POST")).status, 200);
  assert.equal(await readFile(late, "utf8"), "another imported old event");
});

test("owner approval reaches the exact Claude turn once, and Stop closes its card", { skip: process.platform === "win32", timeout: 35_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-claude-approval-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  await writeFile(join(root, "environment-id"), randomUUID());
  const ask = { tool_name: "Bash", input: { command: "echo fixture-approval" } };
  const reply = "The reply after single-use tool permission";
  const env = { FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify([reply]) };
  const nodeLog = join(root, "reference-approval.jsonl");
  const node = await nodeFixture(t, root, owner, {
    ...env, FAKE_CLAUDE_PERMISSION_ASKS: JSON.stringify([ask]), FAKE_CLAUDE_PERMISSION_LOG: nodeLog,
  });
  rust = await rustFixture(t, root, owner, {
    ...env, OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_APPROVAL: "1",
    FAKE_CLAUDE_PERMISSION_ASKS: JSON.stringify([ask, { ...ask, input: { command: "echo other-fixture-input" } }]),
  });
  const post = (base, path, body, token = owner) => request(base, path, {
    method: "POST", headers: { origin: base, [tokenHeader]: token, "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const send = (base) => post(base, `/api/bots/${seed.bot}/messages`, {
    threadId: seed.active, text: "Request the fixture permission", sendId: randomUUID(),
  });
  const replyPath = `/api/threads/${seed.active}/respond`;
  const allow = (base, id) => post(base, replyPath, { requestId: id, behavior: "allow" });
  const opened = (stream, excluded = []) => stream.until((frame) => frame.kind === "message"
    && frame.threadId === seed.active && frame.message?.card?.tool === ask.tool_name
    && !excluded.includes(frame.message.id), 4_000);
  const patched = (stream, id) => stream.until((frame) => frame.kind === "message.patch"
    && frame.threadId === seed.active && frame.message?.id === id && frame.message.card?.answered, 4_000);
  const completed = (stream) => stream.until((frame) => frame.kind === "runtime"
    && frame.event?.threadId === seed.active && frame.event.type === "turn.completed", 4_000);
  const allowed = { status: 200, body: { ok: true, outcome: "allowed-once" } };
  const unavailable = { status: 200, body: { ok: true, outcome: "unavailable" } };
  const nodeEvents = await openSse(node.info.url + "/api/events?frames=thread");
  let nodeRequestId;
  try {
    assert.equal((await send(node.info.url)).status, 202);
    const { message } = await opened(nodeEvents);
    nodeRequestId = message.card.requestId;
    assert.deepEqual(await allow(node.info.url, message.card.requestId), allowed);
    const { message: patch } = await patched(nodeEvents, message.id);
    assert.equal(patch.card.answered, "allow");
    await nodeEvents.until((frame) => frame.kind === "message" && frame.message?.text === reply, 4_000);
  } finally {
    nodeEvents.close();
  }
  const audit = (base) => request(base, "/api/decisions", { headers: { [tokenHeader]: owner } });
  const nodeDecision = await waitFor(async () => {
    const page = await audit(node.info.url);
    assert.equal(page.status, 200);
    const rows = page.body.decisions.filter((row) => row.requestId === nodeRequestId);
    return rows.length === 2 ? rows : undefined;
  });
  const rustEvents = await openSse(rust.url + "/api/events?frames=thread");
  try {
    assert.equal((await send(rust.url)).status, 202);
    const { message } = await opened(rustEvents);
    const id = message.card.requestId;
    const verdict = { requestId: id, behavior: "allow" };
    assert.equal((await post(rust.url, replyPath, verdict, "")).status, 403);
    assert.deepEqual(await post(rust.url, `/api/threads/${seed.firstTask}/respond`, verdict), unavailable);
    assert.equal((await post(rust.url, replyPath, { ...verdict, always: true })).status, 403);
    const decisions = await Promise.all([
      allow(rust.url, id),
      post(rust.url, `/api/bots/${seed.bot}/respond`, { ...verdict, threadId: seed.active }),
    ]);
    assert.equal(decisions.filter((response) => response.body.outcome === "allowed-once").length, 1);
    assert.ok(decisions.every((response) => response.status === 200));
    assert.equal(decisions.filter((response) => response.body.outcome === "unavailable").length, 1);
    assert.equal((await patched(rustEvents, message.id)).message.card.answered, "allow");
    assert.equal((await completed(rustEvents)).event.ok, true);

    const readLog = async (path) => (await readFile(path, "utf8")).trim().split("\n").map(JSON.parse);
    const reference = await readLog(nodeLog);
    const responses = await readLog(join(root, "fixture-engine-permissions.jsonl"));
    const normalize = ({ tool, answer: { toolUseID, ...result } }) => {
      assert.match(toolUseID, /^toolu_fake_\d+_1$/);
      return { tool, result };
    };
    assert.deepEqual(normalize(responses[0]), normalize(reference[0]));
    assert.equal(responses[1].answer.behavior, "deny");
    assert.equal(responses[1].answer.updatedInput, undefined);

    assert.equal((await send(rust.url)).status, 202);
    const { message: stopped } = await opened(rustEvents, [message.id]);
    assert.deepEqual(await allow(rust.url, id), unavailable);
    assert.equal((await post(rust.url, `/api/bots/${seed.bot}/interrupt`, { threadId: seed.active })).status, 200);
    const { message: closed } = await patched(rustEvents, stopped.id);
    assert.equal(closed.card.answered, "deny");
    assert.equal(closed.card.dismissed, true);
    assert.deepEqual(await allow(rust.url, stopped.card.requestId), unavailable);
    assert.equal((await readLog(join(root, "fixture-engine-permissions.jsonl"))).length, 2);

    assert.equal((await send(rust.url)).status, 202);
    const { message: rejected } = await opened(rustEvents, [message.id, stopped.id]);
    assert.deepEqual(await post(rust.url, replyPath, { requestId: rejected.card.requestId, behavior: "deny" }), {
      status: 200, body: { ok: true, outcome: "rejected" },
    });
    const deniedCard = (await patched(rustEvents, rejected.id)).message.card;
    assert.equal(deniedCard.answered, "deny");
    assert.equal(deniedCard.dismissed, false);
    const completedAfterRefusal = await rustEvents.until((frame) => frame.kind === "message"
      && frame.threadId === seed.active && frame.message?.text === reply && frame.message.parentId === rejected.id, 4_000);
    assert.ok(completedAfterRefusal.message.id);
    const [,, refused] = await readLog(join(root, "fixture-engine-permissions.jsonl"));
    assert.equal(refused.answer.behavior, "deny");

    const journal = join(root, "decisions");
    const parked = join(root, "parked-decisions");
    const other = join(root, "unrelated-directory");
    await mkdir(other);
    await rename(journal, parked);
    await symlink(other, journal);
    try {
      assert.equal((await send(rust.url)).status, 202);
      const { message: unlogged } = await opened(rustEvents, [message.id, stopped.id, rejected.id]);
      assert.deepEqual(await allow(rust.url, unlogged.card.requestId), allowed);
      assert.equal((await patched(rustEvents, unlogged.id)).message.card.answered, "allow");
      assert.equal((await rustEvents.until((frame) => frame.kind === "runtime"
        && frame.event?.threadId === seed.active && frame.event.turnId === unlogged.turnId
        && frame.event.type === "turn.completed", 4_000)).event.ok, true);
      assert.deepEqual(await readdir(other), []);
    } finally {
      await unlink(journal);
      await rename(parked, journal);
    }

    await waitForExit(rust.child, { signal: "SIGTERM" });
    const db = new DatabaseSync(join(root, "messages.db"));
    try {
      db.prepare("UPDATE messages SET json = json_remove(json, '$.card.answered', '$.card.dismissed') WHERE thread_id = ? AND id = ?")
        .run(seed.active, stopped.id);
    } finally {
      db.close();
    }
    rust = await rustFixture(t, root, owner);
    const history = await request(rust.url, `/api/threads/${seed.active}/messages`);
    const card = (id) => history.body.messages.find((row) => row.id === id).card;
    assert.equal(card(message.id).answered, "allow");
    assert.equal(card(stopped.id).answered, "deny");
    assert.equal(card(stopped.id).dismissed, true);
    const localDecisions = await audit(rust.url);
    await waitForExit(rust.child, { signal: "SIGTERM" });
    const switched = await nodeFixture(t, root, owner, env, (_config, dir) => {
      cpSync(join(root, "decisions"), join(dir, "decisions"), { recursive: true });
    });
    const rustDecisions = await audit(switched.info.url);
    assert.deepEqual(localDecisions, rustDecisions);
    assert.equal(rustDecisions.status, 200);
    assert.deepEqual(rustDecisions.body.decisions.map((row) => [row.requestId, row.decision]), [
      [id, "card-shown"], [id, "user-approved"],
      [stopped.card.requestId, "card-shown"],
      [rejected.card.requestId, "card-shown"], [rejected.card.requestId, "user-denied"],
    ]);
    const shape = ({ at, requestId: _requestId, summary, ...row }) => {
      assert.match(at, /^\d{4}-\d{2}-\d{2}T\d\d:\d\d:\d\d\.\d{3}Z$/);
      assert.ok(summary.endsWith(ask.input.command));
      return { ...row, summary };
    };
    assert.deepEqual(rustDecisions.body.decisions.slice(0, 2).map(shape), nodeDecision.map(shape));
    for (const month of await readdir(join(root, "decisions"))) {
      const file = join(root, "decisions", month);
      assert.equal((await stat(file)).mode & 0o777, 0o600);
      assert.ok(!(await readFile(file, "utf8")).includes("other-fixture-input"));
    }
    const afterSwitch = await openSse(switched.info.url + "/api/events?frames=thread");
    try {
      const page = await request(switched.info.url, `/api/threads/${seed.active}/messages`);
      for (const id of [message.id, rejected.id, stopped.id]) {
        assert.deepEqual(page.body.messages.find((row) => row.id === id)?.card, card(id));
      }
      assert.equal((await send(switched.info.url)).status, 202);
      await afterSwitch.until((frame) => frame.kind === "message" && frame.threadId === seed.active
        && frame.message?.role === "bot" && frame.message.text === reply, 4_000);
    } finally {
      afterSwitch.close();
    }
  } finally {
    rustEvents.close();
  }
});

test("Rust persists a multipart desktop reply and Node can replay its receipt", { skip: process.platform === "win32", timeout: 60_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-chat-"));
  const rustChildren = [];
  t.after(async () => {
    for (const child of rustChildren) await waitForExit(child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const replies = ["Plain fixture answer", "A distinct second answer"];
  const cancelledSend = randomUUID();
  const rustEnv = { OMB_CONTRACT_ENGINE_NODE: process.execPath, FAKE_CLAUDE_REPLIES: JSON.stringify([replies]) };
  const db = new DatabaseSync(join(root, "messages.db"));
  try {
    db.prepare(`INSERT INTO chat_followups(id, kind, owner_id, thread_id, send_id, status, payload)
      VALUES (?, 'bot', ?, ?, ?, 'cancelled', '{"text":""}')`).run(randomUUID(), seed.bot, seed.active, cancelledSend);
    db.exec(`CREATE TRIGGER fixture_reject_reply BEFORE INSERT ON messages
      WHEN NEW.text = 'A distinct second answer' AND EXISTS (SELECT 1 FROM messages WHERE thread_id = NEW.thread_id
        AND id = json_extract(NEW.json, '$.requestMessageId') AND text = 'SQLite must reject this turn')
      BEGIN SELECT RAISE(ABORT, 'fixture rejected reply'); END`);
  } finally {
    db.close();
  }
  const oracle = await nodeFixture(t, root, owner, {
    FAKE_CLAUDE_MODE: "happy", FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_REPLIES: JSON.stringify([replies]),
  });
  const rust = await rustFixture(t, root, owner, rustEnv);
  rustChildren.push(rust.child);
  const post = (base, body, token = owner) => request(base, `/api/bots/${seed.bot}/messages`, {
    method: "POST", headers: { origin: base, [tokenHeader]: token, "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const transcript = `/api/threads/${seed.active}/messages`;
  const snapshot = await request(rust.url, snapshotPath);
  const before = await request(rust.url, transcript);
  const cursor = snapshot.body.cursor;
  const stream = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => stream.close());
  await stream.until((frame) => frame.kind === "hello");
  const message = { threadId: seed.active, text: "  Fixture chat 猫のごはん  ", sendId: randomUUID() };
  const cancelled = { ...message, sendId: cancelledSend };
  const refused = await post(oracle.info.url, cancelled);
  assert.equal(refused.status, 409);
  assert.deepEqual(await post(rust.url, cancelled), refused);
  assert.equal((await post(rust.url, message, "")).status, 403);
  assert.equal((await post(rust.url, { ...message, threadId: randomUUID() })).status, 404);
  assert.equal((await post(rust.url, { ...message, text: "SQLite must reject this turn" })).status, 500);
  assert.deepEqual(await request(rust.url, transcript), before);
  assert.deepEqual(await request(rust.url, snapshotPath), snapshot);

  const oracleEvents = await openSse(oracle.info.url + "/api/events?frames=thread");
  t.after(() => oracleEvents.close());
  const expected = await post(oracle.info.url, message);
  assert.equal(expected.status, 202);
  const nodeReply = await oracleEvents.until((frame) => frame.kind === "message" && frame.message?.text === replies.at(-1));
  const nodeUnread = await oracleEvents.until((frame) => frame.kind === "bot" && frame.seq > nodeReply.seq &&
    frame.bot?.busy === false && frame.bot.tasks?.some((task) => task.threadId === seed.active && task.unread === true));
  const nodePage = await request(oracle.info.url, transcript);
  const expectedReplies = nodePage.body.messages.filter((row) => replies.includes(row.text));
  assert.deepEqual(expectedReplies.map((row) => row.text), replies);

  const [sent, duplicate] = await Promise.all([post(rust.url, message), post(rust.url, message)]);
  assert.equal(sent.status, 202);
  assert.deepEqual(duplicate, sent);
  assert.deepEqual(sent.body, {
    ...expected.body,
    message: { ...expected.body.message, id: sent.body.message.id, at: sent.body.message.at },
  });
  const userEvent = await stream.until((frame) => frame.kind === "message" && frame.message?.id === sent.body.message.id);
  assert.deepEqual(userEvent.message, sent.body.message);
  let previous = userEvent;
  const replyEvents = [];
  for (const expectedReply of expectedReplies) {
    const frame = await stream.until((frame) => frame.kind === "message" && frame.message?.text === expectedReply.text, 2_000);
    assert.equal(frame.seq, previous.seq + 1);
    const actual = frame.message;
    const expected = {
      ...expectedReply, id: actual.id, at: actual.at, itemId: actual.itemId, turnId: actual.turnId,
      parentId: previous.message.id, requestMessageId: sent.body.message.id,
    };
    if (Object.hasOwn(expected, "turnCompletedAt")) {
      assert.equal(typeof actual.turnCompletedAt, "number");
      expected.turnCompletedAt = actual.turnCompletedAt;
    }
    assert.deepEqual(actual, expected);
    if (previous !== userEvent) assert.equal(actual.turnId, previous.message.turnId);
    assert.notEqual(actual.itemId, previous.message.itemId);
    replyEvents.push(frame);
    previous = frame;
  }
  const replyEvent = replyEvents.at(-1);
  const page = await request(rust.url, transcript);
  assert.deepEqual(page.body.messages.slice(-3), [userEvent, ...replyEvents].map((frame) => frame.message));
  assert.equal(page.body.activeLeafId, replyEvent.message.id);
  const readState = await stream.until((frame) => frame.kind === "bot" && frame.seq > replyEvent.seq &&
    frame.bot?.tasks?.some((task) => task.threadId === seed.active && task.unread === true));
  assert.equal(readState.seq, replyEvent.seq + 1);
  assert.equal(readState.bot.unread, nodeUnread.bot.unread);
  const latest = await request(rust.url, snapshotPath);
  assert.deepEqual(latest.body.bots[0].messages, page.body.messages);
  assert.equal(latest.body.cursor, `${cursor.split(":")[0]}:${readState.seq}`);
  assert.equal(latest.body.bots[0].unread, readState.bot.unread);
  assert.equal((await post(rust.url, { ...message, text: "Changed while retrying" })).status, 409);
  const stop = (base, body) => request(base, `/api/bots/${seed.bot}/interrupt`, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  for (const body of [{}, { threadId: seed.firstTask }, { threadId: seed.active },
    { threadId: seed.firstTask, turnId: "turn-1" }, { threadId: "missing-task" },
    { threadId: "bad id" }, { turnId: "" }, { threadId: "bad id", turnId: "" }]) {
    assert.deepEqual(await stop(rust.url, body), await stop(oracle.info.url, body), JSON.stringify(body));
  }
  const cancel = (base, queue, body) => request(base, `/api/bots/${seed.bot}/queue/${queue}`, {
    method: "DELETE", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: body === undefined || typeof body === "string" ? body : JSON.stringify(body),
  });
  for (const [queue, body] of [["queue-1", {}], ["queue-1", { threadId: seed.firstTask }],
    ["queue-1", { threadId: "missing-task" }], ["queue-1", { threadId: "bad id" }],
    ["queue-1", undefined], ["queue-1", "{invalid}"]]) {
    assert.deepEqual(await cancel(rust.url, queue, body), await cancel(oracle.info.url, queue, body), `${queue} ${JSON.stringify(body)}`);
  }
  const missingBot = `/api/bots/missing-bot/queue/queue-1`;
  const cancelMissing = (base) => request(base, missingBot, {
    method: "DELETE", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: "{}",
  });
  assert.deepEqual(await cancelMissing(rust.url), await cancelMissing(oracle.info.url));
  const steer = (base, queue, body) => request(base, `/api/bots/${seed.bot}/queue/${queue}/steer`, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: body === undefined || typeof body === "string" ? body : JSON.stringify(body),
  });
  for (const [queue, body] of [["queue-1", {}], ["queue-1", { threadId: seed.firstTask }],
    ["queue-1", { threadId: "missing-task" }], ["queue-1", { threadId: "bad id" }],
    ["queue-1", undefined], ["queue-1", "{invalid}"]]) {
    assert.deepEqual(await steer(rust.url, queue, body), await steer(oracle.info.url, queue, body), `steer ${queue} ${JSON.stringify(body)}`);
  }
  const context = (base, body) => request(base, `/api/bots/${seed.bot}/context`, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: body === undefined || typeof body === "string" ? body : JSON.stringify(body),
  });
  for (const body of [{}, { threadId: seed.active }, { threadId: seed.firstTask },
    { threadId: "missing-task" }, { threadId: "bad id" }, undefined, "{invalid}"]) {
    assert.deepEqual(await context(rust.url, body), await context(oracle.info.url, body), `context ${JSON.stringify(body)}`);
  }
  for (const body of [{ threadId: seed.active }, { threadId: seed.active, text: 123 },
    { threadId: seed.active, text: "" }, { threadId: seed.active, text: null },
    { threadId: seed.active, text: "  " }]) {
    assert.deepEqual(await post(rust.url, body), await post(oracle.info.url, body), JSON.stringify(body));
  }
  const launches = join(root, "fixture-engine-launches.jsonl");
  assert.equal((await readFile(launches, "utf8")).trim().split("\n").length, 2);

  const replay = await openSse(rust.url + `/api/events?frames=thread&since=${encodeURIComponent(cursor)}`);
  t.after(() => replay.close());
  assert.equal((await replay.until((frame) => frame.kind === "hello")).resumed, true);
  assert.deepEqual(await replay.until((frame) => frame.kind === "message" && frame.seq === userEvent.seq), userEvent);
  for (const frame of replyEvents) {
    assert.deepEqual(await replay.until((replayed) => replayed.kind === "message" && replayed.seq === frame.seq), frame);
  }
  assert.deepEqual(await replay.until((frame) => frame.seq === readState.seq), readState);
  replay.close();
  stream.close();
  await waitForExit(rust.child, { signal: "SIGTERM" });

  const after = await rustFixture(t, root, owner, rustEnv);
  rustChildren.push(after.child);
  assert.deepEqual(await post(after.url, message), sent);
  assert.deepEqual(await request(after.url, transcript), page);
  assert.equal((await readFile(launches, "utf8")).trim().split("\n").length, 2);
  await waitForExit(after.child, { signal: "SIGTERM" });

  const rollback = await nodeFixture(t, root, owner);
  assert.deepEqual(await request(rollback.info.url, transcript), page);
  assert.deepEqual(await post(rollback.info.url, message), sent);
  assert.deepEqual(await request(rollback.info.url, transcript), page);

  const search = new DatabaseSync(join(root, "messages.db"), { readOnly: true });
  try {
    const row = search.prepare("SELECT search_text FROM messages WHERE thread_id = ? AND id = ?").get(seed.active, sent.body.message.id);
    assert.equal(row.search_text, "Fixture chat 猫\u200bの\u200bご\u200bは\u200bん");
  } finally {
    search.close();
  }
});

for (const partial of ["", "A visible reply before Stop."]) {
  test(partial ? "Stop preserves committed text and its digest" : "a pinned Stop settles only the named live turn", { skip: process.platform === "win32", timeout: 45_000 }, async (t) => {
    const root = await mkdtemp(join(tmpdir(), "omb-rust-stop-"));
    let rustChild;
    t.after(async () => {
      await waitForExit(rustChild, { signal: "SIGTERM" });
      await removeTempDir(root);
    });
    const seed = await store(root, "seed-http", randomUUID());
    const owner = randomBytes(32).toString("base64url");
    const release = join(root, "release-engine");
    const retained = "An answer the engine already committed.";
    const env = {
      FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_RELEASE: release,
      FAKE_CLAUDE_HANG_DELTA: partial, FAKE_CLAUDE_REPLIES: JSON.stringify([retained]),
    };
    const oracle = await nodeFixture(t, root, owner, env);
    const launches = join(root, "fixture-engine-launches.jsonl");
    const exercise = async (base, verifyEngineExit = false) => {
      const stream = await openSse(base + "/api/events?frames=thread");
      try {
        const write = (route, body, token = owner) => request(base, `/api/bots/${seed.bot}/${route}`, {
          method: "POST", headers: { origin: base, [tokenHeader]: token, "content-type": "application/json" },
          body: JSON.stringify(body),
        });
        const start = async (text, concurrentRetry = false) => {
          const sendId = randomUUID();
          const body = { threadId: seed.active, text, sendId };
          const initial = write("messages", body);
          const responses = await Promise.all(concurrentRetry ? [initial, write("messages", body)] : [initial]);
          const sent = responses.find((response) => response.body.message?.requestPending === undefined);
          assert.equal(sent?.status, 202);
          if (concurrentRetry) {
            const repeat = responses.find((response) => response !== sent);
            assert.deepEqual(repeat, {
              status: 202,
              body: { ...sent.body, message: { ...sent.body.message, requestPending: true } },
            });
          }
          const { event } = await stream.until((frame) => frame.kind === "runtime" && frame.event?.type === "turn.started"
            && frame.event.threadId === seed.active && (frame.event.turnId !== firstTurn));
          return { sent, event, sendId };
        };
        let firstTurn;
        const first = await start("Stop this request", true);
        firstTurn = first.event.turnId;
        const retryBody = { threadId: seed.active, text: "Stop this request", sendId: first.sendId };
        const retries = await Promise.all([
          write("messages", retryBody),
          write("messages", retryBody),
          write("messages", { ...retryBody, text: "Conflicting retry" }),
          write("messages", retryBody, ""),
        ]);
        for (const retry of retries.slice(0, 2)) {
          assert.deepEqual(retry, {
            status: 202,
            body: { ...first.sent.body, message: { ...first.sent.body.message, requestPending: true } },
          });
        }
        assert.deepEqual(retries[2], { status: 409, body: { error: "sendId already belongs to another message" } });
        assert.equal(retries[3].status, 403);
        let liveReply;
        if (partial) {
          const delta = await stream.until((frame) => frame.kind === "runtime" && frame.event?.type === "content.delta"
            && frame.event.turnId === firstTurn && frame.event.streamKind === "assistant_text"
            && frame.event.delta === partial, 3_000);
          assert.equal(delta.event.delta, partial);
          const livePage = await request(base, `/api/threads/${seed.active}/messages`);
          assert.equal(livePage.status, 200);
          liveReply = livePage.body.messages.find((row) => row.turnId === firstTurn && row.text === retained);
          assert.ok(liveReply, "engine-confirmed text is already readable before Stop");
          assert.equal(liveReply.turnTerminal, undefined);
          assert.equal(livePage.body.activeLeafId, liveReply.id);
          assert.ok(livePage.body.messages.every((row) => row.text !== partial));
        }
        const target = { threadId: seed.active, turnId: firstTurn };
        let enginePid;
        if (verifyEngineExit) {
          await waitFor(async () => {
            const log = await readFile(launches, "utf8").catch((error) => {
              if (error.code === "ENOENT") return "";
              throw error;
            });
            if (!log.endsWith("\n")) return false;
            enginePid = JSON.parse(log.trim()).pid;
            return Number.isInteger(enginePid);
          }, 2_000);
        }
        assert.deepEqual(await write("interrupt", { threadId: seed.firstTask, turnId: firstTurn }),
          { status: 200, body: { ok: true, outcome: "already-stopped" } });
        assert.equal((await write("interrupt", target, "")).status, 403);
        assert.deepEqual(await write("interrupt", target), { status: 200, body: { ok: true } });
        if (enginePid !== undefined) {
          await waitFor(() => {
            try {
              process.kill(enginePid, 0);
              return false;
            } catch (error) {
              if (error.code === "ESRCH") return true;
              throw error;
            }
          }, 2_000);
        }
        const stopped = await stream.until((frame) => frame.kind === "message"
          && frame.message?.turnId === firstTurn && frame.message?.tool?.name === "stopped: You stopped this.");
        const cancelled = await stream.until((frame) => frame.kind === "runtime" && frame.event?.type === "turn.completed"
          && frame.event.turnId === firstTurn);
        assert.equal(cancelled.event.ok, false);
        assert.equal(cancelled.event.stopReason, "interrupted");
        const digestFrame = await stream.until((frame) => frame.kind === "message"
          && frame.message?.kind === "digest" && frame.message.turnId === firstTurn);
        assert.ok(stopped.seq < digestFrame.seq);
        assert.ok(cancelled.seq < digestFrame.seq);
        assert.equal(digestFrame.message.turnSucceeded, false);
        const second = await start("Let this request finish");
        assert.deepEqual(await write("interrupt", target), { status: 200, body: { ok: true, outcome: "already-stopped" } });
        await writeFile(release, "release");
        await stream.until((frame) => frame.kind === "message" && frame.message?.turnId === second.event.turnId && frame.message?.text === "released");
        const completed = await stream.until((frame) => frame.kind === "runtime" && frame.event?.type === "turn.completed"
          && frame.event.turnId === second.event.turnId);
        assert.equal(completed.event.ok, true);
        assert.equal(completed.event.stopReason, "end_turn");
        const summary = await stream.until((frame) => frame.kind === "message"
          && frame.message?.kind === "digest" && frame.message.turnId === second.event.turnId);
        assert.ok(completed.seq < summary.seq);
        const page = await request(base, `/api/threads/${seed.active}/messages`);
        assert.equal(page.status, 200);
        const rows = page.body.messages;
        const firstRequests = rows.filter((row) => row.sendId === first.sendId);
        assert.equal(firstRequests.length, 1);
        const [stoppedUser] = firstRequests;
        assert.equal(stoppedUser.requestPending, true);
        assert.equal(stoppedUser.requestCancelled, true);
        assert.equal(stoppedUser.id, first.sent.body.message.id);
        if (partial) {
          const kept = rows.find((row) => row.kind === "text" && row.turnId === firstTurn);
          const digest = rows.find((row) => row.kind === "digest" && row.turnId === firstTurn);
          const keptFrame = await stream.until((frame) => frame.kind === "message" && frame.message?.id === kept.id);
          assert.ok(keptFrame.seq < stopped.seq);
          const patch = await stream.until((frame) => frame.kind === "message.patch"
            && frame.message?.id === liveReply.id && frame.message.turnTerminal === true
            && frame.message.turnSucceeded === false);
          assert.deepEqual(patch.message, kept);
          assert.equal(kept.id, liveReply.id);
          assert.equal(kept.text, retained);
          assert.equal(kept.parentId, stoppedUser.id);
          assert.equal(kept.requestMessageId, stoppedUser.id);
          assert.equal(kept.turnSucceeded, false);
          assert.equal(kept.turnTerminal, true);
          assert.equal(digest.requestMessageId, stoppedUser.id);
          assert.equal(stopped.message.parentId, kept.id);
          assert.equal(digest.parentId, stopped.message.id);
          assert.equal(digest.digest.reply, retained);
          assert.equal(digest.turnSucceeded, false);
          assert.ok(rows.every((row) => row.text !== partial));
        } else {
          assert.equal(stopped.message.parentId, stoppedUser.id);
          assert.equal(digestFrame.message.digest.reply, "");
        }
        assert.ok(rows.some((row) => row.id === stopped.message.id));
        assert.equal(rows.filter((row) => row.tool?.name === "stopped: You stopped this.").length, 1);
        const completedUser = rows.find((row) => row.sendId === second.sendId);
        assert.equal(completedUser.requestPending, false);
        assert.equal(completedUser.requestCancelled, undefined);
        const reply = rows.find((row) => row.turnId === second.event.turnId && row.text === "released");
        assert.equal(reply.requestMessageId, completedUser.id);
        assert.equal(reply.turnSucceeded, true);
        const digests = rows.filter((row) => row.kind === "digest" && row.turnId === second.event.turnId);
        assert.deepEqual(digests, [summary.message]);
        const [digest] = digests;
        assert.equal(digest.parentId, reply.id);
        assert.equal(digest.requestMessageId, completedUser.id);
        assert.equal(digest.turnSucceeded, true);
        assert.equal(page.body.activeLeafId, digest.id);
        assert.equal(digest.digest.turnId, second.event.turnId);
        assert.equal(digest.digest.threadId, seed.active);
        assert.equal(digest.digest.botId, seed.bot);
        assert.ok(Number.isSafeInteger(digest.digest.durationMs) && digest.digest.durationMs >= 0);
        const { text: digestText, digest: { reply: digestReply, usage, tools, toolCalls, memory, hookCoverage } } = digest;
        assert.deepEqual(usage, { input: 10, output: 5, costUsd: null });
        assert.equal(Date.parse(first.event.createdAt) > 0, true);
        const retry = await write("messages", { threadId: seed.active, text: "Stop this request", sendId: first.sendId });
        assert.equal(retry.status, 202);
        assert.deepEqual(retry.body.message, stoppedUser);
        return {
          normalized: {
            activity: stopped.message.tool, text: reply.text, provider: first.event.provider,
            digest: { digestText, digestReply, usage, tools, toolCalls, memory, hookCoverage },
            usage: completed.event.usage,
          },
          savedRows: rows.filter((row) => row.id === stoppedUser.id || row.turnId === firstTurn
            || row.id === completedUser.id || row.turnId === second.event.turnId),
        };
      } finally {
        stream.close();
      }
    };
    const node = await exercise(oracle.info.url);

    await unlink(release);
    await writeFile(join(root, "environment-id"), randomUUID());
    const rust = await rustFixture(t, root, owner, {
      FAKE_CLAUDE_RELEASE: release, OMB_CONTRACT_ENGINE_NODE: process.execPath,
      FAKE_CLAUDE_HANG_DELTA: partial, FAKE_CLAUDE_REPLIES: env.FAKE_CLAUDE_REPLIES,
    });
    rustChild = rust.child;
    const result = await exercise(rust.url, true);
    assert.deepEqual(result.normalized, node.normalized);
    await waitForExit(rust.child, { signal: "SIGTERM" });
    const rollback = await nodeFixture(t, root, owner);
    const page = await request(rollback.info.url, `/api/threads/${seed.active}/messages`);
    assert.equal(page.status, 200);
    const ids = new Set(result.savedRows.map((row) => row.id));
    assert.deepEqual(page.body.messages.filter((row) => ids.has(row.id)), result.savedRows);
  });
}

test("a committed live reply survives abrupt backend exit and receipt retry", { skip: process.platform === "win32", timeout: 45_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-live-crash-"));
  const children = [];
  const release = join(root, "release-engine");
  t.after(async () => {
    for (const child of children) await waitForExit(child, { signal: "SIGTERM" });
    await writeFile(release, "release");
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const committed = "This block is already saved.";
  const draft = "This draft has no completed block.";
  const env = {
    FAKE_CLAUDE_RELEASE: release, FAKE_CLAUDE_HANG_DELTA: draft,
    FAKE_CLAUDE_REPLIES: JSON.stringify([committed]), OMB_CONTRACT_ENGINE_NODE: process.execPath,
  };
  const rust = await rustFixture(t, root, owner, env);
  children.push(rust.child);
  const stream = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => stream.close());
  const body = { threadId: seed.active, text: "Keep the committed block", sendId: randomUUID() };
  const write = (base, route, payload) => request(base, `/api/bots/${seed.bot}/${route}`, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify(payload),
  });
  const sent = await write(rust.url, "messages", body);
  assert.equal(sent.status, 202);
  const saved = await stream.until((frame) => frame.kind === "message" && frame.message?.text === committed);
  const preview = await stream.until((frame) => frame.kind === "runtime" && frame.event?.delta === draft);
  assert.ok(saved.seq < preview.seq);
  const launches = join(root, "fixture-engine-launches.jsonl");
  const launched = await readFile(launches, "utf8");
  assert.equal(launched.trim().split("\n").length, 1);
  const { pid } = JSON.parse(launched);
  assert.ok(Number.isSafeInteger(pid) && pid > 1);
  await waitForExit(rust.child, { signal: "SIGKILL" });
  assert.equal(rust.child.signalCode, "SIGKILL");
  try {
    process.kill(pid, "SIGTERM");
  } catch (error) {
    if (error.code !== "ESRCH") throw error;
  }

  const restarted = await rustFixture(t, root, owner, env);
  children.push(restarted.child);
  const page = await request(restarted.url, `/api/threads/${seed.active}/messages`);
  assert.equal(page.status, 200);
  const storedUser = page.body.messages.find((row) => row.id === sent.body.message.id);
  assert.equal(storedUser.requestPending, true);
  assert.equal(storedUser.requestCancelled, undefined);
  assert.deepEqual(page.body.messages.at(-1), saved.message);
  assert.equal(saved.message.turnTerminal, undefined);
  assert.equal(page.body.activeLeafId, saved.message.id);
  assert.ok(page.body.messages.every((row) => row.text !== draft));

  assert.deepEqual(await write(restarted.url, "messages", body), {
    status: 202, body: { ...sent.body, message: storedUser },
  });
  assert.deepEqual(await write(restarted.url, "messages", {
    ...body, dataContext: { cardId: "c_1" },
  }), { status: 409, body: { error: "sendId already belongs to another message" } });
  assert.deepEqual(await write(restarted.url, "interrupt", { threadId: seed.active, turnId: saved.message.turnId }),
    { status: 200, body: { ok: true, outcome: "already-stopped" } });
  assert.equal(await readFile(launches, "utf8"), launched);
  await waitForExit(restarted.child, { signal: "SIGTERM" });
  const inspected = await store(root, "inspect-chat");
  assert.equal(inspected.active, seed.active);
  assert.deepEqual(inspected.messages, page.body.messages);
});

test("Rust restores and cancels a durable Node follow-up", { skip: process.platform === "win32", timeout: 45_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-queued-receipt-"));
  let rustChild;
  t.after(async () => {
    await waitForExit(rustChild, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const release = join(root, "release-engine");
  const env = { FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: release };
  const node = await nodeFixture(t, root, owner, env);
  const { url: reference, dataDir } = node.info;
  const headers = (base, token = owner) => ({
    origin: base, [tokenHeader]: token, "content-type": "application/json",
  });
  const botPath = `/api/bots/${seed.bot}`;
  const send = (base, body) => request(base, botPath + "/messages", {
    method: "POST", headers: headers(base), body: JSON.stringify(body),
  });
  const cancel = (base, id, threadId = seed.active, token = owner) => request(base, botPath + "/queue/" + id, {
    method: "DELETE", headers: headers(base, token), body: JSON.stringify({ threadId }),
  });
  const snapshot = (base) => request(base, snapshotPath, { headers: headers(base) });

  const stream = await openSse(reference + "/api/events?frames=thread");
  t.after(() => stream.close());
  assert.equal((await send(reference, { threadId: seed.active, text: "Hold the live turn" })).status, 202);
  await stream.until((frame) => frame.kind === "runtime" && frame.event?.type === "turn.started");
  const body = { threadId: seed.active, text: "Durable follow-up", followUp: "queue", sendId: randomUUID() };
  const queued = await send(reference, body);
  assert.equal(queued.status, 202);
  assert.equal(queued.body.queued, true);
  const queueId = queued.body.queueId;
  const nodeQueue = (await snapshot(reference)).body.botQueuedMessages;
  assert.deepEqual(nodeQueue, { [seed.active]: [{ queueId, text: body.text }] });
  assert.deepEqual(await send(reference, body), queued);
  const conflicting = { ...body, text: "Other content under the same ID" };
  const nodeConflict = await send(reference, conflicting);
  assert.equal(nodeConflict.status, 409);

  const source = new DatabaseSync(join(dataDir, "messages.db"), { readOnly: true });
  const destination = new DatabaseSync(join(root, "messages.db"));
  try {
    const row = source.prepare("SELECT * FROM chat_followups WHERE id = ?").get(queueId);
    assert.equal(row.status, "pending");
    destination.prepare("INSERT INTO chat_followups VALUES (?, ?, ?, ?, ?, ?, ?)")
      .run(row.id, row.kind, row.owner_id, row.thread_id, row.send_id, row.status, row.payload);
  } finally {
    source.close();
    destination.close();
  }
  const wrongThread = await cancel(reference, queueId, seed.firstTask);
  assert.equal(wrongThread.status, 404);
  const cancelled = await cancel(reference, queueId);
  assert.deepEqual(cancelled, { status: 200, body: { ok: true } });
  const nodeTombstone = await send(reference, body);
  assert.equal(nodeTombstone.status, 409);
  await node.close();
  stream.close();

  await writeFile(join(root, "environment-id"), randomUUID());
  const companionToken = randomBytes(32).toString("base64url");
  const companionHeaders = {
    "x-openmausbot-companion": "1",
    "x-openmausbot-companion-device": "test-device",
    "x-openmausbot-companion-auth": companionToken,
  };
  const rust = await rustFixture(t, root, owner, {
    OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "unused",
  }, companionToken);
  rustChild = rust.child;
  assert.deepEqual((await snapshot(rust.url)).body.botQueuedMessages, nodeQueue);
  const phoneSnapshot = await request(rust.url, snapshotPath, { headers: companionHeaders });
  assert.equal(phoneSnapshot.status, 200);
  assert.deepEqual(phoneSnapshot.body.botQueuedMessages, {});
  const companionSend = await request(rust.url, botPath + "/messages", {
    method: "POST", headers: { ...companionHeaders, "content-type": "application/json" }, body: JSON.stringify(body),
  });
  assert.equal(companionSend.status, 409);
  assert.equal(companionSend.body.queueId, undefined);
  assert.equal((await request(rust.url, botPath + "/queue/" + queueId, {
    method: "DELETE", headers: { ...companionHeaders, "content-type": "application/json" },
    body: JSON.stringify({ threadId: seed.active }),
  })).status, 403);
  assert.deepEqual(await send(rust.url, body), queued);
  assert.deepEqual(await send(rust.url, conflicting), nodeConflict);
  assert.deepEqual(await cancel(rust.url, queueId, seed.firstTask), wrongThread);
  assert.equal((await cancel(rust.url, queueId, seed.active, "")).status, 403);
  const events = await openSse(rust.url + "/api/events?frames=thread");
  t.after(() => events.close());
  const competing = await Promise.all([cancel(rust.url, queueId), cancel(rust.url, queueId)]);
  assert.deepEqual(competing.map((result) => result.status).sort(), [200, 404]);
  assert.deepEqual(competing.find((result) => result.status === 200), cancelled);
  assert.deepEqual((await events.until((frame) => frame.kind === "bot.queued")).queues, {});
  assert.deepEqual((await snapshot(rust.url)).body.botQueuedMessages, {});
  assert.deepEqual(await send(rust.url, body), nodeTombstone);
  events.close();
  await waitForExit(rust.child, { signal: "SIGTERM" });

  const rb = await nodeFixture(t, root, owner);
  assert.deepEqual(await send(rb.info.url, body), nodeTombstone);
  assert.deepEqual((await snapshot(rb.info.url)).body.botQueuedMessages, {});
  const reopened = new DatabaseSync(join(root, "messages.db"), { readOnly: true });
  try {
    const row = reopened.prepare("SELECT status, payload FROM chat_followups WHERE id = ?").get(queueId);
    assert.deepEqual({ ...row }, { status: "cancelled", payload: '{"text":""}' });
  } finally {
    reopened.close();
  }
});

test("explicit desktop follow-ups queue, cancel and drain together", { skip: process.platform === "win32", timeout: 45_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-drain-followups-"));
  const release = join(root, "release-engine");
  let rustChild;
  t.after(async () => {
    await waitForExit(rustChild, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const env = { FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: release };
  const node = await nodeFixture(t, root, owner, env);
  const exercise = async (base) => {
    const stream = await openSse(base + "/api/events?frames=thread");
    const write = (route, body, method = "POST") => request(base, `/api/bots/${seed.bot}/${route}`, {
      method, headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
      body: JSON.stringify({ threadId: seed.active, ...body }),
    });
    try {
      assert.equal((await write("messages", { text: "Hold the first turn" })).status, 202);
      const started = await stream.until((frame) => frame.event?.type === "turn.started");
      const make = (text) => ({ text, sendId: randomUUID(), followUp: "queue" });
      const [first, cancelled, second] = ["First queued message", "Cancel this queued message", "Second queued message"].map(make);
      first.dataContext = { cardId: "c_2", draftSql: "select 2 as value" };
      const [queued, retry] = await Promise.all([write("messages", first), write("messages", first)]);
      assert.deepEqual(retry, queued);
      const remove = await write("messages", cancelled);
      const next = await write("messages", second);
      for (const receipt of [queued, remove, next]) {
        assert.equal(receipt.status, 202);
        assert.deepEqual(receipt.body, {
          ok: true, queued: true, threadId: seed.active, queueId: receipt.body.queueId, at: receipt.body.at,
        });
        assert.equal(typeof receipt.body.queueId, "string");
        assert.ok(Number.isSafeInteger(receipt.body.at));
      }
      assert.equal((await write("messages", { ...first, text: "conflicting text" })).status, 409);
      assert.deepEqual(await write(`queue/${remove.body.queueId}`, {}, "DELETE"), { status: 200, body: { ok: true } });
      assert.equal((await write("messages", cancelled)).status, 409);
      const waiting = await stream.until((frame) => frame.kind === "bot.queued"
        && JSON.stringify(frame.queues[seed.active]?.map((item) => item.text)) === JSON.stringify([first.text, second.text]));
      const pagePath = `/api/threads/${seed.active}/messages`;
      const before = await request(base, pagePath);
      assert.ok(before.body.messages.every((row) => !row.queueId));

      await writeFile(release, "release");
      const cleared = await stream.until((frame) => frame.kind === "bot.queued" && Object.keys(frame.queues).length === 0
        && frame.seq > waiting.seq);
      const drained = await stream.until((frame) => frame.event?.type === "turn.started" && frame.event.turnId !== started.event.turnId);
      assert.ok(cleared.seq < drained.seq);
      await stream.until((frame) => frame.kind === "message" && frame.message?.kind === "digest"
        && frame.message.turnId === drained.event.turnId);
      const after = await request(base, pagePath);
      const userRows = after.body.messages.filter((row) => row.queueId);
      assert.deepEqual(userRows.map((row) => [row.text, row.queueId, row.sendId]), [
        [first.text, queued.body.queueId, first.sendId],
        [second.text, next.body.queueId, second.sendId],
      ]);
      assert.equal(userRows[1].parentId, userRows[0].id);
      assert.deepEqual(userRows[0].dataContext, first.dataContext);
      assert.equal(userRows[1].dataContext, undefined);
      const reply = after.body.messages.find((row) => row.turnId === drained.event.turnId && row.kind === "text");
      assert.equal(reply.requestMessageId, userRows[1].id);
      const firstRetry = await write("messages", first);
      assert.deepEqual(firstRetry, { status: 202, body: { ok: true, threadId: seed.active, message: userRows[0] } });
      return userRows;
    } finally {
      stream.close();
    }
  };
  await exercise(node.info.url);
  await unlink(release);
  await writeFile(join(root, "environment-id"), randomUUID());
  const rust = await rustFixture(t, root, owner, {
    ...env, OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "unused",
  });
  rustChild = rust.child;
  const userRows = await exercise(rust.url);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const db = new DatabaseSync(join(root, "messages.db"), { readOnly: true });
  try {
    const rows = db.prepare("SELECT status FROM chat_followups ORDER BY rowid").all();
    assert.deepEqual(rows.map((row) => row.status), ["cancelled"]);
  } finally {
    db.close();
  }
  const rollback = await nodeFixture(t, root, owner);
  const page = await request(rollback.info.url, `/api/threads/${seed.active}/messages`);
  assert.deepEqual(page.body.messages.filter((row) => row.queueId), userRows);
});

test("boot settles a queued message for a paused bot without launching the engine", {
  skip: process.platform === "win32", timeout: 30_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-paused-queue-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const pauseRecord = JSON.stringify({ v: 1, bots: [seed.bot], departments: [] });
  await writeFile(join(root, "environment-id"), randomUUID());
  await writeFile(join(root, "paused-bots.json"), pauseRecord);
  const queueId = randomUUID();
  const sendId = randomUUID();
  const text = "Keep this queued message";
  const db = new DatabaseSync(join(root, "messages.db"));
  try {
    db.prepare("INSERT INTO chat_followups VALUES (?, 'bot', ?, ?, ?, 'pending', ?)")
      .run(queueId, seed.bot, seed.active, sendId, JSON.stringify({ text, prompt: text, queuedAt: Date.now(), sendId }));
  } finally {
    db.close();
  }
  const env = { FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: join(root, "release-engine") };
  const node = await nodeFixture(t, root, owner, env, (config, dir) => {
    config.language = "en";
    copyFileSync(join(root, "paused-bots.json"), join(dir, "paused-bots.json"));
  });
  rust = await rustFixture(t, root, owner, {
    ...env, OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "unused",
  });
  const read = async (base) => {
    const path = `/api/threads/${seed.active}/messages`;
    await waitFor(async () => (await request(base, path)).body.messages?.some(
      (row) => row.tool?.name.startsWith("error: queued message could not start"),
    ), 5_000);
    const { body: { messages } } = await request(base, path);
    const queued = messages.filter((row) => row.queueId === queueId);
    const notice = messages.find((row) => row.parentId === queued[0]?.id);
    assert.equal(queued.length, 1);
    assert.equal(queued[0].text, text);
    assert.equal(queued[0].sendId, sendId);
    assert.equal(queued[0].requestPending, undefined);
    assert.equal(notice.kind, "activity");
    assert.equal(notice.tool.ok, false);
    assert.deepEqual((await request(base, snapshotPath)).body.botQueuedMessages, {});
    return notice.tool;
  };
  const expected = await read(node.info.url);
  assert.deepEqual(await read(rust.url), expected);
  await assert.rejects(access(join(root, "fixture-engine-launches.jsonl")), { code: "ENOENT" });
  assert.equal(await readFile(join(root, "paused-bots.json"), "utf8"), pauseRecord);
});

test("boot recovers an uncertain queue claim and runs each still-pending send once", { skip: process.platform === "win32", timeout: 45_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-queue-crash-"));
  const release = join(root, "release-engine");
  const children = [];
  t.after(async () => {
    for (const child of children) await waitForExit(child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-http", randomUUID());
  const history = new DatabaseSync(join(root, "messages.db"));
  try {
    let parentId = history.prepare("SELECT active_leaf_id FROM thread_state WHERE thread_id = ?").get(seed.active).active_leaf_id;
    const insert = history.prepare("INSERT INTO messages (thread_id, id, at, role, kind, text, json) VALUES (?, ?, ?, 'bot', 'text', ?, ?)");
    for (let index = 0; index < 16; index += 1) {
      const row = { id: randomUUID(), at: Date.now(), role: "bot", kind: "text", text: `Older row ${index}`, parentId };
      insert.run(seed.active, row.id, row.at, row.text, JSON.stringify(row));
      parentId = row.id;
    }
    history.prepare("UPDATE thread_state SET active_leaf_id = ? WHERE thread_id = ?").run(parentId, seed.active);
  } finally {
    history.close();
  }
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const env = {
    FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: release,
    OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "unused",
  };
  const first = await rustFixture(t, root, owner, env);
  children.push(first.child);
  const events = await openSse(first.url + "/api/events?frames=thread");
  t.after(() => events.close());
  const botRoute = `/api/bots/${seed.bot}`;
  const write = (base, route, body) => request(base, botRoute + "/" + route, {
    method: "POST", headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json" },
    body: JSON.stringify({ threadId: seed.active, ...body }),
  });
  const queued = (text) => ({ text, sendId: randomUUID(), followUp: "queue" });
  const launches = join(root, "fixture-engine-launches.jsonl");
  const launchRecords = async () => {
    const log = await readFile(launches, "utf8").catch((error) => {
      if (error.code === "ENOENT") return "";
      throw error;
    });
    return log.split("\n").slice(0, -1).map(JSON.parse);
  };
  assert.equal((await write(first.url, "messages", { text: "Hold until cancelled" })).status, 202);
  const initial = await events.until((frame) => frame.event?.type === "turn.started");
  await waitFor(async () => (await launchRecords()).length === 1, 2_000);
  const claimed = queued("Inspect after the crash");
  const uncertain = await write(first.url, "messages", claimed);
  assert.equal(uncertain.status, 202);
  assert.equal(uncertain.body.queued, true);
  assert.equal((await write(first.url, "interrupt", { turnId: initial.event.turnId })).status, 200);
  await events.until((frame) => frame.event?.type === "turn.started" && frame.event.turnId !== initial.event.turnId);

  const pending = queued("Still waiting at the crash");
  const waiting = await write(first.url, "messages", pending);
  assert.equal(waiting.status, 202);
  assert.equal(waiting.body.queued, true);
  await waitFor(async () => (await launchRecords()).length === 2, 2_000);
  const [{ pid: launchedPid }] = (await launchRecords()).slice(-1);
  assert.ok(Number.isSafeInteger(launchedPid) && launchedPid > 1);
  await waitForExit(first.child, { signal: "SIGKILL" });
  assert.equal(first.child.signalCode, "SIGKILL");
  events.close();
  try {
    process.kill(launchedPid, "SIGTERM");
  } catch (error) {
    if (error.code !== "ESRCH") throw error;
  }

  const legacy = { ...queued("Legacy claim before transcript append"), threadId: seed.firstTask };
  const legacyId = randomUUID();
  const db = new DatabaseSync(join(root, "messages.db"));
  try {
    assert.deepEqual(db.prepare("SELECT status FROM chat_followups ORDER BY rowid").all().map((row) => row.status),
      ["dispatching", "pending"]);
    db.prepare("INSERT INTO chat_followups VALUES (?, 'bot', ?, ?, ?, 'dispatching', ?)")
      .run(legacyId, seed.bot, legacy.threadId, legacy.sendId, JSON.stringify({ text: legacy.text, sendId: legacy.sendId }));
    db.exec("PRAGMA wal_checkpoint(TRUNCATE)");
  } finally {
    db.close();
  }
  await writeFile(release, "release");
  const oracle = await nodeFixture(t, root, owner, env);
  const assertRecovered = async (base) => {
    const page = (thread) => request(base, `/api/threads/${thread}/messages`);
    const ids = [uncertain.body.queueId, waiting.body.queueId];
    await waitFor(async () => {
      const { body: { messages } } = await page(seed.active);
      const accepted = messages.find((row) => row.sendId === pending.sendId);
      return accepted && messages.some((row) => row.kind === "digest"
        && row.requestMessageId === accepted.id && row.turnSucceeded);
    }, 8_000);
    const snapshot = await request(base, snapshotPath, { headers: { origin: base, [tokenHeader]: owner } });
    assert.equal(snapshot.status, 200);
    assert.equal(snapshot.body.bots[0].messages.length, 20);
    assert.equal(snapshot.body.bots[0].hasMore, true);
    const active = (await page(seed.active)).body.messages;
    const old = (await page(seed.firstTask)).body.messages;
    const normalize = (rows, id) => rows.filter((row) => row.queueId === id)
      .map((row) => ({ role: row.role, kind: row.kind, text: row.text, sendId: row.sendId, tool: row.tool }));
    assert.equal(active.filter((row) => row.queueId === ids[0] && row.kind === "activity").length, 1);
    assert.equal(active.filter((row) => row.queueId === ids[1] && row.role === "user").length, 1);
    assert.equal(old.filter((row) => row.queueId === legacyId).length, 2);
    const receipt = await write(base, "messages", claimed);
    assert.equal(receipt.status, 202);
    assert.equal(receipt.body.message.queueId, ids[0]);
    const legacyReceipt = await write(base, "messages", legacy);
    assert.equal(legacyReceipt.status, 202);
    assert.equal(legacyReceipt.body.message.queueId, legacyId);
    return [normalize(active, ids[0]), normalize(active, ids[1]), normalize(old, legacyId)];
  };
  const expected = await assertRecovered(oracle.info.url);

  const rust = await rustFixture(t, root, owner, env);
  children.push(rust.child);
  assert.deepEqual(await assertRecovered(rust.url), expected);
  assert.equal((await launchRecords()).length, 3);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const restarted = await rustFixture(t, root, owner, env);
  children.push(restarted.child);
  assert.deepEqual(await assertRecovered(restarted.url), expected);
  assert.equal((await launchRecords()).length, 3);

  const continued = await openSse(restarted.url + "/api/events?frames=thread");
  t.after(() => continued.close());
  const fresh = await write(restarted.url, "messages", { text: "Continue after recovery", sendId: randomUUID() });
  assert.equal(fresh.status, 202);
  await continued.until((frame) => frame.kind === "message" && frame.message?.kind === "digest"
    && frame.message.requestMessageId === fresh.body.message.id);
  const snapshot = await request(restarted.url, snapshotPath);
  assert.equal(snapshot.body.bots[0].messages.length, 20);
  assert.equal(snapshot.body.bots[0].hasMore, true);
  assert.equal((await launchRecords()).length, 4);
  continued.close();
});

for (const continuation of [false, true]) {
  const mode = continuation ? "waits for a separate native continuation" : "delivers its whole queue to the current native turn";
  test(`steering a queued message ${mode}`, { skip: process.platform === "win32", timeout: 45_000 }, async (t) => {
    const root = await mkdtemp(join(tmpdir(), "omb-rust-steer-queue-"));
    const release = join(root, "release-engine");
    const finishContinuation = join(root, "finish-continuation");
    const nodeLog = join(root, "node-steer.jsonl");
    let rustChild;
    t.after(async () => {
      await waitForExit(rustChild, { signal: "SIGTERM" });
      await removeTempDir(root);
    });
    const seed = await store(root, "seed-http", randomUUID());
    const owner = randomBytes(32).toString("base64url");
    const env = continuation ? {
      FAKE_CLAUDE_MODE: "slow", FAKE_CLAUDE_TOOL_CALLS: "[]", FAKE_CLAUDE_QUEUED_TURN_COUNT: "zero",
      FAKE_CLAUDE_SLOW_FINISH_GATE: release, FAKE_CLAUDE_LATE_STEER_GATE: finishContinuation,
    } : { FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: release };
    const oracle = await nodeFixture(t, root, owner, { ...env, FAKE_CLAUDE_STEER_LOG: nodeLog });
    const exercise = async (base, log) => {
      const stream = await openSse(base + "/api/events?frames=thread");
      const path = `/api/bots/${seed.bot}`;
      const write = (route, body, token = owner) => request(base, path + "/" + route, {
        method: "POST", headers: { origin: base, [tokenHeader]: token, "content-type": "application/json" },
        body: JSON.stringify({ threadId: seed.active, ...body }),
      });
      try {
        assert.equal((await write("messages", { text: "Hold the original turn" })).status, 202);
        const started = await stream.until((frame) => frame.event?.type === "turn.started");
        const bodies = ["Add a first detail", "Add a second detail"].map((text) => ({
          text, followUp: "queue", sendId: randomUUID(),
        }));
        const receipts = [];
        for (const body of bodies) {
          const queued = await write("messages", body);
          assert.equal(queued.status, 202);
          assert.equal(queued.body.queued, true);
          receipts.push(queued.body);
        }
        const queueIds = receipts.map((row) => row.queueId);
        const steer = `queue/${queueIds[1]}/steer`;
        assert.equal((await write(steer, {}, "")).status, 403);
        assert.equal((await write(steer, { threadId: seed.firstTask })).status, 404);
        const attempts = await Promise.all([write(steer, {}), write(steer, {})]);
        assert.deepEqual(attempts.map(({ status }) => status).sort(), [200, 404]);
        const result = attempts.find(({ status }) => status === 200);
        assert.deepEqual(result.body.queueIds, queueIds);
        assert.equal(result.body.steered, true);
        assert.equal(result.body.threadId, seed.active);
        assert.deepEqual(result.body.messages.map((row) => [row.text, row.sendId, row.steered]),
          bodies.map((body) => [body.text, body.sendId, true]));
        const [first, second] = result.body.messages;
        assert.equal(second.parentId, first.id);
        const queue = await stream.until((frame) => frame.kind === "bot.queued" && Object.keys(frame.queues).length === 0);
        const stored = await stream.until((frame) => frame.kind === "message" && frame.message?.id === second.id);
        assert.ok(queue.seq < stored.seq);
        assert.deepEqual(await write("messages", bodies[0]), {
          status: 202, body: { ok: true, steered: true, threadId: seed.active, message: first },
        });
        assert.equal((await write(steer, {})).status, 404);
        await waitFor(async () => {
          const content = await readFile(log, "utf8").catch((error) => {
            if (error.code === "ENOENT") return "";
            throw error;
          });
          return content.endsWith("\n");
        }, 2_000);
        assert.deepEqual((await readFile(log, "utf8")).trim().split("\n").map(JSON.parse),
          [bodies.map((row) => row.text).join("\n\n")]);
        await writeFile(release, "release");
        const isCompletion = (frame) => frame.event?.type === "turn.completed"
          && frame.event.turnId === started.event.turnId;
        let continuationReply;
        if (continuation) {
          const firstReply = await stream.until((frame) =>
            frame.kind === "message" && frame.message?.text?.startsWith("reply to: ")
            && frame.message.text.endsWith("Hold the original turn"), 3_000);
          assert.equal(firstReply.message.turnId, started.event.turnId);
          await writeFile(finishContinuation, "release");
          continuationReply = await stream.until((frame) => frame.kind === "message"
            && frame.message?.text === `reply to: ${bodies.map((body) => body.text).join("\n\n")}`, 3_000);
          assert.equal(continuationReply.message.turnId, started.event.turnId);
        }
        const completed = await stream.until(isCompletion);
        assert.equal(completed.event.ok, true);
        if (continuationReply) {
          assert.ok(completed.seq > continuationReply.seq);
          assert.deepEqual(completed.event.usage, { input: 24, output: 10, cachedInput: 4 });
          assert.equal(completed.event.cost, 0.02);
        }
        const digest = await stream.until((frame) => frame.kind === "message" && frame.message?.kind === "digest"
          && frame.message.turnId === started.event.turnId, 3_000);
        assert.ok(digest.seq > completed.seq);
        assert.equal(stream.frames.filter(isCompletion).length, 1);
        const page = await request(base, `/api/threads/${seed.active}/messages`);
        assert.deepEqual(page.body.messages.filter((row) => queueIds.includes(row.queueId)), [first, second]);
        assert.equal(new Set(page.body.messages.flatMap((row) => row.turnId ? [row.turnId] : [])).size, 1);
        const durableIds = [first.id, second.id, digest.message.id];
        if (continuationReply) {
          const reply = page.body.messages.find((row) => row.id === continuationReply.message.id);
          assert.equal(reply?.turnTerminal, true);
          assert.equal(reply?.turnSucceeded, true);
          assert.equal(digest.message.parentId, reply.id);
          durableIds.push(reply.id);
        }
        const durableRows = page.body.messages.filter((row) => durableIds.includes(row.id));
        assert.equal(durableRows.length, durableIds.length);
        return durableRows;
      } finally {
        stream.close();
      }
    };
    await exercise(oracle.info.url, nodeLog);
    await unlink(release);
    if (continuation) await unlink(finishContinuation);
    await writeFile(join(root, "environment-id"), randomUUID());
    const rust = await rustFixture(t, root, owner, {
      ...env, OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "unused",
    });
    rustChild = rust.child;
    const rows = await exercise(rust.url, join(root, "fixture-engine-steers.jsonl"));
    await waitForExit(rust.child, { signal: "SIGTERM" });
    const after = await nodeFixture(t, root, owner);
    const page = await request(after.info.url, `/api/threads/${seed.active}/messages`);
    const ids = new Set(rows.map((row) => row.id));
    assert.deepEqual(page.body.messages.filter((row) => ids.has(row.id)), rows);
  });
}

test("desktop Steer now sends one live message and leaves the queue intact", { skip: process.platform === "win32", timeout: 45_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-steer-direct-"));
  let rustChild;
  t.after(async () => {
    await waitForExit(rustChild, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const release = join(root, "release-engine");
  const nodeLog = join(root, "node-steer.jsonl");
  const seed = await store(root, "seed-http", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const env = { FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: release };
  const oracle = await nodeFixture(t, root, owner, { ...env, FAKE_CLAUDE_STEER_LOG: nodeLog });
  const exercise = async (base, log) => {
    const stream = await openSse(base + "/api/events?frames=thread");
    const path = `/api/bots/${seed.bot}`;
    const write = (route, body, token = owner, method = "POST") => request(base, path + "/" + route, {
      method, headers: { origin: base, [tokenHeader]: token, "content-type": "application/json" },
      body: JSON.stringify({ threadId: seed.active, ...body }),
    });
    try {
      assert.equal((await write("messages", { text: "Hold this turn", followUp: "steer" })).status, 202);
      const started = await stream.until((frame) => frame.event?.type === "turn.started", 3_000);
      const parked = { text: "Keep this waiting", followUp: "queue", sendId: randomUUID() };
      const queued = await write("messages", parked);
      assert.equal(queued.status, 202);
      assert.equal(queued.body.queued, true);
      const direct = {
        text: "Add only this now", followUp: "steer", sendId: randomUUID(),
        dataContext: { cardId: "c_23", draftSql: "select 1 -- " + " ".repeat(70_000) },
      };
      assert.equal((await write("messages", direct, "")).status, 403);
      const [first, duplicate] = await Promise.all([write("messages", direct), write("messages", direct)]);
      assert.equal(first.status, 202);
      assert.deepEqual(duplicate, first);
      const row = first.body.message;
      assert.equal(first.body.steered, true);
      assert.equal(row.steered, true);
      assert.equal(row.queueId, undefined);
      assert.equal(row.text, direct.text);
      assert.deepEqual(row.dataContext, direct.dataContext);
      assert.equal(row.sendId, direct.sendId);
      const event = await stream.until((frame) => frame.kind === "message" && frame.message?.id === row.id, 3_000);
      assert.deepEqual(event.message, row);
      assert.deepEqual(await write("messages", parked), queued);
      assert.equal((await write("messages", { ...direct, text: "Different text" })).status, 409);
      await waitFor(async () => (await readFile(log, "utf8").catch((error) => {
        if (error.code === "ENOENT") return "";
        throw error;
      })).endsWith("\n"), 2_000);
      const recorded = (await readFile(log, "utf8")).trim().split("\n").map(JSON.parse);
      assert.equal(recorded.length, 1);
      assert.ok(recorded[0] === dataContextPrompt(direct.dataContext) + "\n\n" + direct.text);
      assert.equal((await write(`queue/${queued.body.queueId}`, {}, owner, "DELETE")).status, 200);
      await writeFile(release, "release");
      const finished = await stream.until((frame) => frame.kind === "message" && frame.message?.kind === "digest"
        && frame.message.turnId === started.event.turnId, 3_000);
      assert.equal(finished.message.turnSucceeded, true);
      const page = await request(base, `/api/threads/${seed.active}/messages`);
      assert.deepEqual(page.body.messages.filter((message) => message.sendId === direct.sendId), [row]);
      assert.equal(page.body.messages.some((message) => message.sendId === parked.sendId), false);
      return row;
    } finally {
      stream.close();
    }
  };
  await exercise(oracle.info.url, nodeLog);
  await unlink(release);
  await writeFile(join(root, "environment-id"), randomUUID());
  const rust = await rustFixture(t, root, owner, {
    ...env, OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "unused",
  });
  rustChild = rust.child;
  const row = await exercise(rust.url, join(root, "fixture-engine-steers.jsonl"));
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const after = await nodeFixture(t, root, owner);
  const page = await request(after.info.url, `/api/threads/${seed.active}/messages`);
  assert.deepEqual(page.body.messages.filter((message) => message.sendId === row.sendId), [row]);
});

test("desktop Restart turn queues once, interrupts the old turn and leaves its successor running", { skip: process.platform === "win32", timeout: 45_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-restart-turn-"));
  let rustChild;
  t.after(async () => {
    await waitForExit(rustChild, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const release = join(root, "release-engine");
  const seed = await store(root, "seed-http", randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const env = { FAKE_CLAUDE_MODE: "hang", FAKE_CLAUDE_RELEASE: release };
  const oracle = await nodeFixture(t, root, owner, env);
  const exercise = async (base, injectWriteFailure) => {
    const stream = await openSse(base + "/api/events?frames=thread");
    const path = `/api/bots/${seed.bot}`;
    const write = (route, body, token = owner) => request(base, path + "/" + route, {
      method: "POST", headers: { origin: base, [tokenHeader]: token, "content-type": "application/json" },
      body: JSON.stringify({ threadId: seed.active, ...body }),
    });
    try {
      for (const followUp of ["later", true]) {
        assert.deepEqual(await write("messages", { text: "Invalid choice", followUp }), {
          status: 400, body: { error: "followUp must be steer, queue or restart" },
        });
      }
      const original = await write("messages", { text: "Begin while idle", followUp: "restart", sendId: randomUUID() });
      assert.equal(original.status, 202);
      assert.equal(original.body.queued, undefined);
      const first = await stream.until((frame) => frame.event?.type === "turn.started", 3_000);
      const earlier = { text: "Keep the earlier message", followUp: "queue", sendId: randomUUID() };
      const queued = await write("messages", earlier);
      assert.equal(queued.status, 202);
      assert.equal(queued.body.queued, true);
      const restart = { text: "Start over with this", followUp: "restart", sendId: randomUUID() };
      assert.equal((await write("messages", restart, "")).status, 403);
      const doneFor = (turnId) => (frame) => frame.event?.type === "turn.completed" && frame.event.turnId === turnId;
      if (injectWriteFailure) {
        const db = new DatabaseSync(join(root, "messages.db"));
        try {
          db.exec(`CREATE TRIGGER refuse_restart BEFORE INSERT ON chat_followups
            WHEN NEW.send_id = '${restart.sendId}'
            BEGIN SELECT RAISE(ABORT, 'fixture rejected restart'); END;`);
          assert.equal((await write("messages", restart)).status, 500);
          assert.equal(stream.frames.some(doneFor(first.event.turnId)), false);
        } finally {
          db.exec("DROP TRIGGER IF EXISTS refuse_restart");
          db.close();
        }
      }
      const attempts = await Promise.all([write("messages", restart), write("messages", restart)]);
      assert.deepEqual(attempts.map(({ status }) => status), [202, 202]);
      const receipt = attempts.find(({ body }) => body.queued)?.body;
      assert.ok(receipt?.queueId);
      assert.equal(receipt.threadId, seed.active);
      for (const { body } of attempts) assert.equal(body.queueId ?? body.message?.queueId, receipt.queueId);
      const stopped = await stream.until(doneFor(first.event.turnId), 3_000);
      assert.equal(stopped.event.ok, false);
      assert.equal(stopped.event.stopReason, "interrupted");
      const next = await stream.until((frame) => frame.event?.type === "turn.started"
        && frame.event.turnId !== first.event.turnId, 3_000);
      assert.ok(stopped.seq < next.seq);
      assert.deepEqual(await write("interrupt", { turnId: first.event.turnId }),
        { status: 200, body: { ok: true, outcome: "already-stopped" } });
      const retry = await write("messages", restart);
      assert.equal(retry.status, 202);
      assert.equal(retry.body.message.queueId, receipt.queueId);
      assert.equal((await write("messages", { ...restart, text: "Conflicting retry" })).status, 409);
      await writeFile(release, "release");
      const completed = await stream.until(doneFor(next.event.turnId), 3_000);
      assert.equal(completed.event.ok, true);
      const digest = await stream.until((frame) => frame.kind === "message" && frame.message?.kind === "digest"
        && frame.message.turnId === next.event.turnId, 3_000);
      const page = await request(base, `/api/threads/${seed.active}/messages`);
      const rows = page.body.messages;
      const user = rows.find((row) => row.id === original.body.message.id);
      assert.equal(user?.requestCancelled, true);
      assert.equal(rows.some((row) => row.turnId === first.event.turnId && row.text === "released"), false);
      const followups = rows.filter((row) => row.queueId);
      assert.deepEqual(followups.map((row) => [row.text, row.queueId, row.sendId, row.steered]), [
        [earlier.text, queued.body.queueId, earlier.sendId, undefined],
        [restart.text, receipt.queueId, restart.sendId, undefined],
      ]);
      const started = stream.frames.filter((frame) => frame.event?.type === "turn.started");
      assert.equal(started.length, 2);
      const ids = new Set([user.id, ...followups.map((row) => row.id), digest.message.id]);
      return rows.filter((row) => ids.has(row.id));
    } finally {
      stream.close();
    }
  };

  await exercise(oracle.info.url, false);
  await unlink(release);
  await writeFile(join(root, "environment-id"), randomUUID());
  const rust = await rustFixture(t, root, owner, {
    ...env, OMB_CONTRACT_ENGINE_NODE: process.execPath, OMB_CONTRACT_ENGINE_REPLY: "unused",
  });
  rustChild = rust.child;
  const rows = await exercise(rust.url, true);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const after = await nodeFixture(t, root, owner);
  const page = await request(after.info.url, `/api/threads/${seed.active}/messages`);
  const ids = new Set(rows.map((row) => row.id));
  assert.deepEqual(page.body.messages.filter((row) => ids.has(row.id)), rows);
});

test("desktop and paired phones record presence arrivals without opening the brief", {
  skip: process.platform === "win32", timeout: 40_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-presence-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const seed = await store(root, "seed-switched", randomUUID());
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const companionToken = randomBytes(32).toString("base64url");
  const awayAt = Date.now() - 4 * 3600_000;
  await writeFile(join(root, "brief.json"), `${JSON.stringify({
    version: 1, important: [], dismissed: [], preps: [], lastActiveAt: awayAt,
  })}\n`);
  const node = await nodeFixture(t, root, owner, { OMB_TEST_DESKTOP_COMPANION_TOKEN: companionToken });
  const nodePhone = await pairReferencePhone(t, node.info.url, companionToken);
  const fleet = join(root, "companion");
  const script = upstreamPath("backend/rust/tests/fixtures/companion-direct.mjs");
  const { stdout } = await run(process.execPath, [script, "seed-local"], {
    env: { HOME: root, OMB_COMPANION_DIR: fleet }, timeout: 10_000,
  });
  const { key, token, otherToken } = JSON.parse(stdout);
  assert.equal(typeof otherToken, "string");
  rust = await rustFixture(t, root, owner, {
    OMB_CONTRACT_COMPANION_DIR: fleet, OMB_CONTRACT_ENGINE_NODE: process.execPath,
    OMB_CONTRACT_ENGINE_REPLY: "Presence reply",
  }, companionToken);
  const transitional = await pairReferencePhone(t, rust.url, companionToken);
  const remoteStatic = Buffer.from(key, "base64url");
  const direct = {
    token, connect: (bearer) => dial({
      url: rust.url.replace(/^http:/, "ws:") + "/v1/e2e", transportByte: TRANSPORT_DIRECT,
      remoteStatic, psk: psk(credentialHash(bearer), keyId(remoteStatic)), app: REFERENCE_PHONE_APP,
    }),
  };
  const presence = "/api/presence/active";
  const post = (base, body, headers = {}) => request(base, presence, {
    method: "POST",
    headers: { origin: base, [tokenHeader]: owner, "content-type": "application/json", ...headers },
    body: typeof body === "string" ? body : JSON.stringify(body),
  });
  const compare = async (body, headers) => {
    const expected = await post(node.info.url, body, headers);
    assert.deepEqual(await post(rust.url, body, headers), expected, JSON.stringify(body)?.slice(0, 120));
    return expected;
  };
  assert.deepEqual(await compare({ source: "desktop" }), {
    status: 200, body: { ok: true, returned: true },
  });
  assert.deepEqual(await compare({ source: "desktop" }), {
    status: 200, body: { ok: true, returned: false },
  });
  for (const body of [
    { source: "phone", timeZone: "Asia/Kolkata", language: "pt-BR", threadId: seed.firstTask, typing: true },
    { threadId: seed.firstTask, typing: "yes" },
    { source: "sidekick", timeZone: "Not/A Zone; drop", language: "<script>", threadId: "../etc" },
    { threadId: "x".repeat(101) },
    { threadId: 42 },
    { language: "abcdef" },
    { language: "zh-Hant-HK" },
    { timeZone: "A".repeat(200) },
    ["array", "body"],
    {},
  ]) {
    assert.equal((await compare(body)).status, 200, JSON.stringify(body)?.slice(0, 120));
  }
  const sized = (thread) => JSON.stringify({ threadId: thread });
  const fits = "x".repeat(4096 - sized("").length);
  assert.deepEqual(await compare({ threadId: fits }), {
    status: 200, body: { ok: true, returned: false },
  });
  assert.deepEqual(await compare({ threadId: `x${fits}` }), {
    status: 413, body: { error: "body too large" },
  });
  assert.deepEqual(await compare("{oops"), {
    status: 400, body: { error: "invalid JSON body" },
  });
  const get = async (base) => {
    const response = await fetch(base + presence, { headers: { origin: base, [tokenHeader]: owner } });
    return { status: response.status, body: await response.json() };
  };
  assert.deepEqual(await get(rust.url), await get(node.info.url));
  assert.deepEqual(await get(node.info.url), {
    status: 404, body: { error: "no route: GET /api/presence/active" },
  });
  const denied = await post(node.info.url, {}, { [tokenHeader]: "wrong" });
  assert.equal(denied.status, 403);
  assert.deepEqual(await post(rust.url, {}, { [tokenHeader]: "wrong" }), denied);
  const bogus = {
    "x-openmausbot-companion": "1", "x-openmausbot-companion-device": "fixture",
    "x-openmausbot-companion-auth": "bogus",
  };
  const refused = await request(node.info.url, presence, {
    method: "POST", headers: { origin: node.info.url, "content-type": "application/json", ...bogus }, body: "{}",
  });
  assert.equal(refused.status, 403);
  assert.deepEqual(await request(rust.url, presence, {
    method: "POST", headers: { origin: rust.url, "content-type": "application/json", ...bogus }, body: "{}",
  }), refused);
  const scrubbed = (text) => {
    const file = JSON.parse(text);
    if (typeof file.lastActiveAt === "number") file.lastActiveAt = 0;
    if (file.people && typeof file.people === "object") {
      for (const person of Object.values(file.people)) person.at = 0;
    }
    return file;
  };
  assert.deepEqual(
    scrubbed(await readFile(join(root, "brief.json"), "utf8")),
    scrubbed(await readFile(join(node.info.dataDir, "brief.json"), "utf8")),
  );
  assert.deepEqual(
    scrubbed(await readFile(join(root, "person-languages.json"), "utf8")),
    scrubbed(await readFile(join(node.info.dataDir, "person-languages.json"), "utf8")),
  );
  const brief = JSON.parse(await readFile(join(root, "brief.json"), "utf8"));
  assert.equal(brief.language, "zh-hant-hk");
  assert.equal(brief.timeZone, "Asia/Kolkata");
  const people = JSON.parse(await readFile(join(root, "person-languages.json"), "utf8")).people;
  assert.equal(people["this-computer"].language, "zh-hant-hk");
  assert.equal(typeof people["this-computer"].at, "number");
  for (const [dir, file] of [
    [root, "brief.json"], [node.info.dataDir, "brief.json"],
    [root, "person-languages.json"], [node.info.dataDir, "person-languages.json"],
  ]) {
    assert.equal((await stat(join(dir, file))).mode & 0o777, 0o600, `${dir}/${file}`);
  }
  const phonePost = async (phone, body) => {
    const session = await phone.connect(phone.token);
    try {
      const response = await http(session, "POST", presence, {
        token: phone.token, headers: { "content-type": "application/json" }, body: JSON.stringify(body),
      });
      return { status: response.status, body: json(response) };
    } finally {
      session.shutdown();
    }
  };
  const arrivalBody = {
    source: "phone", timeZone: "Asia/Kolkata", language: "fr", threadId: seed.firstTask, typing: true,
  };
  for (const phone of [nodePhone, transitional, direct]) {
    assert.deepEqual(await phonePost(phone, arrivalBody), {
      status: 200, body: { ok: true, returned: false },
    });
  }
  // A paired device counts like the desktop app: its language lands in both stores.
  assert.equal(JSON.parse(await readFile(join(node.info.dataDir, "brief.json"), "utf8")).language, "fr");
  assert.equal(JSON.parse(await readFile(join(root, "brief.json"), "utf8")).language, "fr");
  assert.equal(JSON.parse(await readFile(join(node.info.dataDir, "person-languages.json"), "utf8")).people["this-computer"].language, "fr");
  assert.equal(JSON.parse(await readFile(join(root, "person-languages.json"), "utf8")).people["this-computer"].language, "fr");
  const big = JSON.stringify({ threadId: `x${fits}` });
  const limits = [];
  for (const phone of [nodePhone, transitional, direct]) {
    const session = await phone.connect(phone.token);
    try {
      const response = await http(session, "POST", presence, {
        token: phone.token, headers: { "content-type": "application/json" }, body: big,
      });
      limits.push(response.status);
    } finally {
      session.shutdown();
    }
  }
  assert.deepEqual(limits, [limits[0], limits[0], limits[0]]);
  assert.equal(limits[0], 413);
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const rollback = await nodeFixture(t, root, owner);
  assert.deepEqual(await post(rollback.info.url, { source: "desktop" }), {
    status: 200, body: { ok: true, returned: false },
  });
  assert.equal(JSON.parse(await readFile(join(rollback.info.dataDir, "brief.json"), "utf8")).language, "fr");
});
