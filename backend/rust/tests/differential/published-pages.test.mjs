// Gives pinned Node and the Rust server the same Published apps and owner-only page requests on copies of one seeded
// workspace, and compares every answer, the page records each keeps (published-pages.json, owner-pages.json), the
// owner-only page's files, the Netlify site records, and the requests each sent to a Netlify stand-in. Nothing reaches
// Netlify or MausBot: both point OMB_NETLIFY_API_URL at a stand-in on 127.0.0.1 (the fixture launcher passes that one
// address through, and its bench-launch-block refuses every other), and neither is signed in to MausBot pages.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createCipheriv, createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { assertNoSecrets, assertSameRequests, fakeService, fakeToken } from "./integrations-rig.mjs";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const PUBLIC_ID = "pub0000000000000000001";
const OWNER_ID = "own0000000000000000001";
const SITE_ID = "site-one";
const SITE_RECORD = { siteId: SITE_ID, url: "https://omb-fixture-site.netlify.app", adminUrl: "https://app.netlify.com/sites/omb-fixture-site",
  title: " Fixture\n site ", publishedAt: "2026-03-04T05:06:07.000Z", access: "public" };

async function seeded(t) {
  const root = await mkdtemp(join(tmpdir(), "omb-pages-"));
  t.after(() => removeTempDir(root));
  await run(process.execPath, [upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-search", randomUUID()], {
    env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 30_000,
  });
  await writeFile(join(root, "environment-id"), randomUUID());
  return root;
}

/** `encryptBrowserState` of pinned Node server/browser-sites.ts. */
function sealVault(dir, secrets) {
  const key = randomBytes(32).toString("hex");
  const nonce = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", createHash("sha256").update(key).digest(), nonce);
  const body = Buffer.concat([cipher.update(JSON.stringify({ version: 1, logins: [], secrets }), "utf8"), cipher.final()]);
  writeFileSync(join(dir, "logins-key"), `${key}\n`, { mode: 0o600 });
  writeFileSync(join(dir, "logins.json.enc"), Buffer.concat([nonce, body, cipher.getAuthTag()]), { mode: 0o600 });
}

function botIdOf(dir) {
  const bots = JSON.parse(readFileSync(join(dir, "bots.json"), "utf8"));
  return (bots.bots ?? bots)[0].id;
}

/** The same records and files in each data folder, written before its server starts. */
function plant(dir, { vault }) {
  const botId = botIdOf(dir);
  const at = 1_767_000_000_000;
  writeFileSync(join(dir, "published-pages.json"), JSON.stringify({ version: 1, pages: [
    { pageId: PUBLIC_ID, url: `https://${PUBLIC_ID}.mausbot.page/`, title: "Public page", botId, source: join(dir, "workspaces", botId, "pub"), cards: [], createdAt: at, updatedAt: at + 1 },
  ] }), { mode: 0o600 });
  writeFileSync(join(dir, "owner-pages.json"), JSON.stringify({ version: 1, pages: [
    { pageId: OWNER_ID, url: `/api/published-pages/${OWNER_ID}/`, title: "", botId, source: join(dir, "workspaces", botId, "own"), cards: [], createdAt: at, updatedAt: at + 2, visibility: "owner" },
  ] }), { mode: 0o600 });
  const page = join(dir, "owner-pages", OWNER_ID);
  mkdirSync(join(page, "sub dir"), { recursive: true, mode: 0o700 });
  writeFileSync(join(page, "index.html"), "\uFEFF<!-- note --><!doctype html><title>Mine</title><script src=\"sub%20dir/app.js\"></script>");
  writeFileSync(join(page, "sub dir", "app.js"), "console.log(1)");
  const site = join(dir, "workspaces", botId, "site");
  mkdirSync(site, { recursive: true });
  writeFileSync(join(site, ".netlify-site.json"), JSON.stringify(SITE_RECORD));
  if (vault) sealVault(dir, [{ id: "s1", name: "Netlify personal access token", value: vault, source: "card", bots: "all", createdAt: at, updatedAt: at }]);
}

const FILES = ["published-pages.json", "owner-pages.json"];

function files(dir) {
  const botId = botIdOf(dir);
  return {
    ...Object.fromEntries(FILES.map((name) => [name, existsSync(join(dir, name)) ? readFileSync(join(dir, name), "utf8").split(dir).join("<data>") : null])),
    ownerPage: existsSync(join(dir, "owner-pages", OWNER_ID, "index.html")),
    siteRecord: existsSync(join(dir, "workspaces", botId, "site", ".netlify-site.json")),
  };
}

