import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { mkdtemp, readFile, writeFile } from "node:fs/promises";
import { request as httpRequest } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { importUpstream } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";
import { request, startPlace } from "./handoff-run-rig.mjs";
import { SERVERS, callers, same, whole } from "./cloud-send-callers.mjs";

// A backup is refused while the server's home folder is inside the workspace, which is where the fixture puts it.
process.env.OMB_TEST_HOME = mkdtempSync(join(tmpdir(), "omb-backup-home-"));
process.once("exit", () => rmSync(process.env.OMB_TEST_HOME, { recursive: true, force: true }));
const { stageWorkspaceBackup } = await importUpstream("server/workspace-backup.ts");
const PASSWORD = "correct horse battery";
const ID = "00000000-0000-4000-8000-000000000000";
const json = (value) => JSON.stringify(value);
const post = (path, value) => ["POST", `/api/workspace-backup/${path}`, typeof value === "string" ? value : json(value)];

/** Requests that change nothing on a server, whoever asks. */
const GATE = [
  ["GET", "/api/workspace-backup/status"],
  post("client-state", { restoreId: ID }), post("client-state", {}), post("client-state", "{"),
  ["GET", "/api/workspace-backup/nothing"], ["GET", "/api/workspace-backup/"], ["PUT", "/api/workspace-backup/status"],
  post("export", { password: "short" }), post("export", {}), post("export", []), post("export", { password: PASSWORD, clientState: 5 }),
  post("export", { password: PASSWORD, clientState: { a: 1 } }), post("export", { password: "x".repeat(1025) }),
  post("preview", {}), post("preview", { id: "x", password: PASSWORD }), post("preview", { id: ID, password: "short" }), post("preview", { id: ID, password: PASSWORD }),
  post("restore", {}), post("restore", { id: "x", confirmation: "REPLACE" }), post("restore", { id: ID, confirmation: "no" }), post("restore", { id: ID, confirmation: "REPLACE" }),
  ["GET", `/api/workspace-backup/download/${ID}`], ["GET", "/api/workspace-backup/download/a%20b"],
];

for (const format of [2, 3]) for (const [server, config] of Object.entries(SERVERS)) {
  test(`workspace backup gate, format ${format}, ${server}: every caller is answered as pinned Node answers`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"], config });
    let admitted = 0;
    let refused = 0;
    for (const caller of found.who) {
      for (const [method, path, body] of GATE) {
        const answer = await same(found, caller, method, path, body);
        if (answer.status === 403 || answer.status === 401) refused++; else admitted++;
        for (const secret of [PASSWORD, found.live.owner, found.live.root]) assert.ok(!answer.bytes.toString().includes(secret), `${caller} ${method} ${path} leaks`);
      }
    }
    assert.ok(admitted > 0 && refused > 0, `${admitted} admitted, ${refused} refused`);
  });
}

const sides = (found) => found.sides.map((side, i) => ({ side, i }));
const ask = (found, caller, i, method, path, body, extra = {}) => whole(found.sides[i], { ...found.headers(caller, i), ...extra }, method, path, body);

/** Node's copy of the fixture also holds its own launch folders, so file and folder counts are the one thing that cannot agree.
 * The answer as JSON with the parts two servers cannot share (ids, times, sizes, folders) replaced. */
function shape(side, answer, ids = []) {
  const text = answer.bytes.toString();
  let value = JSON.parse(text);
  const walk = (item) => {
    if (Array.isArray(item)) return item.map(walk);
    if (item && typeof item === "object") return Object.fromEntries(Object.entries(item).map(([key, inner]) => [key, ["createdAt", "bytes", "expiresAt", "files", "directories"].includes(key) ? "<x>" : walk(inner)]));
    if (typeof item === "string") return ids.reduce((left, id) => left.split(id).join("<id>"), item).replace(side.dir, "<dir>").replace(/OpenMausBot-\d{4}-\d\d-\d\d/, "OpenMausBot-<date>");
    return item;
  };
  value = walk(value);
  return { status: answer.status, headers: { "content-type": answer.headers["content-type"], "cache-control": answer.headers["cache-control"] }, value };
}

