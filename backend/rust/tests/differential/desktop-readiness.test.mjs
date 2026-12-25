import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, readdir, rename, rm, rmdir, stat, symlink, truncate, writeFile } from "node:fs/promises";
import { get as getHttp } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import {
  copyVerificationWorkspace, importUpstream, launchVerificationServer, upstreamPath,
} from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { freePortBlock } from "../../../../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../../../../scripts/control-omb.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const [
  { listeningSignal, pollServerIdentity },
  { fetchLibraryTeam, parseTeamCatalog, TEAM_LIBRARY_CATALOG_URL, TEAM_LIBRARY_RAW_ROOT },
  { withCatalogPictures },
  { createTeamManifest },
  { parsePackageDocument },
  { packageDetails },
  { readShareFolder, writeShareFolder },
] = await Promise.all([
  importUpstream("electron/server-boot-probe.mjs"),
  importUpstream("server/team-library.ts"),
  importUpstream("server/team-library-pictures.ts"),
  importUpstream("server/team-manifest.ts"),
  importUpstream("shared/package-format.ts"),
  importUpstream("shared/share-details.ts"),
  importUpstream("shared/share-folder.ts"),
]);

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";

async function startRust(t, env) {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  const address = await Promise.race([
    once(stdout, "line", { signal: AbortSignal.timeout(10_000) }).then(([line]) => line),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  const listening = listeningSignal();
  listening.hear(address);
  assert.equal(listening.heard(), true);
  assert.match(address, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
  return { child, url: address.split(" ").at(-1), pid: child.pid };
}

async function get(server, path, headers) {
  const response = await fetch(server.url + path, { headers, signal: AbortSignal.timeout(3_000) });
  const payload = await response.text();
  return {
    status: response.status,
    type: response.headers.get("content-type"),
    body: payload ? JSON.parse(payload) : null,
  };
}

function identity(server, pid = server.pid) {
  return pollServerIdentity({
    port: Number(new URL(server.url).port),
    pid: () => pid,
    bootTimeoutMs: 3_000,
    isExited: () => !!server.child && (server.child.exitCode !== null || server.child.signalCode !== null),
  });
}

test("Rust previews Node-exported BotMRR v2 uploads through the desktop route", { timeout: 60_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-botmrr-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  rust = await startRust(t, { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" });
  const upstream = await launchVerificationServer({});
  t.after(() => upstream.close());
  const route = "/api/share/import";
  const send = (server, body, path, headers = {}) => fetch(server.url + path, {
    method: "POST", headers: { "content-type": "application/json", ...headers },
    body, signal: AbortSignal.timeout(5_000),
  });
  const post = (input, path = route + "?preview=1", headers = {}) => send(rust, JSON.stringify(input), path, headers);

  const team = JSON.parse(await readFile(new URL("../../../../shared/package-fixtures/full-team.v2.json", import.meta.url), "utf8"));
  team.package.skills.entries[0].files = [{ path: "references/checklist.md", content: "# Checklist\n" }];
  const bot = { format: team.format, version: team.version, package: {
    id: "helper", release: "1.0.0", name: "Helper", tagline: "Answers questions.", summary: "A helpful bot.",
    category: "Community", author: { name: "MausBot user" }, license: "Unspecified", outcomes: ["Answers."],
    setupMinutes: 2, requirements: { apps: [], capabilities: [] }, team: { name: "Helper", leader: "helper" },
    agents: [{ key: "helper", name: "Helper", soul: "Observe.\n---\nThen answer.", appearance: { color: "blue" }, skills: ["check"] }],
    skills: { version: 1, entries: [{ name: "check", description: "true", instructions: "---\nname: check\ndescription: true\n---\n# Check\n" }] },
  } };

  for (const [scope, source] of [["bot", bot], ["department", team]]) {
    const folder = writeShareFolder(parsePackageDocument(source), scope);
    const prefix = scope === "department" ? "exported/" : "";
    const files = Object.fromEntries(Object.entries(folder).map(([path, content]) => [
      prefix + path, typeof content === "string" ? content : `data:image/png;base64,${Buffer.from(content).toString("base64")}`,
    ]));
    if (scope === "department") files[`${prefix}skills/pricing-policy/references/unlisted.md`] = "unlisted content";
    const reference = readShareFolder(files);
    assert.equal(reference.kind, "package");
    const node = await send(upstream.info, JSON.stringify({ files }), route + "?preview=1");
    const expected = await node.json();
    assert.equal(node.status, 200, JSON.stringify(expected));
    assert.deepEqual(expected, { details: JSON.parse(JSON.stringify(packageDetails(reference.document, reference.scope))) });
    const response = await post({ files });
    const body = await response.json();
    assert.equal(response.status, 200, JSON.stringify(body));
    assert.deepEqual(body, expected);
    const avatar = Object.keys(files).find((name) => name.endsWith(".png"));
    if (avatar) {
      const invalidPicture = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0, 0, 0, 0, 0]);
      const invalid = { ...files, [avatar]: "data:image/png;base64," + invalidPicture.toString("base64") };
      assert.throws(() => readShareFolder(invalid));
      assert.equal((await post({ files: invalid })).status, 400);
    }
    assert.equal((await post({ files }, route)).status, 404);
    const denied = await post({ files }, route + "?preview=1", {
      origin: "https://untrusted.invalid", "sec-fetch-site": "cross-site",
    });
    assert.equal(denied.status, (await get(rust, "/api/auth/session", {
      origin: "https://untrusted.invalid", "sec-fetch-site": "cross-site",
    })).status);
    assert.ok(denied.status >= 400);
  }

  const manifest = writeShareFolder(parsePackageDocument(bot), "bot")["bot.md"];
  assert.match(manifest, /^botmrr: 2$/m);
  const fixture = (name) => readFile(new URL("../../../../shared/package-fixtures/" + name, import.meta.url), "utf8");
  const legacyMarkdown = await fixture("legacy-botmrr.v1.md");
  const legacyPackage = await fixture("legacy-team.v1.json");
  const legacyTeam = createTeamManifest({ name: "Ops team", memberIds: ["ada"] }, [{
    id: "ada", name: "Ada", title: "Ops lead", description: "Coordinates releases", color: "cyan",
  }]);
  const legacyRoom = { name: "Legacy room", defaultResponder: { kind: "member", member: legacyTeam.team.members[0].key } };
  for (const [path, content] of [
    ["botmrr.md", legacyMarkdown],
    ["bot.md", legacyMarkdown],
    ["exported/team.md", legacyMarkdown],
    ["exported/signal.openmaus.json", legacyPackage],
    ["team.mausteam.json", JSON.stringify(legacyTeam)],
    ["exported/team.mausteam.json", JSON.stringify({ ...legacyTeam, version: 1,
      team: { ...legacyTeam.team, description: "  Operations  ", room: legacyRoom } })],
  ]) {
    const files = { [path]: content };
    const node = await send(upstream.info, JSON.stringify({ files }), route + "?preview=1");
    const expected = await node.json();
    assert.equal(node.status, 200, JSON.stringify(expected));
    const rustResponse = await post({ files });
    const observed = await rustResponse.json();
    assert.equal(rustResponse.status, 200, path + " " + JSON.stringify(observed));
    assert.deepEqual(observed, expected, path);
  }
  for (const content of [
    legacyMarkdown.replace("## Activation", "## Removed"),
    legacyMarkdown.replace("description: Check sources before writing.", "description: Mismatch"),
    legacyMarkdown.replace("chiefOfStaff: scout", "chiefOfStaff: nonexistent"),
    legacyMarkdown.replace(/^license:.*\n/m, ""),
  ]) {
    const input = { files: { "botmrr.md": content } };
    assert.equal((await send(upstream.info, JSON.stringify(input), route + "?preview=1")).status, 400);
    assert.equal((await post(input)).status, 400);
  }
  const skill = bot.package.skills.entries[0].instructions;
  for (const [name, input] of [
    ["YAML alias", { files: { "bot.md": manifest.replace("botmrr: 2", "botmrr: &version 2\nunknown: *version"), "skills/check/SKILL.md": skill } }],
    ["duplicate field", { files: { "bot.md": manifest.replace("botmrr: 2", "botmrr: 2\nbotmrr: 2"), "skills/check/SKILL.md": skill } }],
    ["missing skill", { files: { "bot.md": manifest } }],
    ["remote source", { url: "https://untrusted.invalid/template" }],
    ["local filesystem source", { path: root }],
  ]) {
    assert.equal((await post(input)).status, 400, name);
  }
  for (const sidecar of ["../private.txt", "references/../private.txt", "refs\\private.txt", ".git/config", "CON.txt", "tokens.json"]) {
    const files = {
      "bot.md": manifest.replace("botmrr: 2", "botmrr: 2\nskillFiles:\n  check: [" + JSON.stringify(sidecar) + "]"),
      "skills/check/SKILL.md": skill,
      ["skills/check/" + sidecar]: "private fixture",
    };
    assert.equal((await post({ files })).status, 400, sidecar);
  }
  const doubleFile = '{"files":{"bot.md":"duplicate","bot.md":' + JSON.stringify(manifest) +
    ',"skills/check/SKILL.md":' + JSON.stringify(skill) + '}}';
  assert.equal((await send(rust, doubleFile, route + "?preview=1")).status, 400);
  const manyFiles = Object.fromEntries(Array.from({ length: 1_201 }, (_, index) => ["unlisted-" + index, ""]));
  assert.equal((await post({ files: manyFiles })).status, 400);
  const deep = manifest.replace("botmrr: 2", "botmrr: 2\nunknown: " + "[".repeat(40) + "1" + "]".repeat(40));
  assert.equal((await post({ files: { "bot.md": deep, "skills/check/SKILL.md": skill } })).status, 413);
  assert.equal((await post({ files: { "bot.md": manifest + "x".repeat(4 * 1024 * 1024) } })).status, 413);
  const crowd = structuredClone(bot);
  crowd.package.agents = Array.from({ length: 50 }, (_, index) => ({
    key: "helper-" + index, name: "Helper " + index, appearance: { color: "blue" },
  }));
  crowd.package.team.leader = "helper-0";
  const unexpanded = writeShareFolder(parsePackageDocument(crowd), "department");
  const repeatedPicture = unexpanded["team.md"].replaceAll("color: blue", "color: blue\n      avatar: avatars/shared.png");
  assert.equal(repeatedPicture.match(/avatar: avatars\/shared\.png/g)?.length, 50);
  const picture = Buffer.alloc(64 * 1024);
  Buffer.from("89504e470d0a1a0a", "hex").copy(picture);
  assert.equal((await post({ files: {
    ...unexpanded, "team.md": repeatedPicture, "avatars/shared.png": "data:image/png;base64," + picture.toString("base64"),
  } })).status, 413, "a shared upload must stay bounded when expanded for each bot");
  assert.equal((await get(rust, "/api/health")).status, 200);
});

test("the Rust backend serves a validated community catalog from disk", { timeout: 15_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-catalog-"));
  t.after(() => removeTempDir(root));
  await writeFile(join(root, "environment-id"), randomUUID());
  const env = { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" };
  const route = "/api/team-library/catalog";
  const source = {
    format: "openmaus.catalog", version: 1, repositoryUrl: "https://untrusted.invalid",
    teams: Array.from({ length: 500 }, (_, index) => {
      const slug = `sample-${index}`;
      return {
        slug, name: ` Sample ${index} `, summary: " An offline fixture ", category: " Engineering ",
        outcome: " A template ", setupMinutes: 15, featured: false,
        folder: `teams/${slug}`, kind: "bot", package: `packages/${slug}.md`,
        manifest: `teams/${slug}/team.mausteam.json`, readme: `teams/${slug}/README.md`,
        members: 1, skills: [`teams/${slug}/skills/release/SKILL.md`], requires: { apps: [" GitHub "] },
        author: { name: " Author\nName\u200b " }, privateMetadata: "fixture-private-field",
      };
    }),
  };
  const avatarPath = "teams/sample-0/avatars/guide.png";
  source.teams[0].avatars = [
    { key: "guide", name: " Guide ", color: "purple", mascotBody: "cursor", picture: avatarPath },
    { key: "missing", name: "No downloaded picture", color: "blue", picture: "https://untrusted.invalid/asset" },
    { key: "bad", name: "Wrong image type", color: "blue" },
    { key: "bad key", name: "Invalid face", color: "red" },
  ];
  const png = Uint8Array.of(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00);
  const downloads = [];
  const expected = await withCatalogPictures(parseTeamCatalog(source), async (url) => {
    downloads.push(url);
    return new Response(png);
  });
  assert.deepEqual(downloads, [`https://raw.githubusercontent.com/milind-soni/openmausbot-teams/main/${avatarPath}`]);
  const local = structuredClone(source);
  local.teams[0].avatars[0].picture = expected.teams[0].avatars[0].picture;
  local.teams[0].avatars[2].picture = `data:image/jpeg;base64,${Buffer.from(png).toString("base64")}`;
  const snapshot = join(root, "catalog.json");
  await writeFile(snapshot, JSON.stringify(local));
  const rust = await startRust(t, { ...env, OMB_COMMUNITY_CATALOG: snapshot });
  const received = await get(rust, route);
  assert.deepEqual(received, { status: 200, type: "application/json", body: expected });
  const crossOrigin = { origin: "https://untrusted.invalid", "sec-fetch-site": "cross-site" };
  const refusal = await get(rust, route, crossOrigin);
  assert.ok(refusal.status >= 400);
  assert.deepEqual(refusal, await get(rust, "/api/auth/session", crossOrigin));
  const unavailable = { status: 502, type: "application/json", body: { error: "The team library is unavailable" } };
  await waitForExit(rust.child, { signal: "SIGTERM" });
  const uncached = await startRust(t, env);
  assert.deepEqual(await get(uncached, route), unavailable);
  await waitForExit(uncached.child, { signal: "SIGTERM" });
  const badCatalogs = [
    ["escapes", JSON.stringify({ ...source, teams: [{ ...source.teams[0], manifest: "teams/sample-0/../private.mausteam.json" }] })],
    ["duplicate", JSON.stringify({ ...source, teams: [source.teams[0], source.teams[0]] })],
    ["oversized", JSON.stringify({ ...source, ignoredField: "x".repeat(2_000_000) })],
  ];
  for (const [name, input] of badCatalogs) {
    const path = join(root, `${name}.json`);
    await writeFile(path, input);
    const invalid = await startRust(t, { ...env, OMB_COMMUNITY_CATALOG: path });
    assert.deepEqual(await get(invalid, route), unavailable, name);
    assert.equal((await get(invalid, "/api/health")).status, 200);
    await waitForExit(invalid.child, { signal: "SIGTERM" });
  }
});

test("the offline team preview matches Node's legacy manifests and stays inside the catalog root", {
  skip: process.platform === "win32", timeout: 15_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-team-preview-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const library = join(root, "community");
  const outside = join(root, "outside");
  await mkdir(library);
  await mkdir(outside);
  await writeFile(join(root, "environment-id"), randomUUID());
  const exported = createTeamManifest({ name: "Ops desk", memberIds: ["ada"] }, [{
    id: "ada", name: "Ada", title: "Ops lead", description: "Coordinates releases", color: "cyan",
  }]);
  const legacy = {
    ...exported, version: 1,
    team: { ...exported.team, description: "  Ship safely  ", members: [{
      ...exported.team.members[0], title: null, soul: " Observe first.\n", id: "private-id", fullAccess: true,
      appearance: { color: "cyan", mascotBody: " cursor ", avatar: "private-avatar" },
    }], room: { name: " Room ", defaultResponder: { kind: "future-kind", member: "missing" } } },
  };
  const documents = new Map([
    ["legacy", legacy], ["exported", exported],
    ["unknown-member", { ...legacy, team: { ...legacy.team, room: {
      ...legacy.team.room, defaultResponder: { kind: "auto", member: "missing" },
    } } }],
    ["duplicate-member", { ...exported, team: { ...exported.team, members: Array(2).fill(exported.team.members[0]) } }],
    ["unlisted", exported], ["has-package", exported],
  ]);
  const source = { format: "openmaus.catalog", version: 1, teams: [
    ...[...documents.keys()].filter((slug) => slug !== "unlisted"), "file-link", "dir-link", "oversized",
  ].map((slug) => ({
    slug, name: slug, summary: "Example", category: "Engineering", members: 1, skills: [],
    manifest: `teams/${slug}/team.mausteam.json`, readme: `teams/${slug}/README.md`,
    ...(slug === "has-package" ? { package: "packages/has-package.md" } : {}),
  })) };
  const snapshot = join(library, "catalog.json");
  await writeFile(snapshot, JSON.stringify(source));
  for (const [slug, manifest] of documents) {
    const dir = join(library, "teams", slug);
    await mkdir(dir, { recursive: true });
    await writeFile(join(dir, "team.mausteam.json"), JSON.stringify(manifest));
  }
  const outsideTeam = join(outside, "team.mausteam.json");
  await writeFile(outsideTeam, JSON.stringify(exported));
  const fileLink = join(library, "teams", "file-link");
  await mkdir(fileLink);
  await symlink(outsideTeam, join(fileLink, "team.mausteam.json"));
  await symlink(outside, join(library, "teams", "dir-link"), "dir");
  const oversized = join(library, "teams", "oversized");
  await mkdir(oversized);
  await writeFile(join(oversized, "team.mausteam.json"), JSON.stringify(exported).padEnd(1_000_001));
  rust = await startRust(t, { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", OMB_COMMUNITY_CATALOG: snapshot });
  const preview = (slug, headers) => get(rust, `/api/team-library/teams/${slug}`, headers);
  const reference = (slug) => fetchLibraryTeam(slug, async (url) => {
    if (url === TEAM_LIBRARY_CATALOG_URL) return Response.json(source);
    assert.equal(url, `${TEAM_LIBRARY_RAW_ROOT}/teams/${slug}/team.mausteam.json`);
    return Response.json(documents.get(slug));
  });
  for (const slug of ["exported", "legacy"]) {
    assert.deepEqual(await preview(slug), { status: 200, type: "application/json", body: await reference(slug) });
  }
  assert.equal((await preview("unlisted")).status, 404);
  assert.equal((await preview("exported", { origin: "https://untrusted.invalid" })).status, 403);
  for (const slug of ["unknown-member", "duplicate-member"]) await assert.rejects(reference(slug));
  for (const slug of ["unknown-member", "duplicate-member", "file-link", "dir-link", "oversized", "has-package"]) {
    assert.deepEqual(await preview(slug), {
      status: 502, type: "application/json", body: { error: "The team could not be loaded" },
    }, slug);
  }
  assert.equal(await readFile(outsideTeam, "utf8"), JSON.stringify(exported));
});

test("Electron's existing probe verifies the Rust child and its mounted assets", { timeout: 60_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-desktop-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const ui = join(root, "ui");
  const rustData = join(root, "rust");
  const emptyUi = join(root, "incomplete-ui");
  await mkdir(join(ui, "assets"), { recursive: true });
  await mkdir(rustData);
  await mkdir(emptyUi);
  const pages = [
    ["/", "index.html", "<html><script src='/assets/readiness.js'></script></html>"],
    ["/assets/readiness.js", "assets/readiness.js", "globalThis.readinessFixture = true;"],
  ];
  for (const [, file, body] of pages) await writeFile(join(ui, file), body);

  const largeRoute = "/assets/large.bin";
  const largeFile = join(ui, largeRoute.slice(1));
  const largeSize = 32 * 1024 * 1024;
  await writeFile(largeFile, "OpenMausBot static streaming fixture");
  await truncate(largeFile, largeSize);

  const token = randomBytes(32).toString("base64url");
  const upstream = await launchVerificationServer(
    { OMB_TEST_DESKTOP_OWNER_TOKEN: token, OMB_DEV_TRUST_LOCAL_BROWSER: "0" },
    undefined, undefined, undefined, undefined, undefined, [], undefined, ui,
  );
  t.after(() => upstream.close());
  const node = upstream.info;
  const environmentId = await readFile(join(node.dataDir, "environment-id"), "utf8");
  await writeFile(join(rustData, "environment-id"), environmentId, { mode: 0o600 });
  const env = {
    OMB_DATA_DIR: rustData, OMB_STATIC_DIR: ui, OMB_DESKTOP_PARENT: "1",
    OMB_LICENSE_KEY: "omb1.not.real", OMB_ENTERPRISE_DIR: join(root, "missing-enterprise"),
  };
  rust = await startRust(t, env);

  assert.equal((await identity(node)).outcome, "ready");
  assert.equal((await identity(rust)).outcome, "ready");
  assert.equal((await identity(rust, node.pid)).outcome, "foreign-owner");

  const read = async (server, route) => {
    const reply = await fetch(server.url + route, { signal: AbortSignal.timeout(3_000) });
    assert.equal(reply.status, 200);
    return {
      body: await reply.text(),
      headers: Object.fromEntries(
        ["content-type", "content-security-policy", "x-frame-options", "referrer-policy", "cache-control"]
          .map((name) => [name, reply.headers.get(name)]),
      ),
    };
  };
  for (const [route, , body] of pages) {
    const expected = await read(node, route);
    assert.equal(expected.body, body);
    assert.deepEqual(await read(rust, route), expected);
  }
  const readLarge = async (server, etag) => {
    const reply = await fetch(server.url + largeRoute, {
      headers: etag ? { "if-none-match": etag } : undefined,
      signal: AbortSignal.timeout(10_000),
    });
    const hash = createHash("sha256");
    let bytes = 0;
    for await (const chunk of reply.body ?? []) {
      hash.update(chunk);
      bytes += chunk.length;
    }
    return {
      status: reply.status,
      etag: reply.headers.get("etag"),
      length: reply.headers.get("content-length"),
      cache: reply.headers.get("cache-control"),
      type: reply.headers.get("content-type"),
      bytes,
      digest: hash.digest("hex"),
    };
  };
  const large = await readLarge(node);
  assert.equal(large.status, 200);
  assert.equal(large.bytes, largeSize);
  assert.equal(large.length, String(largeSize));
  assert.equal(large.type, "application/octet-stream");
  assert.equal(large.cache, "public, max-age=31536000, immutable");
  assert.ok(large.etag?.startsWith("W/"));
  assert.deepEqual(await readLarge(rust), large);
  const unchanged = await readLarge(node, large.etag);
  assert.equal(unchanged.status, 304);
  assert.equal(unchanged.bytes, 0);
  assert.deepEqual(await readLarge(rust, large.etag), unchanged);

  const shell = pages[0][2];
  for (const route of ["/rail", "/point", "/settings/advanced", "/index.html", "/../assets/readiness.js"]) {
    const expected = await read(node, route);
    assert.equal(expected.body, route === "/../assets/readiness.js" ? pages[1][2] : shell);
    assert.deepEqual(await read(rust, route), expected);
  }

  const localHealth = await get(node, "/api/health");
  assert.equal(localHealth.body.pid, node.pid);
  const { app, static: hasAssets } = localHealth.body;
  assert.equal(hasAssets, true);
  assert.deepEqual(await get(rust, "/api/health"), {
    status: localHealth.status, type: localHealth.type, body: { app, pid: rust.pid, static: hasAssets },
  });

  const browser = (server, proof) => ({
    origin: server.url,
    "sec-fetch-site": "same-origin",
    ...(proof ? { [ownerHeader]: proof } : {}),
  });
  for (const target of ["/api/health", "/api/auth/session", "/api/edition"]) {
    const expected = await get(node, target, browser(node));
    assert.deepEqual(await get(rust, target, browser(rust, token)), expected);
  }
  assert.deepEqual(await get(rust, "/api/auth/session"), await get(node, "/api/auth/session"));
  const { sessionCookieName } = await importUpstream("server/request-auth.ts");
  const sessionWithCookies = (server, cookies) => {
    const origin = new URL(server.url);
    const name = sessionCookieName(Number(origin.port), environmentId.trim());
    const headers = ["Host", origin.host, ...cookies.flatMap((cookie) => ["Cookie", cookie(name)])];
    return new Promise((resolve, reject) => {
      const request = getHttp(new URL("/api/auth/session", origin), { headers, signal: AbortSignal.timeout(3000) }, (response) => {
        response.resume();
        response.once("end", () => resolve(response.statusCode));
        response.once("error", reject);
      });
      request.once("error", reject);
    });
  };
  const expired = (name) => `${name}=omb_sess_fixture_expired`;
  const empty = (name) => `${name}=`;
  for (const [cookies, expected] of [
    [[() => "preference=compact", expired], 401],
    [[empty, expired], 401],
    [[expired, empty], 200],
  ]) {
    assert.equal(await sessionWithCookies(node, cookies), expected);
    assert.equal(await sessionWithCookies(rust, cookies), expected);
  }

  for (const target of ["/api/edition", "/api/edition?probe=1"]) {
    const expected = await get(node, target);
    assert.deepEqual(expected, {
      status: 200, type: "application/json", body: { edition: "oss", features: [] },
    });
    assert.deepEqual(await get(rust, target), expected);
  }

  const granted = await get(node, "/api/auth/session", browser(node, token));
  assert.equal(granted.status, 200);
  rust.child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token }) + "\n");
  const until = Date.now() + 3_000;
  for (;;) {
    const observed = await get(rust, "/api/auth/session", browser(rust, token));
    if (observed.status === 200 || Date.now() >= until) {
      assert.deepEqual(observed, granted);
      break;
    }
    assert.equal(observed.status, 401);
    await new Promise((resolve) => setTimeout(resolve, 25));
  }

  assert.deepEqual(
    await get(rust, "/api/edition", browser(rust, token)),
    await get(node, "/api/edition", browser(node, token)),
  );
  for (const route of ["/api/license", "/api/fleet", "/api/health/hosted"]) {
    const response = await fetch(rust.url + route, {
      headers: browser(rust, token), signal: AbortSignal.timeout(3_000),
    });
    assert.equal(response.status, 404, route);
    await response.arrayBuffer();
  }

  const refusals = [
    () => ({ [ownerHeader]: token, origin: "https://fixture.invalid", "sec-fetch-site": "cross-site" }),
    (server) => ({ ...browser(server, token), origin: "http://localhost:12345" }),
    (server) => ({ ...browser(server, token), "sec-fetch-site": "same-site" }),
    (server) => browser(server, "x".repeat(43)),
    () => ({ "x-forwarded-for": "127.0.0.1" }),
    (server) => ({ authorization: "Bearer omb_sess_unknown", ...browser(server, token) }),
    (server) => ({
      cookie: `omb_session_${new URL(server.url).port}_${environmentId.replace(/[^a-z0-9]/gi, "").slice(0, 12)}=unknown`,
      ...browser(server, token),
    }),
    () => ({ "x-openmausbot-companion-auth": "unverified" }),
  ];
  for (const headers of refusals) {
    for (const target of ["/api/auth/session", "/api/health", "/api/edition"]) {
      const expected = await get(node, target, headers(node));
      if (target !== "/api/health") assert.ok(expected.status >= 400);
      else assert.deepEqual(expected.body, { app: "openmausbot" });
      assert.deepEqual(await get(rust, target, headers(rust)), expected);
    }
  }

  const incompleteData = join(root, "incomplete-data");
  await mkdir(incompleteData);
  await writeFile(join(incompleteData, "environment-id"), environmentId);
  const incomplete = await startRust(t, {
    ...env,
    OMB_DATA_DIR: incompleteData,
    OMB_STATIC_DIR: emptyUi,
    OMB_TEST_DESKTOP_OWNER_TOKEN: token,
  });
  assert.equal((await get(incomplete, "/api/health")).body.static, false);
  assert.equal((await identity(incomplete)).outcome, "foreign-owner");
  incomplete.child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: "invalid" }) + "\n");
  assert.equal((await get(incomplete, "/api/auth/session", browser(incomplete, token))).status, 401);
  await waitForExit(incomplete.child, { signal: "SIGTERM" });
  assert.equal((await identity(incomplete)).outcome, "exited");

  const occupied = spawn(binary, [], {
    env: { ...env, OMB_PORT: new URL(rust.url).port },
    stdio: ["ignore", "ignore", "pipe"],
  });
  t.after(() => waitForExit(occupied, { signal: "SIGTERM" }));
  const [code] = await once(occupied, "exit", { signal: AbortSignal.timeout(3_000) });
  assert.notEqual(code, 0);
  assert.equal((await identity(rust)).outcome, "ready");
  assert.equal(await readFile(join(rustData, "environment-id"), "utf8"), environmentId);
});