async function startRust(t, root, owner, netlifyUrl) {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: root, OMB_DESKTOP_PARENT: "1", HOME: root, OMB_NETLIFY_API_URL: `${netlifyUrl}/api/v1` } });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  const [line] = await once(stdout, "line", { signal: AbortSignal.timeout(10_000) });
  const rust = { url: line.split(" ").at(-1), dir: root, child };
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  const headers = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  await waitFor(async () => (await fetch(`${rust.url}/api/auth/session`, { headers: { ...headers, origin: rust.url } })).status === 200, 3_000);
  return rust;
}

async function servers(t, root, { vault } = {}) {
  const owner = randomBytes(32).toString("base64url");
  const netlify = { node: await fakeService({ [`DELETE /api/v1/sites/${SITE_ID}`]: { status: 204 } }), rust: await fakeService({ [`DELETE /api/v1/sites/${SITE_ID}`]: { status: 204 } }) };
  t.after(() => netlify.node.close());
  t.after(() => netlify.rust.close());
  let nodeDir;
  const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_NETLIFY_API_URL: `${netlify.node.url}/api/v1` },
    undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (_config, copy) => {
      nodeDir = copy;
      copyVerificationWorkspace(root, copy);
      plant(copy, { vault });
    });
  t.after(() => node.close());
  plant(root, { vault });
  const rust = await startRust(t, root, owner, netlify.rust.url);
  return { owner, netlify, node: { url: node.info.url, dir: nodeDir }, rust };
}

const SHOWN_HEADERS = ["content-type", "location", "cache-control", "content-security-policy", "access-control-allow-origin", "x-content-type-options", "referrer-policy", "vary"];

async function ask(server, owner, method, path, { body, raw, headers: extra = {}, signedIn = true } = {}) {
  const headers = { "sec-fetch-site": "same-origin", origin: server.url, ...(signedIn ? { [ownerHeader]: owner } : {}), ...extra };
  for (const [name, value] of Object.entries(headers)) if (value === null) delete headers[name];
  const init = { method, headers, redirect: "manual", signal: AbortSignal.timeout(20_000) };
  if (body !== undefined || raw !== undefined) {
    headers["content-type"] = "application/json";
    init.body = raw ?? JSON.stringify(body);
  }
  const response = await fetch(server.url + path, init);
  const shown = Object.fromEntries(SHOWN_HEADERS.map((name) => [name, response.headers.get(name)]).filter(([, value]) => value !== null));
  return { status: response.status, text: await response.text(), headers: shown, cookie: response.headers.get("set-cookie") };
}

/** Each server's own address, its data folder and the tokens it minted read the same. */
function normalizer(server) {
  const host = new URL(server.url).host;
  return (text) => String(text)
    .split(server.dir).join("<data>")
    .split(host).join("<host>")
    .replace(/http:\/\/127\.0\.0\.1:\d+/g, "http://<host>")
    .replace(/(\/api\/owner-page-files\/)[A-Za-z0-9_-]{43}/g, "$1<token>")
    .replace(/(omb_page_code=)[A-Za-z0-9_-]{43}/g, "$1<code>")
    .replace(/(omb_owner_page=)[A-Za-z0-9_-]{43}/g, "$1<cookie>");
}

async function compare(label, both, steps) {
  const named = { node: normalizer(both.node), rust: normalizer(both.rust) };
  for (const step of steps) {
    const { method, path, options = {} } = step;
    const answers = {};
    for (const side of ["node", "rust"]) {
      const fill = (value) => (typeof value === "function" ? value(side) : value);
      const answer = await ask(both[side], both.owner, method, fill(path), { ...options, body: fill(options.body) });
      answers[side] = { status: answer.status, text: named[side](answer.text), headers: JSON.parse(named[side](JSON.stringify(answer.headers))),
        cookie: answer.cookie && named[side](answer.cookie), raw: answer };
    }
    const shown = ({ status, text, headers, cookie }) => ({ status, text, headers, cookie });
    assert.deepEqual(shown(answers.rust), shown(answers.node), `${label}: ${method} ${typeof path === "function" ? path("node") : path}`);
    both.last = answers;
    const disk = { node: files(both.node.dir), rust: files(both.rust.dir) };
    assert.deepEqual(disk.rust, disk.node, `${label}: files after ${method} ${typeof path === "function" ? path("node") : path}`);
  }
}

const step = (method, path, options) => ({ method, path, options });

