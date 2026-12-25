import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { cpSync, existsSync } from "node:fs";
import { mkdtemp, readFile, readdir, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, relative } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { importUpstream, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { assertSameRequests, carries, fakeService, fixtureBinary, launchRedirectedNode, releaseBinary } from "./integrations-rig.mjs";

// Pinned Node reads the link through its https fetch, which integrations-redirect.mjs sends to a loopback stand-in;
// the Rust server is the contract-fixture build, whose OMB_TEST_GITHUB_RAW names its own stand-in. Both stand-ins
// answer from one table, so a difference in an answer or in a request is the servers' own.
const SETTING = "OMB_TEST_GITHUB_RAW";
const HOST = "raw.githubusercontent.com";
const [{ parsePackageDocument }, { writeShareFolder }] = await Promise.all([
  importUpstream("shared/package-format.ts"),
  importUpstream("shared/share-folder.ts"),
]);

const run = promisify(execFile);
const ownerHeader = "x-openmausbot-desktop-owner";
const model = { instanceId: "claude", model: "claude-sonnet-5-5" };
const PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
const MANIFEST_LIMIT = 1_000_000;

async function startRust(t, binary, dir, owner, standIn) {
  const child = spawn(binary, [], { env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1", HOME: dir, [SETTING]: standIn }, stdio: ["pipe", "pipe", "inherit"] });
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

const send = async (base, owner, link, preview) => {
  const response = await fetch(base + "/api/share/import" + (preview ? "?preview=1" : ""), {
    method: "POST", headers: { [ownerHeader]: owner, "content-type": "application/json" }, body: JSON.stringify({ url: link }), signal: AbortSignal.timeout(30_000),
  });
  const text = await response.text();
  let body;
  try { body = JSON.parse(text); } catch { body = text; }
  return { status: response.status, body };
};

async function seed(root) {
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-http", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 15_000,
  });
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
      { key: "lead", name: "Night lead", title: "Lead", description: "Leads", soul: "Lead the desk.", appearance: { color: "purple", avatar: { mime: "image/png", data: PNG, crop: "circle" } }, skills: ["triage"] },
      { key: "watch", name: "Night watch", soul: "Watch the queue.", appearance: { color: "green" } },
    ],
    skills: { version: 1, entries: [
      { name: "triage", description: "Sorts incoming work", instructions: skill("triage", "Sorts incoming work"), files: [{ path: "notes.md", content: "Sort by age.\n" }] },
      { name: "handover", description: "Writes the morning note", instructions: skill("handover", "Writes the morning note") },
    ] },
  } });
}

const portable = ({ bots, groups, routines, ...rest }) => ({
  ...rest,
  bots: bots.map(({ name, title, description, soul, color, section, installedPackage }) => ({
    name, title, description, soul, color, section, installedPackage: installedPackage && { ...installedPackage, installId: "<installation>" },
  })).sort((a, b) => a.name.localeCompare(b.name)),
  groups: (groups ?? []).map(({ name }) => name).sort(),
  routines: (routines ?? []).map(({ name, enabled }) => ({ name, enabled })),
});

async function workspaceFiles(dir, bots) {
  const out = {};
  for (const bot of bots) {
    const folder = join(dir, "workspaces", bot.id);
    const files = {};
    for (const entry of await readdir(folder, { recursive: true, withFileTypes: true }).catch(() => [])) {
      if (entry.isDirectory()) continue;
      const path = join(entry.parentPath, entry.name);
      files[relative(folder, path)] = { mode: ((await stat(path)).mode & 0o777).toString(8), bytes: (await readFile(path)).toString("base64") };
    }
    out[bot.name] = files;
  }
  return out;
}

const NOT_FOUND = { status: 404, body: "Not Found" };
const gone = (table) => (key) => table.get(key.split("?")[0]) ?? NOT_FOUND;

// One table of answers behind every path a stand-in is asked for.
function standIn(table) {
  return fakeService(new Proxy({}, { get: (_, key) => (typeof key === "string" && key.startsWith("GET ") ? () => gone(table)(key.slice(4)) : undefined) }));
}