test("the workspace banner requires desktop owner proof for writes", { timeout: 30_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-banner-"));
  let rust;
  t.after(async () => {
    await waitForExit(rust?.child, { signal: "SIGTERM" });
    await removeTempDir(root);
  });
  const token = randomBytes(32).toString("base64url");
  const upstream = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: token });
  t.after(() => upstream.close());
  await writeFile(join(root, "environment-id"), randomUUID());
  const node = upstream.info;
  rust = await startRust(t, { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" });
  rust.child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token }) + "\n");
  const browser = (server, proof = token) => ({
    origin: server.url, "sec-fetch-site": "same-origin", [ownerHeader]: proof,
  });
  const deadline = Date.now() + 3_000;
  for (;;) {
    const granted = await get(rust, "/api/auth/session", browser(rust));
    if (granted.status === 200) break;
    assert.ok(Date.now() < deadline, "Rust did not receive the desktop owner grant");
    await new Promise((resolve) => setTimeout(resolve, 25));
  }

  const path = "/api/workspace/banner";
  const png = await readFile(upstreamPath("server/testing/fixtures/banner-metadata.png"));
  const request = async (server, method, headers) => {
    const response = await fetch(server.url + path, {
      method, headers, ...(method === "PUT" ? { body: png } : {}), signal: AbortSignal.timeout(3_000),
    });
    return {
      status: response.status,
      type: response.headers.get("content-type"),
      body: method === "GET" && response.ok
        ? Buffer.from(await response.arrayBuffer())
        : await response.json(),
    };
  };
  const denied = async (method) => {
    for (const headers of [
      () => ({}),
      () => ({ [ownerHeader]: "x".repeat(43) }),
      (server) => browser(server, "x".repeat(43)),
      (server) => ({ ...browser(server), "sec-fetch-site": "same-site" }),
    ]) {
      const expected = await request(node, method, headers(node));
      assert.ok([401, 403].includes(expected.status), JSON.stringify(expected));
      assert.deepEqual(await request(rust, method, headers(rust)), expected);
    }
  };

  await denied("PUT");
  for (const server of [node, rust]) assert.equal((await request(server, "GET")).status, 404);
  for (const server of [node, rust]) {
    const saved = await request(server, "PUT", browser(server));
    assert.equal(saved.status, 200, JSON.stringify(saved));
    assert.equal(saved.body.banner.width, 12);
    assert.equal(saved.body.banner.height, 6);
  }
  const picture = await request(node, "GET");
  assert.equal(picture.status, 200);
  assert.deepEqual(await request(rust, "GET"), picture);
  await denied("DELETE");
  for (const server of [node, rust]) {
    assert.deepEqual(await request(server, "GET"), picture);
    assert.deepEqual(await request(server, "DELETE", { [ownerHeader]: token }), {
      status: 200, type: "application/json", body: { banner: null },
    });
    assert.equal((await request(server, "GET")).status, 404);
  }
});