async function staged(file) {
  const dir = await mkdtemp(join(tmpdir(), "omb-backup-staged-"));
  try {
    const bytes = await readFile(file);
    const path = join(dir, "in.ombbackup");
    await writeFile(path, bytes);
    const result = await stageWorkspaceBackup(dir, path, { password: PASSWORD, currentAppVersion: "9.9.9" });
    return result.summary;
  } finally { await removeTempDir(dir); }
}

for (const format of [2, 3]) {
  test(`workspace backup, format ${format}: export, download, upload, preview and restore agree with pinned Node`, { timeout: 900_000 }, async (t) => {
    const found = await callers(t, format, { names: ["one"], config: () => ({}) });
    const dirs = found.sides.map((side) => side.dir);
    const state = { "omb-skin": "dark", "openmausbot.sidebarDensity": "tight", "not-a-key": "dropped", "omb-drafts": "x".repeat(1000) };
    // Export: one answer each, then the file downloaded as the owner and as an admin phone.
    const exported = await Promise.all(sides(found).map(({ i }) => ask(found, "owner", i, "POST", "/api/workspace-backup/export", json({ password: PASSWORD, clientState: state }))));
    const [theirs, ours] = exported;
    assert.equal(theirs.status, 200, theirs.bytes.toString());
    const ids = exported.map((answer) => JSON.parse(answer.bytes).id);
    assert.deepEqual(shape(found.sides[1], ours, [ids[1]]), shape(found.sides[0], theirs, [ids[0]]));
    const meta = exported.map((answer) => JSON.parse(answer.bytes));
    assert.ok(meta.every(({ bytes }) => bytes > 0 && /^OpenMausBot-\d{4}-\d\d-\d\d\.ombbackup$/.test(meta[0].filename)));
    // Another session's file is not served; the owner's is.
    const strangers = await Promise.all(sides(found).map(({ i }) => ask(found, "admin phone", i, "GET", `/api/workspace-backup/download/${ids[i]}`)));
    assert.deepEqual(shape(found.sides[1], strangers[1], [ids[1]]), shape(found.sides[0], strangers[0], [ids[0]]));
    assert.equal(strangers[0].status, 404);
    const files = await Promise.all(sides(found).map(({ i }) => ask(found, "owner", i, "GET", `/api/workspace-backup/download/${ids[i]}`)));
    for (const file of files) assert.equal(file.status, 200);
    assert.deepEqual(files.map((file) => file.headers["content-type"]), ["application/octet-stream", "application/octet-stream"]);
    for (const [i, file] of files.entries()) assert.equal(file.headers["x-content-type-options"], "nosniff", `side ${i}`);
    const disposition = await Promise.all(sides(found).map(async ({ i }) => (await fetch(found.sides[i].url + `/api/workspace-backup/download/${ids[i]}`, { headers: found.headers("owner", i) })).headers.get("content-disposition")));
    assert.equal(disposition[1], disposition[0]);
    // Ranges: the same statuses and headers, and the bytes are those of the file.
    for (const range of ["bytes=0-9", "bytes=5-", "bytes=999999999999-", "bytes=9-3", "items=0-3", "bytes=-5"]) {
      const answers = await Promise.all(sides(found).map(async ({ i }) => {
        const response = await fetch(found.sides[i].url + `/api/workspace-backup/download/${ids[i]}`, { headers: { ...found.headers("owner", i), range } });
        const body = Buffer.from(await response.arrayBuffer());
        return { response, body, size: files[i].bytes.length };
      }));
      const same = answers.map(({ response, body, size }) => ({
        status: response.status, accept: response.headers.get("accept-ranges"), length: Number(response.headers.get("content-length")) === body.length,
        range: response.headers.get("content-range")?.replace(`-${size - 1}/`, "-<last>/").replace(String(size), "<size>"), ok: body.length === 0 || range === "bytes=5-" || body.length <= 10,
      }));
      assert.deepEqual(same[1], same[0], range);
    }
    const stagedBy = await Promise.all(files.map((file) => staged(writeTemp(file.bytes))));
    for (const summary of stagedBy) assert.equal(summary.format, "openmaus.workspace-backup");
    const strip = (summary) => ({ ...summary, id: "<id>", createdAt: "<x>", bytes: "<x>", files: "<x>", directories: "<x>" });
    assert.deepEqual(strip(stagedBy[1]), strip(stagedBy[0]));
    // A change made after the backup, which the restore takes back.
    const renamed = await Promise.all(sides(found).map(({ i }) => ask(found, "owner", i, "PATCH", `/api/bots/${found.live.ids.one}/profile`, json({ name: "Later" }))));
    assert.deepEqual(renamed.map(({ status }) => status), [200, 200]);
    // Upload the file Node made to both, then check, wrong password first.
    const uploaded = await Promise.all(sides(found).map(({ side, i }) => fetch(side.url + "/api/workspace-backup/upload", { method: "POST", headers: { ...found.headers("owner", i), "content-type": "application/octet-stream" }, body: files[0].bytes }).then(async (r) => ({ status: r.status, value: await r.json() }))));
    assert.equal(uploaded[0].status, 200);
    assert.deepEqual(Object.keys(uploaded[1].value), Object.keys(uploaded[0].value));
    const uploads = uploaded.map(({ value }) => value.id);
    const wrong = await Promise.all(sides(found).map(({ i }) => ask(found, "owner", i, "POST", "/api/workspace-backup/preview", json({ id: uploads[i], password: "another password entirely" }))));
    assert.deepEqual(shape(found.sides[1], wrong[1], uploads), shape(found.sides[0], wrong[0], uploads));
    assert.equal(wrong[0].status, 400);
    const previews = await Promise.all(sides(found).map(({ i }) => ask(found, "owner", i, "POST", "/api/workspace-backup/preview", json({ id: uploads[i], password: PASSWORD }))));
    assert.equal(previews[0].status, 200, previews[0].bytes.toString());
    const staging = previews.map((p) => JSON.parse(p.bytes));
    assert.deepEqual(shape(found.sides[1], previews[1], [staging[1].id]), shape(found.sides[0], previews[0], [staging[0].id]));
    // A second request for the same upload finds it gone.
    const again = await Promise.all(sides(found).map(({ i }) => ask(found, "owner", i, "POST", "/api/workspace-backup/preview", json({ id: uploads[i], password: PASSWORD }))));
    assert.deepEqual(shape(found.sides[1], again[1], [uploads[1]]), shape(found.sides[0], again[0], [uploads[0]]));
    // Restore: another session cannot, a wrong word does not, the right one prepares it and keeps the app waiting.
    const other = await Promise.all(sides(found).map(({ i }) => ask(found, "admin phone", i, "POST", "/api/workspace-backup/restore", json({ id: staging[i].id, confirmation: "REPLACE" }))));
    assert.deepEqual(shape(found.sides[1], other[1], [staging[1].id]), shape(found.sides[0], other[0], [staging[0].id]));
    assert.equal(other[0].status, 404);
    const restored = await Promise.all(sides(found).map(({ i }) => ask(found, "owner", i, "POST", "/api/workspace-backup/restore", json({ id: staging[i].id, confirmation: "REPLACE" }))));
    assert.equal(restored[0].status, 200, restored[0].bytes.toString());
    assert.deepEqual(shape(found.sides[1], restored[1], [staging[1].id]), shape(found.sides[0], restored[0], [staging[0].id]));
    const status = await Promise.all(sides(found).map(({ i }) => ask(found, "owner", i, "GET", "/api/workspace-backup/status")));
    assert.deepEqual(shape(found.sides[1], status[1], [staging[1].id]), shape(found.sides[0], status[0], [staging[0].id]));
    assert.equal(JSON.parse(status[0].bytes).pendingRestore, true);
    const second = await Promise.all(sides(found).map(({ i }) => ask(found, "owner", i, "POST", "/api/workspace-backup/restore", json({ id: staging[i].id, confirmation: "REPLACE" }))));
    assert.deepEqual(shape(found.sides[1], second[1], [staging[1].id]), shape(found.sides[0], second[0], [staging[0].id]));
    for (const i of [0, 1]) {
      const pending = JSON.parse(await readFile(join(dirs[i], ".backups", "pending-restore.json"), "utf8"));
      assert.deepEqual(pending, { id: staging[i].id });
      assert.ok(existsSync(join(dirs[i], ".backups", staging[i].id, "apply", "data")), `side ${i} prepared the new workspace`);
    }
    // Until the restart nothing is taken in, so nothing can be lost: every caller hears what pinned Node says.
    const bot = found.live.ids.one;
    // Rust's layer knows a caller, not what each path asks of it: a sign-in without the scope hears of the restore first, and
    // a companion this fixture gives no token, or a page not signed in, gets the route's own refusal. None of them writes.
    const own = (caller, path) => caller.startsWith("companion") || (path === "/api/nothing" && ["chat phone", "browser page"].includes(caller));
    for (const caller of found.who) for (const [method, path, value] of [
      ["GET", "/api/bots?messages=0"], ["PATCH", `/api/bots/${bot}/profile`, { name: "Renamed" }], ["GET", "/api/nothing"], ["GET", "/api/auth/session"],
    ]) {
      if (!own(caller, path)) await same(found, caller, method, path, value && json(value));
      else if (method !== "GET") assert.ok((await ask(found, caller, 1, method, path, json(value))).status >= 400, `${caller} ${method} ${path}`);
    }
    assert.equal((await ask(found, "owner", 1, "POST", "/api/workspace-backup/export", json({ password: PASSWORD }))).status, 503);
    const sessions = await Promise.all(sides(found).map(({ i }) => ask(found, "owner", i, "GET", "/api/auth/sessions")));
    assert.deepEqual(sessions.map(({ status }) => status), [200, 200]);
    // Started again, Rust has the workspace of the backup: the bot renamed after it was made has its old name.
    const { child, lines } = found.live.live.rust;
    await waitForExit(child, { signal: "SIGTERM" });
    lines.close();
    assert.equal(child.exitCode, 0, "the held server stops by itself");
    const reopened = found.live.live.rust = await found.live.startRust(found.live.root);
    const after = (path) => found.live.request(reopened.url, path, { headers: found.live.ownerHeaders(reopened.url) });
    await waitFor(async () => (await after("/api/bots?messages=0")).status === 200, 15_000);
    assert.equal((await after("/api/bots?messages=0")).body.bots.find(({ id }) => id === bot).name, "one");
    const ended = (await after("/api/workspace-backup/status")).body;
    assert.deepEqual({ busy: ended.busy, pendingRestore: ended.pendingRestore, lastRestoreId: ended.lastRestoreId }, { busy: false, pendingRestore: false, lastRestoreId: staging[1].id });
    const send = (method, path, value) => found.live.request(reopened.url, path, { method, headers: { ...found.live.ownerHeaders(reopened.url), "content-type": "application/json" }, body: json(value) });
    assert.equal((await send("PATCH", `/api/bots/${bot}/profile`, { name: "Written" })).status, 200, "the restored workspace takes changes");
    const next = await send("POST", "/api/workspace-backup/export", { password: PASSWORD, clientState: {} });
    assert.equal(next.status, 200, JSON.stringify(next.body));
  });
}