function publish(table, base, files, edit = (name, text) => text) {
  for (const [name, content] of Object.entries(files)) {
    const body = typeof content === "string" ? Buffer.from(edit(name, content)) : Buffer.from(content);
    table.set(`${base}/${name}`, { status: 200, headers: { "content-type": "text/plain; charset=utf-8" }, body });
  }
}

test("a GitHub link imported on the Rust backend reads what pinned Node reads, the same way", { skip: process.platform === "win32", timeout: 300_000 }, async (t) => {
  const binary = fixtureBinary(SETTING);
  const root = await mkdtemp(join(tmpdir(), "omb-github-link-"));
  t.after(() => removeTempDir(root));
  await seed(root);
  const owner = randomBytes(32).toString("base64url");
  const table = new Map();
  const nodeSide = await standIn(table);
  const rustSide = await standIn(table);
  t.after(() => Promise.all([nodeSide.close(), rustSide.close()]));
  const node = await launchRedirectedNode({ [HOST]: nodeSide.url }, { OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0" }, {
    configure: (config, dir) => {
      cpSync(root, dir, { recursive: true, filter: (path) => !/openmausbot-server(\.lease|-child)/.test(path) });
      config.defaultModelSelection = model;
    },
  });
  t.after(() => node.close());
  const rust = await startRust(t, binary, root, owner, rustSide.url);

  const document = crewDocument();
  const folder = writeShareFolder(document, "department");
  assert.ok(folder["avatars/lead.png"] && folder["skills/triage/notes.md"], "the folder carries a picture and a skill file");
  const withoutId = (name, text) => (name === "team.md" ? text.replace(/^id: .*\n/m, "") : text);
  assert.notEqual(withoutId("team.md", folder["team.md"]), folder["team.md"], "the manifest names its id on a line of its own");
  publish(table, "/acme/crew/main/night-desk", folder);
  publish(table, "/acme/crew/main/bare-desk", folder, withoutId);
  publish(table, "/acme/crew/master", folder);
  table.set("/acme/crew/main/desk.openmaus.json", { status: 200, body: Buffer.from(JSON.stringify(document)) });
  table.set("/acme/crew/main/big/team.md", { status: 200, body: Buffer.from("---\n" + "a".repeat(MANIFEST_LIMIT - 4)) });
  table.set("/acme/crew/main/just-over/team.md", { status: 200, body: Buffer.from("x".repeat(MANIFEST_LIMIT + 1)) });
  table.set("/acme/crew/main/broken/team.md", { status: 500, body: "boom" });
  table.set("/acme/crew/main/moved/team.md", { status: 302, headers: { location: "/elsewhere/team.md" } });
  table.set("/elsewhere/team.md", { status: 200, body: Buffer.from("never asked for") });

  const compare = async (label, link, { preview = true, expect } = {}) => {
    nodeSide.requests.length = 0;
    rustSide.requests.length = 0;
    const [expected, observed] = [await send(node.info.url, owner, link, preview), await send(rust.url, owner, link, preview)];
    assert.deepEqual(observed, expected, `${label}: the answer`);
    if (expect !== undefined) assert.equal(observed.status, expect, `${label}: ${JSON.stringify(observed.body).slice(0, 300)}`);
    const [nodeRequests, rustRequests] = [[...nodeSide.requests], [...rustSide.requests]];
    assertSameRequests(label, nodeRequests, rustRequests, { headers: ["accept"], allX: false });
    for (const request of rustRequests) {
      assert.equal(request.method, "GET", label);
      assert.equal(request.headers.authorization, undefined, `${label}: no token is sent`);
      assert.equal(request.headers.cookie, undefined, `${label}: no cookie is sent`);
      assert.ok(!request.path.startsWith("/elsewhere"), `${label}: a redirect is never followed`);
    }
    return { observed, rustRequests };
  };

  const folderLink = await compare("a template folder", "https://github.com/acme/crew/tree/main/night-desk", { expect: 200 });
  assert.ok(folderLink.rustRequests.length >= 5, "the manifest, its skills and its picture were each fetched");
  await compare("a template folder with a trailing slash and blanks", "  https://github.com/acme/crew/tree/main/night-desk/  ", { expect: 200 });
  await compare("a repository root that has only a master branch", "https://github.com/acme/crew", { expect: 200 });
  await compare("a bot.md or team.md on a blob link", "https://github.com/acme/crew/blob/main/night-desk/team.md", { expect: 200 });
  await compare("a team.md on a raw link", "https://github.com/acme/crew/raw/main/night-desk/team.md", { expect: 200 });
  await compare("a team.md on the raw host", `https://${HOST}/acme/crew/main/night-desk/team.md`, { expect: 200 });
  await compare("a package JSON file", "https://github.com/acme/crew/blob/main/desk.openmaus.json");
  await compare("a folder that is not there", "https://github.com/acme/crew/tree/main/nothing-here", { expect: 404 });
  await compare("a repository that is not there", "https://github.com/acme/missing");
  await compare("a file that is not there", "https://github.com/acme/crew/blob/main/nothing.md", { expect: 404 });
  await compare("an answer of 500", "https://github.com/acme/crew/tree/main/broken", { expect: 502 });
  await compare("a redirect is an error", "https://github.com/acme/crew/tree/main/moved", { expect: 502 });
  await compare("a manifest one byte over the limit", "https://github.com/acme/crew/tree/main/just-over");
  await compare("a manifest of the limit's size with no front matter", "https://github.com/acme/crew/tree/main/big");

  // Node's WHATWG URL resolves a dot segment before reading the path, so this asks for the folder "x" of ref "x".
  await compare("a dot segment is resolved as Node's URL resolves it", "https://github.com/acme/crew/tree/main/%2e%2e/x");

  const refused = [
    "", "   ", "not a link", "ftp://github.com/acme/crew", "http://github.com/acme/crew", "https://example.com/acme/crew",
    "https://user@github.com/acme/crew", "https://user:secret@github.com/acme/crew", "https://github.com:8443/acme/crew",
    "https://github.com/acme", "https://github.com/acme/crew/issues/3", "https://github.com/acme/crew/tree/main/%zz",
    "https://github.com/acme/crew/tree/main/a b", "https://github.com/acme/crew/blob/main/notes.txt",
    "https://gist.github.com/acme/crew", "https://github.com.evil.test/acme/crew",
  ];
  for (const link of refused) {
    const { observed, rustRequests } = await compare(`refused ${JSON.stringify(link)}`, link);
    assert.ok(observed.status >= 400, `refused ${JSON.stringify(link)}`);
    assert.deepEqual(rustRequests, [], `refused ${JSON.stringify(link)}: nothing was requested`);
  }

  const bare = "https://github.com/acme/crew/tree/main/bare-desk";
  nodeSide.requests.length = 0;
  rustSide.requests.length = 0;
  const [expected, observed] = [await send(node.info.url, owner, bare, false), await send(rust.url, owner, bare, false)];
  assert.equal(expected.status, 201, JSON.stringify(expected.body));
  assert.equal(observed.status, 201, JSON.stringify(observed.body));
  assert.deepEqual(portable(observed.body), portable(expected.body), "an install from a link whose manifest has no id takes the folder's name");
  assert.deepEqual(await workspaceFiles(root, observed.body.bots), await workspaceFiles(node.info.dataDir, expected.body.bots), "skill files and the picture on disk");
  assertSameRequests("install", [...nodeSide.requests], [...rustSide.requests], { headers: ["accept"], allX: false });
  for (const bot of observed.body.bots) assert.equal(bot.approvalMode, "ask", "a bot from a package asks first");
});

test("the release build does not read the GitHub stand-in setting, and the contract-fixture build does", () => {
  const release = releaseBinary();
  if (!existsSync(release)) {
    assert.ok(!process.env.CI, `${release} is missing: build the release binary so it can be checked`);
    return;
  }
  assert.equal(carries(release, SETTING), false, `${release} carries ${SETTING}, so a release build could be pointed away from GitHub`);
  assert.ok(carries(fixtureBinary(SETTING), SETTING), "the contract-fixture build reads it");
});