test("the production banner survives failed publication, process exit, and Node switchback", {
  skip: process.platform === "win32", timeout: 45_000,
}, async (t) => {
  const token = randomBytes(32).toString("base64url");
  const env = { OMB_TEST_DESKTOP_OWNER_TOKEN: token, OMB_DEV_TRUST_LOCAL_BROWSER: "0" };
  const upstream = await launchVerificationServer(env);
  const { dataDir, url } = upstream.info;
  const children = [];
  const outside = await mkdtemp(join(tmpdir(), "omb-banner-outside-"));
  t.after(async () => {
    await Promise.all(children.map((child) => waitForExit(child, { signal: "SIGTERM" })));
    await upstream.close();
    await removeTempDir(outside);
  });

  const banner = "/api/workspace/banner";
  const marker = join(dataDir, "workspace-banner.json");
  const attachments = join(dataDir, "attachments");
  const request = async (base, method, image) => fetch(base + banner, {
    method, ...(image !== undefined ? { body: image } : {}), headers: { [ownerHeader]: token }, signal: AbortSignal.timeout(3_000),
  });
  const put = async (base, extension) => {
    const image = await readFile(upstreamPath("server/testing/fixtures/banner-metadata." + extension));
    const response = await request(base, "PUT", image);
    const body = await response.json();
    assert.equal(response.status, 200, JSON.stringify(body));
    return `"${body.banner.version}"`;
  };
  const observe = async (base, etag, type) => {
    const response = await request(base, "GET");
    assert.equal(response.status, 200);
    assert.equal(response.headers.get("etag"), etag);
    assert.equal(response.headers.get("content-type"), type);
    return Buffer.from(await response.arrayBuffer());
  };
  const startOwnedRust = async () => {
    const rust = await startRust(t, { OMB_DATA_DIR: dataDir, OMB_DESKTOP_PARENT: "1" });
    children.push(rust.child);
    rust.child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token }) + "\n");
    await waitFor(async () => (await get(rust, "/api/auth/session", {
      origin: rust.url, "sec-fetch-site": "same-origin", [ownerHeader]: token,
    })).status === 200, 3_000);
    return rust;
  };

  const nodeEtag = await put(url, "png");
  const nodeBytes = await observe(url, nodeEtag, "image/png");
  await waitForExit(upstream.child, { signal: "SIGTERM" });
  const rust = await startOwnedRust();
  assert.deepEqual(await observe(rust.url, nodeEtag, "image/png"), nodeBytes);

  const sentinel = join(outside, "untouched");
  await writeFile(sentinel, "outside workspace");
  await symlink(sentinel, marker + ".tmp");
  const rustEtag = await put(rust.url, "webp");
  assert.equal(await readFile(sentinel, "utf8"), "outside workspace");
  assert.notEqual(rustEtag, nodeEtag);
  const rustBytes = await observe(rust.url, rustEtag, "image/webp");
  const files = await readdir(attachments);
  assert.equal(files.length, 1);
  for (const file of [marker, join(attachments, files[0])]) {
    assert.equal((await stat(file)).mode & 0o777, 0o600);
  }

  await rename(marker, marker + ".saved");
  await mkdir(marker);
  for (const [method, image] of [["PUT", nodeBytes], ["DELETE"]]) {
    const refused = await request(rust.url, method, image);
    assert.equal(refused.status, 500);
    await refused.arrayBuffer();
  }
  assert.deepEqual(await readdir(attachments), files);
  await rmdir(marker);
  await rename(marker + ".saved", marker);
  await waitForExit(rust.child, { signal: "SIGKILL" });
  const restarted = await startOwnedRust();
  assert.deepEqual(await observe(restarted.url, rustEtag, "image/webp"), rustBytes);
  await waitForExit(restarted.child, { signal: "SIGTERM" });

  const port = await freePortBlock([0, 1]);
  const nodeEnv = verificationServerEnvironment({ ...env, OMB_VERIFY_LOOPBACK_ONLY: "1" }, dataDir, port);
  const source = upstreamPath(".");
  const node = spawn(process.execPath, verificationServerArgs(nodeEnv, source), {
    cwd: source, env: nodeEnv, stdio: ["ignore", "ignore", "inherit"],
  });
  children.push(node);
  const resumed = `http://127.0.0.1:${port}`;
  await waitFor(async () => {
    assert.equal(node.exitCode, null, "pinned Node exited before reading the Rust workspace");
    const health = await get({ url: resumed }, "/api/health").catch(() => null);
    return health?.body.pid === node.pid;
  }, 15_000);
  assert.deepEqual(await observe(resumed, rustEtag, "image/webp"), rustBytes);
  const final = await put(resumed, "png");
  assert.deepEqual(await observe(resumed, final, "image/png"), nodeBytes);
});