test("Published apps, owner-only pages, Unpublish and refused Deletes match pinned Node, in answers and on disk", { skip: process.platform === "win32", timeout: 240_000 }, async (t) => {
  const root = await seeded(t);
  const both = await servers(t, root);
  const botId = botIdOf(root);
  const pagePath = `/api/published-pages/${OWNER_ID}`;
  await compare("listing", both, [step("GET", "/api/published-apps")]);
  await compare("signed out", both, [
    step("GET", "/api/published-apps", { signedIn: false }),
    step("POST", "/api/published-apps/delete", { signedIn: false, body: { id: "x" } }),
    step("GET", `${pagePath}/`, { signedIn: false }),
  ]);
  await compare("owner-only page", both, [
    step("GET", `${pagePath}/`),
    step("GET", `${pagePath}/?a=1`),
    step("HEAD", `${pagePath}/`),
    step("GET", pagePath + "?x=1"),
    step("GET", `${pagePath}/sub%20dir/app.js`),
    step("GET", `${pagePath}/sub%20dir/`),
    step("GET", `${pagePath}/nope.css`),
    step("GET", `${pagePath}/a%2Fb`),
    step("GET", `/api/published-pages/${PUBLIC_ID}/`),
    step("PUT", `${pagePath}/`),
    step("GET", "/api/published-pages/short/"),
  ]);
  const folder = {};
  for (const side of ["node", "rust"]) folder[side] = /\/api\/owner-page-files\/[A-Za-z0-9_-]{43}\//.exec((await ask(both[side], both.owner, "GET", `${pagePath}/`)).text)[0];
  await compare("token folder", both, [
    step("GET", (side) => `${folder[side]}sub%20dir/app.js`, { signedIn: false, headers: { origin: "null", "sec-fetch-site": null } }),
    step("GET", (side) => `${folder[side]}sub%20dir/app.js?q=1`, { signedIn: false, headers: { "sec-fetch-mode": "navigate", "sec-fetch-dest": "document", "sec-fetch-site": null, origin: null } }),
    step("GET", (side) => `${folder[side]}missing.js`, { signedIn: false, headers: { "sec-fetch-site": null, origin: null } }),
    step("POST", (side) => `${folder[side]}x`, { signedIn: false, headers: { "sec-fetch-site": null, origin: null } }),
    step("GET", `/api/owner-page-files/${"a".repeat(43)}/x`, { signedIn: false, headers: { "sec-fetch-site": null, origin: null } }),
  ]);
  await compare("open", both, [step("POST", `/api/published-pages/${PUBLIC_ID}/open`), step("POST", `${pagePath}/open`)]);
  const code = { node: new URL(JSON.parse(both.last.node.raw.text).url ?? "http://x/").search, rust: new URL(JSON.parse(both.last.rust.raw.text).url ?? "http://x/").search };
  await compare("spend the code", both, [step("GET", (side) => `${pagePath}/${code[side]}&keep=a+b`, { signedIn: false, headers: { "sec-fetch-site": null, origin: null } })]);
  const cookies = { node: both.last.node.raw.cookie.split(";")[0], rust: both.last.rust.raw.cookie.split(";")[0] };
  await compare("cookie", both, [
    step("GET", (side) => `${pagePath}/${code[side]}`, { signedIn: false, headers: { "sec-fetch-site": null, origin: null } }),
    step("GET", `${pagePath}/sub%20dir/app.js`, { signedIn: false, headers: { cookie: `omb_owner_page=${"b".repeat(43)}` } }),
  ]);
  for (const side of ["node", "rust"]) {
    const answer = await ask(both[side], both.owner, "GET", `${pagePath}/sub%20dir/app.js`, { signedIn: false, headers: { cookie: cookies[side], "sec-fetch-site": null, origin: null } });
    assert.equal(answer.status, 200, `${side}: the page's cookie opens it`);
  }
  await compare("deletes refused", both, [
    step("POST", "/api/published-apps/delete", { body: {} }),
    step("POST", "/api/published-apps/delete", { raw: "{not json" }),
    step("POST", "/api/published-apps/delete", { body: { id: "x", extra: 1 } }),
    step("POST", "/api/published-apps/delete", { body: { id: "" } }),
    step("POST", "/api/published-apps/delete", { raw: JSON.stringify({ id: "x".repeat(5_000) }) }),
    step("POST", "/api/published-apps/delete", { body: { id: "nope" } }),
    step("POST", "/api/published-apps/delete", { body: { id: `page-${PUBLIC_ID}` } }),
    step("POST", "/api/published-apps/delete", { body: { id: `netlify-${botId}-${SITE_ID}` } }),
  ]);
  await compare("framing refusals", both, [
    step("GET", "/api/published-apps/framing"),
    step("GET", "/api/published-apps/framing?url=https%3A%2F%2Fexample.invalid%2F&origin=http%3A%2F%2F127.0.0.1"),
    step("GET", "/api/published-apps/framing?url=&origin=x"),
  ]);
  await compare("unpublish", both, [
    step("POST", `/api/published-pages/${PUBLIC_ID}/unpublish`),
    step("POST", `${pagePath}/unpublish`),
    step("POST", `${pagePath}/unpublish`),
    step("GET", `${pagePath}/`),
    step("GET", "/api/published-apps"),
  ]);
  assert.equal(both.netlify.node.requests.length, 0);
  assert.equal(both.netlify.rust.requests.length, 0);
});