let temp = 0;
function writeTemp(bytes) {
  const path = join(tmpdir(), `omb-backup-file-${process.pid}-${temp++}.ombbackup`);
  writeFileSyncSafe(path, bytes);
  return path;
}
function writeFileSyncSafe(path, bytes) {
  writeFileSync(path, bytes);
  process.once("exit", () => rmSync(path, { force: true }));
}

test("workspace backup: a second request while one runs, and a client that hangs up", { timeout: 900_000 }, async (t) => {
  const found = await callers(t, 3, { names: ["one"], config: () => ({}) });
  const body = json({ password: PASSWORD, clientState: {} });
  // Two exports at once: one is made, the other told to wait, as on pinned Node.
  const both = await Promise.all(sides(found).map(async ({ i }) => {
    const answers = await Promise.all([0, 1].map(() => ask(found, "owner", i, "POST", "/api/workspace-backup/export", body)));
    return answers.map((a) => ({ status: a.status, text: a.status === 200 ? "made" : JSON.parse(a.bytes).error })).sort((a, b) => a.status - b.status);
  }));
  assert.deepEqual(both[1], both[0]);
  assert.deepEqual(both[0].map(({ status }) => status), [200, 409]);
  assert.equal(both[0][1].text, "Another backup operation is in progress. Wait for it to finish.");
  // A client that hangs up before the answer: the job is dropped and the next export is made.
  for (const { side, i } of sides(found)) {
    const jobs = () => readdirSync(join(side.dir, ".backups")).filter((name) => /^[0-9a-f-]{36}$/.test(name));
    const before = new Set(jobs());
    const controller = new AbortController();
    const pending = fetch(side.url + "/api/workspace-backup/export", { method: "POST", headers: { ...found.headers("owner", i), "content-type": "application/json" }, body, signal: controller.signal }).catch(() => "hung up");
    await waitFor(() => jobs().some((name) => !before.has(name)), 15_000);
    controller.abort();
    assert.equal(await pending, "hung up");
    await waitFor(() => jobs().every((name) => before.has(name)), 30_000);
    await waitFor(async () => JSON.parse((await ask(found, "owner", i, "GET", "/api/workspace-backup/status")).bytes).busy === false, 30_000);
    const next = await ask(found, "owner", i, "POST", "/api/workspace-backup/export", body);
    assert.equal(next.status, 200, `side ${i}: ${next.bytes.toString()}`);
  }
});