const run = promisify(execFile);
const LEASE_FILE = "openmausbot-server.lease";
const WORKSPACE_FILES = [
  "data-format.json", "bots.json", "groups.json", "messages.db", "messages.db-wal", "registry.db", "registry.db-wal",
];
const EMPTY_FILE = createHash("sha256").digest("hex");

async function workspaceDigests(dir) {
  const digests = {};
  for (const name of WORKSPACE_FILES) {
    digests[name] = await readFile(join(dir, name)).then(
      (bytes) => createHash("sha256").update(bytes).digest("hex"),
      (error) => {
        if (error.code === "ENOENT") return null;
        throw error;
      },
    );
  }
  return digests;
}

function assertUnchanged(before, after) {
  for (const name of WORKSPACE_FILES) {
    const initializedWal = name.endsWith("-wal") && before[name] === null && after[name] === EMPTY_FILE;
    assert.ok(initializedWal || before[name] === after[name], `${name} changed while Rust only read it`);
  }
}

async function leaveCommittedWal(database) {
  const writer = `const { DatabaseSync } = require("node:sqlite");
    const db = new DatabaseSync(${JSON.stringify(database)});
    db.exec("PRAGMA wal_autocheckpoint = 0; BEGIN; INSERT INTO thread_purges (thread_id, requested_at) VALUES ('wal-probe', 0); DELETE FROM thread_purges WHERE thread_id = 'wal-probe'; COMMIT;");
    process.kill(process.pid, "SIGKILL");`;
  await run(process.execPath, ["-e", writer]).then(
    () => assert.fail("the writer must die before closing its database"),
    (error) => assert.equal(error.signal, "SIGKILL"),
  );
  assert.ok((await stat(database + "-wal")).size > 0, "committed frames stay in the WAL");
}