test("a Delete of a Netlify site sends Netlify the request pinned Node sends, and reads its answers alike", { skip: process.platform === "win32", timeout: 180_000 }, async (t) => {
  const root = await seeded(t);
  const token = fakeToken("netlify");
  const both = await servers(t, root, { vault: token });
  const botId = botIdOf(root);
  const remove = step("POST", "/api/published-apps/delete", { body: { id: `netlify-${botId}-${SITE_ID}` } });
  await compare("listed", both, [step("GET", "/api/published-apps")]);
  for (const mode of ["forbidden", "expired", "offline"]) {
    both.netlify.node.mode(mode);
    both.netlify.rust.mode(mode);
    await compare(`netlify ${mode}`, both, [remove]);
  }
  both.netlify.node.mode("ok");
  both.netlify.rust.mode("ok");
  await compare("deleted", both, [remove, step("GET", "/api/published-apps"), remove]);
  const sent = (fake) => fake.requests.filter((request) => request.method === "DELETE");
  assertSameRequests("netlify delete", sent(both.netlify.node), sent(both.netlify.rust), { secrets: [token] });
  for (const side of ["node", "rust"]) assertNoSecrets(`${side} answers`, JSON.stringify(both.last[side]), [token]);
});

/** The page records, the owner-only page's files and the Netlify site record, byte for byte. */
function pageState(dir) {
  const out = {};
  const take = (path) => {
    if (!existsSync(path)) return;
    if (statSync(path).isDirectory()) for (const name of readdirSync(path)) take(join(path, name));
    else out[path.slice(dir.length)] = readFileSync(path).toString("base64");
  };
  take(join(dir, "published-pages.json"));
  take(join(dir, "owner-pages.json"));
  take(join(dir, "owner-pages"));
  take(join(dir, "workspaces", botIdOf(dir), "site", ".netlify-site.json"));
  return out;
}

// Pinned Node unpublishes such a page and redraws its cards, so there is nothing to compare with: this is Rust's own
// contract. The 501 comes before any Netlify call or file change.
test("unpublishing a page a conversation card shows answers 501 before any Netlify call or file change", { skip: process.platform === "win32", timeout: 120_000 }, async (t) => {
  const root = await seeded(t);
  const token = fakeToken("netlify");
  const owner = randomBytes(32).toString("base64url");
  const netlify = await fakeService({ [`DELETE /api/v1/sites/${SITE_ID}`]: { status: 204 } });
  t.after(() => netlify.close());
  plant(root, { vault: token });
  const owned = JSON.parse(readFileSync(join(root, "owner-pages.json"), "utf8"));
  owned.pages[0].cards = [{ threadId: "thread-one", messageId: "message-one" }];
  writeFileSync(join(root, "owner-pages.json"), JSON.stringify(owned), { mode: 0o600 });
  const rust = await startRust(t, root, owner, netlify.url);
  const before = pageState(root);
  const unpublish = await ask(rust, owner, "POST", `/api/published-pages/${OWNER_ID}/unpublish`);
  assert.equal(unpublish.status, 501, unpublish.text);
  const removal = await ask(rust, owner, "POST", "/api/published-apps/delete", { body: { id: `page-${OWNER_ID}` } });
  assert.equal(removal.status, 501, removal.text);
  assert.equal(netlify.requests.length, 0, "no request reached Netlify");
  assert.ok(Object.keys(before).length >= 4, "the planted state is there to compare");
  assert.deepEqual(pageState(root), before, "no file changed");
  for (const side of [unpublish, removal]) assertNoSecrets("501 answer", side.text, [token]);
});