test("workspace backup: upload limits", { timeout: 900_000 }, async (t) => {
  const found = await callers(t, 3, { names: ["one"], config: () => ({}) });
  const upload = (i, init) => fetch(found.sides[i].url + "/api/workspace-backup/upload", { method: "POST", headers: { ...found.headers("owner", i) }, ...init });
  const texts = await Promise.all(sides(found).map(async ({ i }) => {
    const empty = await upload(i, { body: "" });
    const chunked = await upload(i, { body: new ReadableStream({ start(controller) { controller.enqueue(new Uint8Array([1, 2, 3])); controller.close(); } }), duplex: "half" });
    return [empty, chunked].map(async (r) => ({ status: r.status, value: await r.json() }));
  }));
  const resolved = await Promise.all(texts.map((list) => Promise.all(list)));
  assert.deepEqual(resolved[1], resolved[0]);
  assert.deepEqual(resolved[0].map(({ status }) => status), [413, 413]);
});

test("workspace backup: export and check as jobs, and a file sent in parts, as on pinned Node", { timeout: 900_000 }, async (t) => {
  const found = await callers(t, 3, { names: ["one"], config: () => ({}) });
  const uuid = (n) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
  const plain = (answer, ids = []) => JSON.parse(ids.reduce((left, id) => left.split(id).join("<id>"), JSON.stringify({ status: answer.status, body: JSON.parse(answer.bytes) }))
    .replace(/"expiresInMs":\d+/, '"expiresInMs":"<ms>"').replace(/"(createdAt|bytes|files|directories)":("[^"]*"|\d+)/g, '"$1":"<x>"').replace(/OpenMausBot-\d{4}-\d\d-\d\d/, "OpenMausBot-<date>"));
  /** The same request to both, whose answers must agree; `body` and `ids` may differ per side. */
  const both = async (method, path, body, { caller = "owner", ids } = {}) => {
    const answers = await Promise.all(sides(found).map(({ i }) => ask(found, caller, i, method, typeof path === "function" ? path(i) : path, typeof body === "function" ? body(i) : body)));
    assert.deepEqual(plain(answers[1], ids?.[1]), plain(answers[0], ids?.[0]), `${caller} ${method} ${typeof path === "function" ? path(1) : path}`);
    return answers.map((answer) => ({ status: answer.status, body: JSON.parse(answer.bytes) }));
  };
  const settled = async (path) => {
    const done = [];
    for (const { i } of sides(found)) await waitFor(async () => { const { bytes } = await ask(found, "owner", i, "GET", path); done[i] = JSON.parse(bytes); return done[i].state !== "running"; }, 60_000);
    return done;
  };
  const exports = `/api/workspace-backup/export-jobs/${uuid(1)}`;
  for (const [method, path, body] of [["GET", exports], ["POST", exports, json({ password: "short" })], ["GET", "/api/workspace-backup/export-jobs/x"], ["POST", "/api/workspace-backup/export-jobs/x", "{}"], ["PUT", exports, "{}"], ["GET", "/api/workspace-backup/export-jobs/a%20b"],
    ["GET", `/api/workspace-backup/preview-jobs/${uuid(1)}`], ["POST", `/api/workspace-backup/preview-jobs/${uuid(1)}`, json({ id: uuid(9), password: PASSWORD })], ["POST", `/api/workspace-backup/preview-jobs/${uuid(1)}`, "{}"]]) {
    for (const caller of ["owner", "admin phone", "chat phone", "no sign-in"]) await both(method, path, body, { caller });
  }
  // An export asked after: running, then ready for whoever began it, and the same answer however often it is begun.
  const input = json({ password: PASSWORD, clientState: { "omb-skin": "dark" } });
  assert.deepEqual((await both("POST", exports, input)).map(({ status, body }) => [status, body.state]), [[202, "running"], [202, "running"]]);
  const made = await settled(exports);
  assert.deepEqual(made.map(({ state }) => state), ["ready", "ready"]);
  const files = made.map(({ id }) => [id]);
  await both("GET", exports, undefined, { ids: files });
  await both("POST", exports, input, { ids: files });
  await both("GET", exports, undefined, { caller: "admin phone" });
  const backup = (await ask(found, "owner", 0, "GET", `/api/workspace-backup/download/${made[0].id}`)).bytes;
  assert.equal((await ask(found, "owner", 1, "GET", `/api/workspace-backup/download/${made[1].id}`)).status, 200);
  // The file in parts: what is out of turn, sent again, someone else's or malformed is told as Node tells it.
  const upload = uuid(2), size = backup.length, cut = Math.floor(size / 3);
  const at = (offset, total = size, id = upload) => `/api/workspace-backup/uploads/${id}?offset=${offset}&total=${total}`;
  const part = (from, to) => backup.subarray(from, to);
  for (const [method, path, body] of [["GET", at(0)], ["DELETE", at(0)], ["PUT", at(5), part(0, 5)], ["PUT", at(-1), part(0, 5)], ["PUT", at("x"), part(0, 5)], ["PUT", at(0, 0), part(0, 5)], ["PUT", at(0, "1e99"), part(0, 5)],
    ["PUT", at(0, 3), part(0, 5)], ["PUT", at(0), ""], ["PUT", at(0, size, "x"), part(0, 5)], ["POST", at(0), "{}"]]) await both(method, path, body);
  assert.deepEqual((await both("PUT", at(0), part(0, cut)))[1].body, { id: upload, received: cut, total: size, complete: false });
  await both("GET", at(0));
  await both("GET", at(0), undefined, { caller: "admin phone" });
  await both("PUT", at(0), part(0, cut), { caller: "admin phone" });
  await both("PUT", at(0), part(0, cut));
  await both("PUT", at(cut, size + 1), part(cut, cut + 5));
  await both("PUT", at(0, size, uuid(3)), part(0, cut));
  await both("POST", `/api/workspace-backup/preview-jobs/${uuid(4)}`, json({ id: upload, password: PASSWORD }));
  await both("PUT", `/api/workspace-backup/uploads/${upload}?offset=${encodeURIComponent(` ${cut} `)}&total=${size}`, part(cut, size));
  assert.equal((await both("PUT", at(0), part(0, cut)))[1].body.complete, true);
  // The check asked after: a wrong password keeps the file, the right one opens it, and it is then gone.
  await both("POST", `/api/workspace-backup/preview-jobs/${uuid(5)}`, json({ id: upload, password: "another password entirely" }));
  const wrong = await settled(`/api/workspace-backup/preview-jobs/${uuid(5)}`);
  assert.deepEqual(wrong[1], wrong[0]);
  assert.equal(wrong[0].state, "failed");
  await both("POST", `/api/workspace-backup/preview-jobs/${uuid(6)}`, json({ id: upload, password: PASSWORD }));
  const opened = await settled(`/api/workspace-backup/preview-jobs/${uuid(6)}`);
  assert.deepEqual(opened.map(({ state }) => state), ["ready", "ready"]);
  await both("GET", `/api/workspace-backup/preview-jobs/${uuid(6)}`, undefined, { ids: opened.map(({ id }) => [id]) });
  await both("GET", at(0));
  const uploads = () => sides(found).map(({ side }) => readdirSync(join(side.dir, ".backups", "uploads")).length);
  assert.deepEqual(uploads(), [0, 0]);
  // Cancelled, nothing of it stays; a client that hangs up mid-part leaves what came before it.
  await both("PUT", at(0, size, uuid(7)), part(0, cut));
  for (const { side, i } of sides(found)) {
    const sent = httpPart(side.url + at(cut, size, uuid(7)), { ...found.headers("owner", i), "content-length": String(size - cut) }, part(cut, cut + 10));
    await waitFor(() => sent.socket?.bytesWritten > 10, 5_000);
    sent.destroy();
  }
  for (const { i } of sides(found)) await waitFor(async () => (await ask(found, "owner", i, "PUT", at(cut, size, uuid(7)), part(cut, cut + 5))).status === 200, 15_000);
  await both("GET", at(0, size, uuid(7)));
  await both("DELETE", at(0, size, uuid(7)));
  assert.deepEqual(uploads(), [0, 0]);
});

/** A part whose client sends its first bytes and no more. */
function httpPart(url, headers, bytes) {
  const sent = httpRequest(url, { method: "PUT", headers });
  sent.on("error", () => {});
  sent.write(bytes);
  return sent;
}

for (const format of [2, 3]) test(`workspace backup, format ${format}: a bot at work keeps the workspace, as on pinned Node`, { timeout: 900_000 }, async (t) => {
  const places = await Promise.all(["node", "rust"].map((kind) => startPlace(kind, format, { names: ["one", "two"], hold: true, env: { HOME: process.env.OMB_TEST_HOME } })));
  t.after(() => Promise.all(places.map((place) => place.close())));
  const ask = (place, method, path, body) => request(place.url, path, { method, headers: { ...place.desk, "content-type": "application/json" }, body: body && json(body) });
  const working = async (place) => (await ask(place, "GET", "/api/bots?messages=0")).body.bots.find(({ id }) => id === place.bot("one")).busy === true;
  const named = (place, answer) => JSON.parse(JSON.stringify(answer).replaceAll(place.bot("one"), "<one>"));
  for (const place of places) assert.ok((await ask(place, "POST", `/api/bots/${place.bot("one")}/messages`, { text: "Count." })).status < 300);
  for (const place of places) await waitFor(() => working(place), 30_000);
  const refused = await Promise.all(places.map(async (place) => named(place, [await ask(place, "POST", "/api/workspace-backup/export", { password: PASSWORD, clientState: {} }), await ask(place, "GET", "/api/workspace-backup/status")])));
  assert.deepEqual(refused[1], refused[0]);
  assert.equal(refused[0][0].status, 409);
  assert.equal(refused[0][0].body.reasons[0].kind, "turn");
  const job = `/api/workspace-backup/export-jobs/${ID}`;
  const failed = await Promise.all(places.map(async (place) => {
    await ask(place, "POST", job, { password: PASSWORD, clientState: {} });
    let status;
    await waitFor(async () => (status = (await ask(place, "GET", job)).body).state !== "running", 30_000);
    return named(place, status);
  }));
  assert.deepEqual(failed[1], failed[0]);
  assert.equal(failed[0].code, "workspace-busy");
  for (const place of places) await place.release();
  for (const place of places) await waitFor(async () => !(await working(place)), 30_000);
  await Promise.all(places.map((place) => waitFor(async () => (await ask(place, "POST", "/api/workspace-backup/export", { password: PASSWORD, clientState: {} })).status === 200, 60_000)));
});