async function leaseHolder(dir) {
  return readFile(join(dir, LEASE_FILE), "utf8").then((record) => JSON.parse(record).pid, (error) => {
    if (error.code === "ENOENT") return null;
    throw error;
  });
}

async function startOwnedReads(t, dir, owner) {
  const rust = await startRust(t, { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1" });
  rust.child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  await waitFor(async () => (await get(rust, "/api/auth/session", {
    origin: rust.url, "sec-fetch-site": "same-origin", [ownerHeader]: owner,
  })).status === 200, 3_000);
  return rust;
}

async function refusedStart(dir, env = {}) {
  const child = spawn(binary, [], {
    stdio: ["pipe", "pipe", "pipe"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1", ...env },
  });
  child.stdin.end();
  let output = "";
  child.stdout.on("data", (chunk) => { output += chunk; });
  child.stderr.on("data", (chunk) => { output += chunk; });
  let code;
  try {
    [code] = await once(child, "exit", { signal: AbortSignal.timeout(10_000) });
  } finally {
    if (child.exitCode === null && child.signalCode === null) await waitForExit(child, { signal: "SIGKILL" });
  }
  assert.notEqual(code, 0, output);
  assert.doesNotMatch(output, /openmausbot server on/);
  return output;
}

async function resumeWithNode(dir, owner, started) {
  const port = await freePortBlock([0, 1]);
  const env = verificationServerEnvironment({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
  }, dir, port);
  const source = upstreamPath(".");
  const node = spawn(process.execPath, verificationServerArgs(env, source), {
    cwd: source, env, stdio: ["ignore", "ignore", "inherit"],
  });
  started(node);
  const url = `http://127.0.0.1:${port}`;
  await waitFor(async () => {
    assert.equal(node.exitCode, null, "pinned Node exited before reading the workspace Rust served");
    const health = await get({ url }, "/api/health").catch(() => null);
    return health?.body.pid === node.pid;
  }, 15_000);
  return { node, url };
}

async function helloFrames(server, cursor, headers) {
  const frames = [];
  for (const since of [cursor, "stale:0"]) {
    const stream = await openSse(`${server.url}/api/events?window=1&frames=thread&since=${encodeURIComponent(since)}`, headers);
    try {
      const { cursor: current, ...hello } = await stream.until((frame) => frame.kind === "hello", 5_000);
      assert.equal(current, cursor);
      frames.push(hello);
    } finally {
      stream.close();
    }
  }
  return frames;
}

async function assertReadOnlySurface(server, bot, owner, { conversationWrites = false } = {}) {
  const headers = { [ownerHeader]: owner, "content-type": "application/json" };
  const conversation = [
    ["POST", `/api/bots/${bot.id}/bot-api`, { enabled: true }],
    ["POST", "/api/notifications/read-all", {}],
    ["POST", "/api/notifications/clear", {}],
  ];
  for (const [method, path, body] of [
    ["POST", `/api/bots/${bot.id}/messages`, { text: "hello", threadId: bot.threadId }],
    ["POST", `/api/bots/${bot.id}/tasks`, { title: "new", select: "invalid" }],
    ["PATCH", `/api/bots/${bot.id}`, { title: "renamed" }],
    ...conversationWrites ? [] : conversation,
  ]) {
    const response = await fetch(server.url + path, {
      method, headers, body: JSON.stringify(body), signal: AbortSignal.timeout(3_000),
    });
    const text = await response.text();
    if (conversationWrites && path.endsWith("/messages")) {
      assert.equal(response.status, 503, `${method} ${path}`);
      assert.deepEqual(JSON.parse(text), { error: "message dispatch is unavailable" });
      continue;
    }
    if (path.endsWith("/tasks")) {
      assert.equal(response.status, 400, `${method} ${path}`);
      assert.deepEqual(JSON.parse(text), { error: "select must be a boolean" });
      continue;
    }
    assert.ok([404, 405].includes(response.status), `${method} ${path} answered ${response.status}`);
  }
  for (const [method, path, body] of [
    ["POST", `/api/bots/${bot.id}/read`, { threadId: bot.threadId }],
    ["PATCH", `/api/bots/${bot.id}/tasks/${bot.threadId}`, { title: "renamed" }],
    ["POST", `/api/bots/${bot.id}/tasks/${bot.threadId}`, {}],
  ]) {
    const response = await fetch(server.url + path, {
      method, headers: { ...headers, origin: "http://127.0.0.1:1" },
      body: JSON.stringify(body), signal: AbortSignal.timeout(3_000),
    });
    assert.equal(response.status, 403, `${method} ${path}`);
    assert.equal((await response.json()).errorKey, "serverError.auth.crossOrigin", `${method} ${path}`);
  }
}

test("the default backend serves a Node format-2 workspace read-only under its lease and Node resumes it", {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "omb-owned-reads-"));
  let resumedNode;
  t.after(async () => {
    await waitForExit(resumedNode, { signal: "SIGTERM" });
    await removeTempDir(dir);
  });
  await run(process.execPath, [fileURLToPath(new URL("../../../../verification/fixtures/workspace-projection.mjs", import.meta.url)), dir], {
    timeout: 60_000,
  });
  await writeFile(join(dir, "environment-id"), randomUUID());
  const expected = JSON.parse(await readFile(join(dir, "expected.json"), "utf8"));
  const before = await workspaceDigests(dir);
  const owner = randomBytes(32).toString("base64url");
  const desktop = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };

  const rust = await startOwnedReads(t, dir, owner);
  assert.equal(await leaseHolder(dir), rust.pid);
  assert.equal((await get(rust, "/api/bots?messages=50", { "sec-fetch-site": "same-origin" })).status, 401);
  const snapshot = await get(rust, "/api/bots?messages=50", desktop);
  assert.equal(snapshot.status, 200);
  const { cursor, ...projection } = snapshot.body;
  assert.deepEqual(projection, expected.snapshot);
  const bot = projection.bots[0];
  const thread = await get(rust, `/api/threads/${bot.threadId}/messages`, desktop);
  assert.equal(thread.status, 200);
  assert.deepEqual(thread.body, expected.thread);
  assert.deepEqual(await helloFrames(rust, cursor, desktop), expected.events);
  await assertReadOnlySurface(rust, bot, owner);

  await waitForExit(rust.child, { signal: "SIGTERM" });
  assert.equal(rust.child.exitCode, 0);
  assert.equal(await leaseHolder(dir), null);
  assertUnchanged(before, await workspaceDigests(dir));

  const node = await resumeWithNode(dir, owner, (child) => { resumedNode = child; });
  const resumed = await get(node, "/api/bots?messages=50", desktop);
  assert.equal(resumed.status, 200);
  const { cursor: _resumedCursor, ...reopened } = resumed.body;
  assert.deepEqual(projection, reopened);
  const banner = await fetch(node.url + "/api/workspace/banner", {
    method: "PUT", headers: { [ownerHeader]: owner },
    body: await readFile(upstreamPath("server/testing/fixtures/banner-metadata.png")), signal: AbortSignal.timeout(3_000),
  });
  assert.equal(banner.status, 200, await banner.text());
});

test("the default backend matches Node's snapshot of a settled format-3 workspace without writing it", {
  skip: process.platform === "win32", timeout: 90_000,
}, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-owned-reads-settled-"));
  t.after(() => removeTempDir(root));
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-http", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 15_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  await leaveCommittedWal(join(root, "messages.db"));
  const owner = randomBytes(32).toString("base64url");
  const desktop = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  const node = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
  }, undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
    copyVerificationWorkspace(root, copy);
  });
  t.after(() => node.close());
  const before = await workspaceDigests(root);

  const rust = await startOwnedReads(t, root, owner);
  for (const path of ["/api/bots?messages=50", "/api/bots?messages=0", "/api/bots?messages=200&tail=20"]) {
    const [ours, theirs] = await Promise.all([get(rust, path, desktop), get({ url: node.info.url }, path, desktop)]);
    assert.equal(ours.status, theirs.status, path);
    const { cursor: _ours, ...rustProjection } = ours.body;
    const { cursor: _theirs, ...nodeProjection } = theirs.body;
    assert.deepEqual(rustProjection, nodeProjection, path);
  }
  const { body } = await get(rust, "/api/bots?messages=50", desktop);
  for (const bot of body.bots) {
    const [ours, theirs] = await Promise.all([
      get(rust, `/api/threads/${bot.threadId}/messages`, desktop),
      get({ url: node.info.url }, `/api/threads/${bot.threadId}/messages`, desktop),
    ]);
    assert.deepEqual(ours, theirs);
  }
  for (const server of [rust, { url: node.info.url }]) {
    const burst = await Promise.all(Array.from({ length: 32 }, () =>
      get(server, `/api/threads/${body.bots[0].threadId}/messages`, desktop)));
    assert.deepEqual(burst.map(({ status }) => status), Array(32).fill(200), `${server.url}: concurrent transcript reads must queue, not fail`);
  }
  await assertReadOnlySurface(rust, body.bots[0], owner, { conversationWrites: true });
  await waitForExit(rust.child, { signal: "SIGTERM" });
  assert.equal(rust.child.exitCode, 0);
  assert.equal(await leaseHolder(root), null);
  assertUnchanged(before, await workspaceDigests(root));
});

const DEFAULT_WRITE_ROUTES = [
  "DELETE /api/attachments/{name}", "DELETE /api/auth/pairing/{id}", "DELETE /api/auth/sessions/{id}", "DELETE /api/bot-moves/{id}", "DELETE /api/bots/{id}",
  "DELETE /api/bots/{id}/skills-library/{name}", "DELETE /api/bots/{id}/skills/{name}", "DELETE /api/bots/{id}/skills/{name}/all-bots", "DELETE /api/bots/{id}/tasks/{thread}/share",
  "DELETE /api/calendar-calls/{*rest}", "DELETE /api/groups/cross-department", "DELETE /api/groups/default", "DELETE /api/groups/order", "DELETE /api/groups/{id}", "DELETE /api/groups/{id}/tasks/{thread}", "DELETE /api/move/freeze", "DELETE /api/phones", "DELETE /api/phones/{*rest}", "DELETE /api/push/activity", "DELETE /api/push/device",
  "DELETE /api/push/presence", "DELETE /api/routines/{*rest}", "DELETE /api/skill-burgers/{name}", "DELETE /api/themes", "DELETE /api/themes/{*rest}", "DELETE /api/webhooks/{*rest}", "DELETE /api/workspace-backup/{*rest}",
  "DELETE /api/workspace/banner", "PATCH /api/bots/{id}/profile", "PATCH /api/bots/{id}/skills/{name}", "PATCH /api/bots/{id}/tasks/{thread}", "PATCH /api/bots/{id}/tasks/{thread}/share",
  "PATCH /api/calendar-calls/{*rest}", "PATCH /api/groups/cross-department", "PATCH /api/groups/default", "PATCH /api/groups/order", "PATCH /api/groups/{id}", "PATCH /api/groups/{id}/setup", "PATCH /api/groups/{id}/tasks/{thread}", "PATCH /api/phones", "PATCH /api/phones/{*rest}", "PATCH /api/push/activity", "PATCH /api/push/device",
  "PATCH /api/push/presence", "PATCH /api/routines/{*rest}", "PATCH /api/skill-burgers/{name}", "PATCH /api/skills-library/{name}", "PATCH /api/themes", "PATCH /api/themes/{*rest}", "PATCH /api/webhooks/{*rest}",
  "PATCH /api/workspace-backup/{*rest}", "POST /api/attachment-storage", "POST /api/attachments", "POST /api/auth/logout", "POST /api/auth/pair", "POST /api/auth/pairing",
  "POST /api/auth/stream-ticket", "POST /api/bot-moves/{id}", "POST /api/bots", "POST /api/bots/{id}/active-branch", "POST /api/bots/{id}/bot-api", "POST /api/bots/{id}/bot-api/{action}",
  "POST /api/bots/{id}/messages", "POST /api/bots/{id}/read", "POST /api/bots/{id}/skill-template", "POST /api/bots/{id}/skills", "POST /api/bots/{id}/skills/{name}/all-bots",
  "POST /api/bots/{id}/skills/{name}/share", "POST /api/bots/{id}/tasks", "POST /api/bots/{id}/tasks/{thread}", "POST /api/bots/{id}/tasks/{thread}/forks",
  "POST /api/bots/{id}/tasks/{thread}/share", "POST /api/bots/{id}/tasks/{thread}/title", "POST /api/calendar-calls", "POST /api/diagnostics/launch",
  "POST /api/diagnostics/storage/measure", "POST /api/files", "POST /api/groups", "POST /api/groups/cross-department", "POST /api/groups/default", "POST /api/groups/{id}/holds", "POST /api/groups/{id}/read", "POST /api/groups/{id}/tasks", "POST /api/groups/{id}/tasks/{thread}", "POST /api/groups/{id}/tasks/{thread}/forks", "POST /api/move/freeze",
  "POST /api/notifications/clear", "POST /api/notifications/read-all", "POST /api/notifications/{id}/read", "POST /api/pair", "POST /api/phones", "POST /api/phones/{*rest}",
  "POST /api/push/activity", "POST /api/push/device", "POST /api/push/presence", "POST /api/routine-runs/{*rest}", "POST /api/routines", "POST /api/share/export", "POST /api/share/import",
  "POST /api/share/{id}/save", "POST /api/skill-burger-draft", "POST /api/skill-burger-summary", "POST /api/skill-burgers", "POST /api/skill-burgers/{name}/fix",
  "POST /api/skill-burgers/{name}/paths", "POST /api/skills-library", "POST /api/stop-line", "POST /api/themes", "POST /api/threads/{id}/messages/{message_id}/file",
  "POST /api/threads/{id}/messages/{message_id}/reactions", "POST /api/threads/{thread}/share-skill", "POST /api/threads/{thread}/undo", "POST /api/webhooks",
  "POST /api/workspace-backup/{*rest}", "PUT /api/bot-link", "PUT /api/bots/{id}/memory", "PUT /api/bots/{id}/skills-library", "PUT /api/bots/{id}/tasks/{thread}/share", "PUT /api/groups/order", "PUT /api/phones",
  "PUT /api/phones/{*rest}", "PUT /api/push/activity", "PUT /api/push/device", "PUT /api/push/presence", "PUT /api/themes", "PUT /api/themes/{*rest}", "PUT /api/time-zone",
  "PUT /api/usage/caps", "PUT /api/workspace-backup/{*rest}", "PUT /api/workspace/banner",
];

async function declaredWriteRoutes() {
  const sources = (await readdir(fileURLToPath(new URL("../../src", import.meta.url)), { recursive: true }))
    .filter((path) => path.endsWith(".rs"));
  const routes = new Set();
  for (const path of sources) {
    const text = await readFile(fileURLToPath(new URL(`../../src/${path}`, import.meta.url)), "utf8");
    for (let at = text.indexOf(".route("); at >= 0; at = text.indexOf(".route(", at + 1)) {
      let depth = 0, end = at + ".route".length;
      for (; end < text.length; end++) {
        if (text[end] === "(") depth++;
        else if (text[end] === ")" && --depth === 0) break;
      }
      const declaration = text.slice(at, end);
      const route = /"([^"]+)"/.exec(declaration)?.[1];
      if (!route?.startsWith("/api/")) continue;
      for (const [, method] of declaration.matchAll(/\b(post|put|patch|delete|any)\(/g)) {
        for (const verb of method === "any" ? ["POST", "PUT", "PATCH", "DELETE"] : [method.toUpperCase()]) routes.add(`${verb} ${route}`);
      }
    }
  }
  return [...routes].sort();
}

test("the default backend accepts only its allowlisted write routes", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const declared = await declaredWriteRoutes();
  assert.ok(declared.length >= 30, `found only ${declared.length} declared write routes`);
  const root = await mkdtemp(join(tmpdir(), "omb-owned-writes-"));
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-http", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 15_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const rust = await startOwnedReads(t, root, owner);
  t.after(() => removeTempDir(root));
  const before = await workspaceDigests(root);
  const accepted = [];
  for (const route of declared) {
    const [method, path] = route.split(" ");
    const response = await fetch(rust.url + path.replaceAll(/\{[^}]+\}/g, "route-probe"), {
      method, headers: { "sec-fetch-site": "same-origin", [ownerHeader]: owner, "content-type": "application/json" },
      body: path === "/api/move/freeze" ? '{"cloud":"no"}' : "{}", signal: AbortSignal.timeout(3_000),
    });
    const body = await response.text();
    if (path === "/api/internal/{*rest}") {
      assert.equal(response.status, 401, route);
      assert.deepEqual(JSON.parse(body), { error: "unauthorized" }, route);
      continue;
    }
    if (path === "/api/bot-moves/{id}/size") {
      assert.equal(response.status, 403, route);
      const desktop = await fetch(rust.url + path.replace("{id}", "route-probe"), {
        method, headers: { origin: rust.url, [ownerHeader]: owner },
        signal: AbortSignal.timeout(3_000),
      });
      assert.equal(desktop.status, 405, route);
      await desktop.body?.cancel();
      continue;
    }
    const refusal = {
      "/api/push/activity": [403, "Only a paired phone can register for alerts, and only for itself."],
      "/api/push/device": [403, "Only a paired phone can register for alerts, and only for itself."],
      "/api/push/presence": [403, "Only a paired phone can register for alerts, and only for itself."],
      "/api/bots/{id}/messages": [400, "text required"],
      "/api/bots/{id}/tasks": [404, "no such bot"],
    }[path];
    if (refusal) {
      assert.equal(response.status, refusal[0], route);
      assert.deepEqual(JSON.parse(body), { error: refusal[1] }, route);
    }
    const unresolvedPath = path.replaceAll(/\{[^}]+\}/g, "route-probe");
    const noRoute = JSON.stringify({ error: `no route: ${method} ${unresolvedPath}` });
    const unrouted = response.status === 405 || (response.status === 404 && (body === "" || body === noRoute));
    if (!unrouted) accepted.push(route);
  }
  assert.deepEqual(accepted, DEFAULT_WRITE_ROUTES);
  assertUnchanged(before, await workspaceDigests(root));
});

test("the default backend refuses unsupported layouts and forged delegation without claiming the workspace", {
  skip: process.platform === "win32", timeout: 60_000,
}, async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "omb-owned-reads-refused-"));
  t.after(() => removeTempDir(dir));
  await run(process.execPath, [fileURLToPath(new URL("../../../../verification/fixtures/workspace-projection.mjs", import.meta.url)), dir], {
    timeout: 60_000,
  });
  await writeFile(join(dir, "environment-id"), randomUUID());
  const before = await workspaceDigests(dir);

  const forged = `v1:${process.pid}:${randomUUID()}`;
  await refusedStart(dir, { OPENMAUSBOT_INTERNAL_DATA_DIR_LEASE: forged });
  assert.equal(await leaseHolder(dir), null);
  assertUnchanged(before, await workspaceDigests(dir));

  const marker = await readFile(join(dir, "data-format.json"));
  await writeFile(join(dir, "data-format.json"), JSON.stringify({ format: 99 }));
  assert.match(await refusedStart(dir), /unsupported workspace layout/);
  assert.equal(await leaseHolder(dir), null);
  await writeFile(join(dir, "data-format.json"), marker);
  assertUnchanged(before, await workspaceDigests(dir));

  const journal = join(dir, "messages.db-journal");
  await writeFile(journal, randomBytes(512));
  assert.match(await refusedStart(dir), /rollback journal/);
  assert.equal(await leaseHolder(dir), null);
  assertUnchanged(before, await workspaceDigests(dir));
  await rm(journal);

  const moved = join(dir, "messages-real.db");
  await rename(join(dir, "messages.db"), moved);
  await symlink(moved, join(dir, "messages.db"));
  assert.match(await refusedStart(dir), /is a link/);
  assert.equal(await leaseHolder(dir), null);
  await rm(join(dir, "messages.db"));
  await rename(moved, join(dir, "messages.db"));
  assertUnchanged(before, await workspaceDigests(dir));

  const fresh = await mkdtemp(join(tmpdir(), "omb-owned-reads-fresh-"));
  await writeFile(join(fresh, "environment-id"), randomUUID());
  const owner = randomBytes(32).toString("base64url");
  const rust = await startOwnedReads(t, fresh, owner);
  t.after(() => removeTempDir(fresh));
  assert.equal(await leaseHolder(fresh), rust.child.pid);
  assert.equal((await get(rust, "/api/bots?messages=50", { "sec-fetch-site": "same-origin", [ownerHeader]: owner })).status, 404);
});

test("standalone sessions keep one workspace writer even before a roster exists", { timeout: 30_000 }, async (t) => {
  const root = await mkdtemp(join(tmpdir(), "omb-rust-session-lease-"));
  await writeFile(join(root, "environment-id"), randomUUID());
  const env = { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1" };
  const first = await startRust(t, env);
  t.after(() => removeTempDir(root));
  const owner = randomBytes(32).toString("base64url");
  first.child.stdin.write(`${JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner })}\n`);
  let invite;
  await waitFor(async () => {
    const response = await fetch(`${first.url}/api/auth/pairing`, {
      method: "POST", headers: { [ownerHeader]: owner, "content-type": "application/json" },
      body: JSON.stringify({ scopes: ["client"] }), signal: AbortSignal.timeout(3_000),
    });
    const body = await response.json();
    if (response.status !== 200) return false;
    invite = body;
    return true;
  });
  const paired = await fetch(`${first.url}/api/pair`, {
    method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({ credential: invite.credential, deviceName: "Lease phone" }),
    signal: AbortSignal.timeout(3_000),
  });
  assert.equal(paired.status, 200);
  const session = await paired.json();
  const persisted = await readFile(join(root, "sessions.json"));
  const second = spawn(binary, [], { stdio: ["pipe", "pipe", "pipe"], env });
  t.after(() => waitForExit(second, { signal: "SIGTERM" }));
  let output = "";
  second.stdout.on("data", (chunk) => { output += chunk; });
  const [code] = await once(second, "exit", { signal: AbortSignal.timeout(5_000) });
  assert.notEqual(code, 0);
  assert.equal(output.includes("openmausbot server on"), false);
  assert.deepEqual(await readFile(join(root, "sessions.json")), persisted);
  const identity = await get(first, "/api/auth/session", { authorization: `Bearer ${session.token}` });
  assert.equal(identity.status, 200);
  assert.equal(identity.body.id, session.device.id);
});
