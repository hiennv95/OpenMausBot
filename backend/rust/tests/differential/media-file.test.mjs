import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { createHash, randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { copyFileSync, mkdirSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual, promisify } from "node:util";
import { copyVerificationWorkspace, launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";


const IMAGE_NAME = "44444444-4444-4444-8444-444444444444.png";
const CLIP_NAME = "55555555-5555-4555-8555-555555555555.mp4";
const VOICE_NAME = "66666666-6666-4666-8666-666666666666.mp3";
const LONG_NAME = "77777777-7777-4777-8777-777777777777.mp4";
const EMPTY_NAME = "88888888-8888-4888-8888-888888888888.mp4";
const NOTE_NAME = "11111111-1111-4111-8111-111111111111.txt";
const LINKED_NAME = "99999999-9999-4999-8999-999999999999.mov";
const WAV_NAME = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa.wav";
const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR4nGNgYAAAAAMAASsJTYQAAAAASUVORK5CYII=", "base64");
const CLIP = Buffer.from(Array.from({ length: 1000 }, (_, i) => i % 251));
const LONG = Buffer.alloc(9 * 1024 * 1024 + 123, 7);

function plant(dir) {
  const attachments = join(dir, "attachments");
  mkdirSync(attachments, { recursive: true });
  writeFileSync(join(attachments, NOTE_NAME), "0123456789".repeat(10));
  writeFileSync(join(attachments, IMAGE_NAME), PNG);
  writeFileSync(join(attachments, CLIP_NAME), CLIP);
  writeFileSync(join(attachments, VOICE_NAME), CLIP.subarray(0, 100));
  writeFileSync(join(attachments, LONG_NAME), LONG);
  writeFileSync(join(attachments, EMPTY_NAME), "");
  writeFileSync(join(attachments, LINKED_NAME), CLIP.subarray(0, 300));
  writeFileSync(join(attachments, WAV_NAME), CLIP.subarray(0, 64));
  rmSync(join(attachments, "link-out.mp4"), { force: true });
  symlinkSync("../config.json", join(attachments, "link-out.mp4"));
}

const TIME_KEYS = new Set(["at", "createdAt", "updatedAt"]);
const timeless = (value) => {
  if (Array.isArray(value)) return value.map(timeless);
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).map(([key, inner]) =>
      [key, TIME_KEYS.has(key) && typeof inner === "number" ? "<ms>" : timeless(inner)]));
  }
  return value;
};


const KEPT_HEADERS = ["content-type", "content-length", "content-range", "content-disposition", "cache-control", "x-content-type-options", "accept-ranges", "cdn-cache-control", "cloudflare-cdn-cache-control", "pragma", "vary", "x-openmausbot-media", "x-openmausbot-kept-original", "cross-origin-resource-policy", "referrer-policy"];

async function request(origin, path, { method = "GET", headers = {}, body } = {}) {
  const response = await fetch(origin + path, {
    method, headers, ...(body === undefined ? {} : { body }), signal: AbortSignal.timeout(30_000), redirect: "manual",
  });
  const bytes = Buffer.from(await response.arrayBuffer());
  const type = response.headers.get("content-type") ?? "";
  let parsed;
  if (/json/.test(type)) {
    try { parsed = bytes.length ? JSON.parse(bytes.toString("utf8")) : null; } catch { parsed = bytes.toString("utf8"); }
  } else {
    parsed = bytes.length > 4096 ? { bytes: bytes.length, sha: createHash("sha256").update(bytes).digest("hex") } : bytes.toString("latin1");
  }
  const kept = {};
  for (const name of KEPT_HEADERS) {
    const value = response.headers.get(name);
    if (value !== null && !(name === "content-length" && (/json/.test(type) || value === "0"))) kept[name] = value;
  }
  return { status: response.status, headers: kept, body: parsed };
}


const seedModule = (bot) => `
  import { acquireDataDirLease } from ${JSON.stringify(upstreamPath("server/data-dir-lease.ts"))};
  import { Store } from ${JSON.stringify(upstreamPath("server/store.ts"))};
  import { closeThreadRows } from ${JSON.stringify(upstreamPath("server/registry-dual.ts"))};
  import { closeMessageDb } from ${JSON.stringify(upstreamPath("server/message-db.ts"))};
  import { flushLaterSaves } from ${JSON.stringify(upstreamPath("server/save-batch.ts"))};
  const lease = acquireDataDirLease(process.env.OMB_DATA_DIR);
  const store = new Store(() => ({ instanceId: "claude", model: "claude-sonnet-5" }));
  const bot = store.bot(${JSON.stringify(bot)});
  const other = store.createBot({ name: "Other bot" }, { seedMessages: false });
  const say = (threadId, role, text, extra = {}) => store.appendMessage(threadId, { role, kind: "text", text, ...extra });
  const A = (name) => name;
  const tag = (name, shown) => "\\n<attached-file path=\\"" + A(name) + "\\" name=\\"" + shown + "\\" />";
  const m = {};
  const t = bot.threadId;
  m.clip = say(t, "user", "clip" + tag(${JSON.stringify(CLIP_NAME)}, "clip.mp4")).id;
  m.long = say(t, "user", "long" + tag(${JSON.stringify(LONG_NAME)}, "long.mp4")).id;
  m.empty = say(t, "user", "empty" + tag(${JSON.stringify(EMPTY_NAME)}, "empty.mp4")).id;
  m.linked = say(t, "user", "linked" + tag(${JSON.stringify(LINKED_NAME)}, "moving.mov")).id;
  m.wav = say(t, "user", "wav" + tag(${JSON.stringify(WAV_NAME)}, "tone.wav")).id;
  m.note = say(t, "user", "note" + tag(${JSON.stringify(NOTE_NAME)}, "note.txt")).id;
  m.linkOut = say(t, "user", "out" + tag("link-out.mp4", "out.mp4")).id;
  m.image = say(t, "user", "look ![pic](" + A(${JSON.stringify(IMAGE_NAME)}) + ")" + tag(${JSON.stringify(IMAGE_NAME)}, "pic.png")).id;
  m.twoImages = say(t, "user", "first ![a](" + A(${JSON.stringify(IMAGE_NAME)}) + ") and \\u00e9\\ud83d\\ude00 ![b](" + A(${JSON.stringify(NOTE_NAME)}) + ")" + tag(${JSON.stringify(IMAGE_NAME)}, "pic.png") + tag(${JSON.stringify(NOTE_NAME)}, "note.txt")).id;
  m.codeFirst = say(t, "user", "\\\`x\\\` ![pic](" + A(${JSON.stringify(IMAGE_NAME)}) + ")" + tag(${JSON.stringify(IMAGE_NAME)}, "pic.png")).id;
  m.notAttached = say(t, "user", "![pic](" + A(${JSON.stringify(IMAGE_NAME)}) + ")").id;
  m.clipAsImage = say(t, "user", "![v](" + A(${JSON.stringify(CLIP_NAME)}) + ")" + tag(${JSON.stringify(CLIP_NAME)}, "clip.mp4")).id;
  m.botMedia = say(t, "bot", "made these ![pic](" + A(${JSON.stringify(IMAGE_NAME)}) + ")", { attachments: [
    { kind: "file", path: A(${JSON.stringify(CLIP_NAME)}), name: "made.mp4", bytes: 1000, mime: "video/mp4" },
    { kind: "file", path: A(${JSON.stringify(VOICE_NAME)}), name: "voice.mp3", bytes: 100, mime: "audio/mpeg" },
    { kind: "image", path: A(${JSON.stringify(IMAGE_NAME)}), name: "pic.png", bytes: 70, mime: "image/png" },
    { kind: "file", path: A(${JSON.stringify(NOTE_NAME)}), name: "note.txt", bytes: 100, mime: "text/plain" },
    { kind: "image", path: A(${JSON.stringify(CLIP_NAME)}), name: "notimage.png", bytes: 100, mime: "image/png" } ] }).id;
  m.botLinked = say(t, "bot", "see [the clip](" + A(${JSON.stringify(CLIP_NAME)}) + ")").id;
  m.botMarkdownOnly = say(t, "bot", "![pic](" + A(${JSON.stringify(IMAGE_NAME)}) + ")").id;
  m.card = store.appendMessage(t, { role: "bot", kind: "activity", text: "" }).id;
  m.cardShares = store.appendMessage(t, { role: "bot", kind: "activity", text: "", attachments: [{ kind: "file", path: A(${JSON.stringify(CLIP_NAME)}), name: "card.mp4", bytes: 1000, mime: "video/mp4" }] }).id;
  m.otherClip = say(other.threadId, "user", "clip" + tag(${JSON.stringify(CLIP_NAME)}, "clip.mp4")).id;
  const room = store.createGroup("Media room", [bot.id], false, undefined, { completed: true });
  m.roomClip = say(room.threadId, "user", "clip" + tag(${JSON.stringify(CLIP_NAME)}, "clip.mp4")).id;
  flushLaterSaves();
  closeThreadRows();
  closeMessageDb();
  lease.release();
  console.log(JSON.stringify({ m, other: other.id, otherThread: other.threadId, room: room.id, roomThread: room.threadId, mainThread: bot.threadId }));
`;

async function seed(root, format) {
  const env = { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH };
  const last = ({ stdout }) => JSON.parse(stdout.trim().split("\n").at(-1));
  const base = last(await run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, format === 2 ? "seed-history-inline" : "seed-history", randomUUID(),
  ], { env, timeout: 30_000 }));
  const extra = last(await run(process.execPath, ["--input-type=module", "--eval", seedModule(base.bot)], { env, timeout: 30_000 }));
  plant(root);
  return { ...base, ...extra };
}

async function rig(t, { format = 3, signIn, dispatch = true, hold }) {
  const root = await mkdtemp(join(tmpdir(), "omb-history-"));
  const tools = await mkdtemp(join(tmpdir(), "omb-history-cli-"));
  const live = {};
  t.after(async () => {
    if (live.rust) { await waitForExit(live.rust.child, { signal: "SIGTERM" }); live.rust.lines.close(); }
    for (const node of live.nodes ?? []) await node.close();
    await removeTempDir(tools);
    await removeTempDir(root);
  });
  const seeded = await seed(root, format);
  await writeFile(join(root, "environment-id"), randomUUID());
  const cli = join(tools, "fake-claude");
  await writeFile(cli, `#!/bin/sh\nexport FAKE_CLAUDE_TOOL_CALLS='[]'\n${hold ? `export FAKE_CLAUDE_MODE=hang FAKE_CLAUDE_RELEASE=${quote(hold)}\n` : ""}exec ${quote(process.execPath)} ${quote(upstreamPath("server/testing/fake-claude-cli.ts"))} "$@"\n`, { mode: 0o700 });
  await writeFile(join(root, "config.json"), JSON.stringify({
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } }, ...(signIn ? { signIn } : {}),
  }));
  const owner = randomBytes(32).toString("base64url");
  live.nodes = [];
  const startNode = async (source) => {
    const node = await launchVerificationServer({ OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", FAKE_CLAUDE_TOOL_CALLS: "[]" },
      undefined, undefined, undefined, undefined, undefined, [], undefined, undefined, (config, copy) => {
        if (signIn) config.signIn = signIn;
        copyVerificationWorkspace(source, copy);
        copyFileSync(join(source, "environment-id"), join(copy, "environment-id"));
        plant(copy);
      }, { starter: seeded.bot, members: [seeded.bot, seeded.other] });
    live.nodes.push(node);
    return { url: node.info.url, dir: node.info.dataDir, close: () => node.close() };
  };
  const startRust = async (dir) => {
    const child = spawn(binary, [], {
      stdio: ["pipe", "pipe", "inherit"],
      env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1", HOME: root, PATH: process.env.PATH, ...(dispatch ? { OMB_CLAUDE_DISPATCH: "1" } : {}) },
    });
    child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
    const lines = createInterface({ input: child.stdout });
    const [line] = await once(lines, "line", { signal: AbortSignal.timeout(15_000) });
    assert.match(line, /^openmausbot server on http:\/\/127\.0\.0\.1:[1-9]\d*$/);
    return { child, lines, url: line.split(" ").at(-1), dir };
  };
  live.node = await startNode(root);
  live.rust = await startRust(root);
  const stopRust = async () => {
    await waitForExit(live.rust.child, { signal: "SIGTERM" });
    live.rust.lines.close();
    live.rust = null;
  };
  return { root, owner, seeded, live, startNode, startRust, stopRust };
}

const sidesOf = (rigged) => [rigged.live.node, rigged.live.rust];

async function pair(rigged, scopes, label) {
  const phones = [];
  for (const side of sidesOf(rigged)) {
    const owned = { "content-type": "application/json", origin: side.url, [ownerHeader]: rigged.owner };
    const invite = await request(side.url, "/api/auth/pairing", { method: "POST", headers: owned, body: JSON.stringify({ scopes }) });
    assert.equal(invite.status, 200, JSON.stringify(invite));
    const paired = await request(side.url, "/api/auth/pair", {
      method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ code: invite.body.code, label, cookie: false, attemptId: randomUUID() }),
    });
    assert.equal(paired.status, 200, JSON.stringify(paired));
    phones.push({ token: paired.body.token, id: paired.body.session.id });
  }
  return phones;
}

function actors(rigged, phones) {
  const sides = sidesOf(rigged);
  const bearer = (list) => (index) => ({ authorization: `Bearer ${list[index].token}` });
  return {
    owner: (index) => ({ origin: sides[index].url, [ownerHeader]: rigged.owner }),
    anonymous: () => ({}),
    unknown: () => ({ authorization: `Bearer omb_sess_${"x".repeat(43)}` }),
    ...Object.fromEntries(Object.entries(phones).map(([name, list]) => [name, bearer(list)])),
  };
}

const scrub = (value, dirs) => {
  if (typeof value === "string") return [...dirs].reverse().reduce((text, dir) => text.replaceAll(dir, "<data>"), value);
  if (Array.isArray(value)) return value.map((item) => scrub(item, dirs));
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, inner]) => [key, scrub(inner, dirs)]));
  return value;
};

const divergences = [];
let who = "";
const brief = (value) => JSON.stringify(value, (_key, inner) => typeof inner === "string" && inner.length > 90 ? inner.slice(0, 90) + "…" : inner);

function agree(answer, expected) {
  if (!isDeepStrictEqual(answer.rust, answer.node)) divergences.push(`[${who}] ${answer.label}\n    node: ${brief(answer.node)}\n    rust: ${brief(answer.rust)}`);
  if (expected !== undefined) assert.equal(answer.node.status, expected, `${answer.label} ${JSON.stringify(answer.node)}`);
  return answer.node;
}

function noDivergence() {
  const found = divergences.splice(0);
  assert.equal(found.length, 0, `${found.length} answers differ from pinned Node:\n${found.join("\n")}`);
}

const DEFAULT_ACTORS = ["owner", "admin", "client", "revoked", "anonymous", "unknown"];
const gaps = [];

const route = (seeded, message, thread = seeded.mainThread) => `/api/threads/${thread}/messages/${message}/file`;

async function each(rigged, actor, label, run) {
  const [theirs, ours] = await Promise.all(sidesOf(rigged).map((side, index) => run(side, index, actor(index))));
  const [nodeDirs, rustDirs] = [rigged.live.node.dir, rigged.live.rust.dir].map((dir) => [dir, realpathSync(dir)]);
  return { node: timeless(scrub(theirs, nodeDirs)), rust: timeless(scrub(ours, rustDirs)), label };
}

const unlinked = (value) => JSON.parse(JSON.stringify(value).replace(/media=[A-Za-z0-9_-]+/g, "media=<id>"));

async function link(rigged, actor, thread, message, body) {
  const ids = [];
  const answer = await each(rigged, actor, `LINK ${message} ${JSON.stringify(body)}`, async (side, index, headers) => {
    const got = await request(side.url, route(rigged.seeded, message, thread), {
      method: "POST", body: JSON.stringify(body), headers: { "content-type": "application/json", ...headers },
    });
    ids[index] = got.status === 200 ? got.body.url : null;
    return got;
  });
  return { answer: { ...answer, node: unlinked(answer.node), rust: unlinked(answer.rust) }, ids };
}

const play = (rigged, actor, ids, headers = {}, label = "PLAY") => each(rigged, actor, `${label} ${JSON.stringify(headers)}`, (side, index, own) =>
  request(side.url, ids[index], { headers: { ...headers, ...own } }));

const get = (rigged, actor, path, headers = {}) => each(rigged, actor, `GET ${path}`, (side, _index, own) =>
  request(side.url, path, { headers: { ...headers, ...own } }));

function settle(answer, expected) {
  if (answer.rust.status === 501 && answer.node.status !== 501) {
    gaps.push(`[${who}] ${answer.label}: Node ${answer.node.status}, Rust 501 ${brief(answer.rust.body)}`);
    return answer.node;
  }
  return agree(answer, expected);
}

const RANGES = [undefined, "bytes=0-9", "bytes=990-", "bytes=-5", "bytes=2000-", "bytes=0-0", "bytes=-0", "bytes=5-2", "bytes=0-9,20-29", "bytes=", "items=0-1", " bytes=1-2 ", "bytes=0-99999999999999999999", "bytes=-99999999999"];
const LONG_RANGES = [undefined, "bytes=0-", "bytes=8388608-", "bytes=9437183-", "bytes=9437184-", "bytes=-9000000", "bytes=100-8388607", "bytes=100-8388708"];

async function mediaBattery(rigged, actor, name) {
  who = name;
  const { m } = rigged.seeded;
  let served = 0;
  const asks = [
    ["clip", { path: `${CLIP_NAME}` }], ["clip", { path: `${CLIP_NAME}` }], ["clip", { path: `${CLIP_NAME}`, media: false }],
    ["clip", { path: `${CLIP_NAME}`, media: "true" }], ["clip", { path: `${VOICE_NAME}`, media: true }],
    ["clip", { path: `${CLIP_NAME}`, media: true, entry: "a" }], ["clip", { media: true }], ["clip", { path: "", media: true }],
    ["long", { path: `${LONG_NAME}`, media: true }], ["empty", { path: `${EMPTY_NAME}`, media: true }],
    ["linked", { path: `${LINKED_NAME}`, media: true }], ["wav", { path: `${WAV_NAME}`, media: true }],
    ["note", { path: `${NOTE_NAME}`, media: true }], ["image", { path: `${IMAGE_NAME}`, media: true }],
    ["linkOut", { path: "link-out.mp4", media: true }], ["notAttached", { path: `${IMAGE_NAME}`, media: true }],
    ["botMedia", { path: `${CLIP_NAME}`, media: true }], ["botMedia", { path: `${VOICE_NAME}`, media: true }],
    ["botMedia", { path: `${NOTE_NAME}`, media: true }], ["botMedia", { path: `${IMAGE_NAME}`, media: true }],
    ["botMedia", { path: `${LONG_NAME}`, media: true }], ["botLinked", { path: `${CLIP_NAME}`, media: true }],
    ["card", { path: `${CLIP_NAME}`, media: true }], ["cardShares", { path: `${CLIP_NAME}`, media: true }],
    ["cardShares", { path: `${VOICE_NAME}`, media: true }],
  ];
  for (const [key, body] of asks) {
    const issued = await link(rigged, actor, rigged.seeded.mainThread, m[key], body);
    const answer = settle(issued.answer);
    if (answer.status !== 200 || !issued.ids[0] || !issued.ids[1]) continue;
    served++;
    const ranges = key === "long" || key === "botMedia" && body.path.includes("7777") ? LONG_RANGES : RANGES;
    for (const range of ranges) settle(await play(rigged, actor, issued.ids, range ? { range } : {}));
    settle(await play(rigged, actor, issued.ids, {}, "PLAY AGAIN"));
  }
  for (const [thread, message] of [[rigged.seeded.otherThread, m.otherClip], [rigged.seeded.roomThread, m.roomClip], ["missing-thread", m.clip]]) {
    settle((await link(rigged, actor, thread, message, { path: `${CLIP_NAME}`, media: true })).answer);
  }
  settle((await link(rigged, actor, rigged.seeded.mainThread, "missing", { path: `${CLIP_NAME}`, media: true })).answer);
  settle((await link(rigged, actor, rigged.seeded.mainThread, m.clip, "{")).answer);
  return served;
}

async function crossBattery(rigged, issuer, other, name) {
  who = name;
  const { m } = rigged.seeded;
  const issued = await link(rigged, issuer, rigged.seeded.mainThread, m.clip, { path: `${CLIP_NAME}`, media: true });
  const own = settle(issued.answer);
  if (own.status !== 200) return own.status;
  settle(await play(rigged, other, issued.ids, { range: "bytes=0-9" }, "OTHER VIEWER"));
  settle(await play(rigged, issuer, issued.ids, { range: "bytes=0-9" }, "OWN VIEWER"));
  const ids = issued.ids;
  const swap = (path) => [ids[0].replace(/\/messages\/[^/]+\/file/, path), ids[1].replace(/\/messages\/[^/]+\/file/, path)];
  settle(await play(rigged, issuer, swap(`/messages/${m.otherClip}/file`), {}, "OTHER MESSAGE"));
  settle(await play(rigged, issuer, swap(`/messages/${m.long}/file`), {}, "ANOTHER MESSAGE"));
  settle(await play(rigged, issuer, ids.map((id) => id.replace(/media=.*/, "media=nope")), {}, "UNKNOWN ID"));
  settle(await play(rigged, issuer, ids.map((id) => id.replace(/media=.*/, "media=")), {}, "EMPTY ID"));
  settle(await play(rigged, issuer, ids.map((id) => id.replace(/media=/, "preview=1&media=")), {}, "PREVIEW WINS"));
  settle(await play(rigged, issuer, ids.map((id) => `${id}&media=other`), {}, "FIRST ID WINS"));
  return 200;
}

function offsetsOf(text) {
  return [...text.matchAll(/!\[/g)].map((hit) => hit.index);
}

async function previewBattery(rigged, actor, name) {
  who = name;
  const { m, mainThread } = rigged.seeded;
  const texts = (await request(rigged.live.node.url, `/api/threads/${mainThread}/messages?limit=200`, { headers: { origin: rigged.live.node.url, [ownerHeader]: rigged.owner } })).body.messages;
  let served = 0;
  const messages = ["image", "twoImages", "codeFirst", "notAttached", "clipAsImage", "botMedia", "botMarkdownOnly", "botLinked", "note", "clip", "card", "cardShares", "linkOut"];
  for (const key of messages) {
    const text = texts.find((message) => message.id === m[key])?.text ?? "";
    const refs = [...new Set([0, 1, 4, 5, 6, ...offsetsOf(text), ...offsetsOf(text).map((at) => at + 1), 9999, "x", "-1", "1.5", "1e3", "007", "99999999999999999999", ""])];
    for (const ref of refs) {
      const answer = settle(await get(rigged, actor, `${route(rigged.seeded, m[key])}?preview=1&ref=${ref}`));
      if (answer.status === 200) served++;
    }
    settle(await get(rigged, actor, `${route(rigged.seeded, m[key])}?preview=1`));
    settle(await get(rigged, actor, `${route(rigged.seeded, m[key])}`));
    settle(await get(rigged, actor, `${route(rigged.seeded, m[key])}?preview=2&ref=5`));
    settle(await get(rigged, actor, `${route(rigged.seeded, m[key])}?preview=%31&ref=5`));
    settle(await get(rigged, actor, `${route(rigged.seeded, m[key])}?preview=2&preview=1&ref=5`));
    settle(await get(rigged, actor, `${route(rigged.seeded, m[key])}?preview=1&preview=2&ref=5&ref=6`));
  }
  for (const [thread, message] of [[rigged.seeded.otherThread, m.image], [rigged.seeded.roomThread, m.roomClip], ["missing-thread", m.image], [mainThread, "missing"], [mainThread, "bad.id"]]) {
    settle(await get(rigged, actor, route(rigged.seeded, message, thread) + "?preview=1&ref=5"));
  }
  return served;
}

for (const format of [3, 2]) {
  test(`a message's pictures, sound and video are served, ranged and linked like pinned Node on format ${format}`, {
    skip: process.platform === "win32", timeout: 900_000,
  }, async (t) => {
    const rigged = await rig(t, { format });
    const phones = { admin: await pair(rigged, ["admin", "client"], "Admin phone"), client: await pair(rigged, ["client"], "Chat phone"),
      second: await pair(rigged, ["admin", "client"], "Second admin"), revoked: await pair(rigged, ["admin", "client"], "Lost phone") };
    for (const [index, side] of sidesOf(rigged).entries()) {
      await request(side.url, `/api/auth/sessions/${phones.revoked[index].id}`, { method: "DELETE", headers: { origin: side.url, [ownerHeader]: rigged.owner } });
    }
    const callers = actors(rigged, phones);
    const served = {}, previewed = {};
    for (const name of DEFAULT_ACTORS) {
      served[name] = await mediaBattery(rigged, callers[name], name);
      previewed[name] = await previewBattery(rigged, callers[name], name);
    }
    await crossBattery(rigged, callers.owner, callers.admin, "owner link, admin uses");
    await crossBattery(rigged, callers.admin, callers.owner, "admin link, owner uses");
    await crossBattery(rigged, callers.admin, callers.second, "admin link, second admin uses");
    await crossBattery(rigged, callers.admin, callers.client, "admin link, chat phone uses");
    await crossBattery(rigged, callers.client, callers.admin, "chat phone link, admin uses");
    await crossBattery(rigged, callers.owner, callers.anonymous, "owner link, nobody uses");
    console.log(`served ${JSON.stringify(served)} previewed ${JSON.stringify(previewed)}`);
    console.log(`gaps (${gaps.length}):\n${gaps.splice(0).join("\n")}`);
    noDivergence();
    assert.ok(served.owner >= 7 && served.admin >= 7 && served.client >= 7, JSON.stringify(served));
    assert.equal(served.revoked + served.anonymous + served.unknown, 0, JSON.stringify(served));
  });
}

test("a media link does not survive a restart of either server like pinned Node", { skip: process.platform === "win32", timeout: 300_000 }, async (t) => {
  const rigged = await rig(t, { format: 3 });
  const callers = actors(rigged, {});
  const { m } = rigged.seeded;
  const issued = await link(rigged, callers.owner, rigged.seeded.mainThread, m.clip, { path: `${CLIP_NAME}`, media: true });
  who = "restart";
  assert.equal(settle(issued.answer).status, 200);
  settle(await play(rigged, callers.owner, issued.ids, { range: "bytes=0-9" }, "BEFORE"));
  await rigged.stopRust();
  rigged.live.rust = await rigged.startRust(rigged.root);
  const reopened = await rigged.startNode(rigged.root);
  const old = rigged.live.node;
  rigged.live.node = reopened;
  await old.close();
  const later = actors(rigged, {});
  const after = await play(rigged, later.owner, issued.ids.map((id) => id), { range: "bytes=0-9" }, "AFTER");
  const second = await link(rigged, later.owner, rigged.seeded.mainThread, m.clip, { path: `${CLIP_NAME}`, media: true });
  settle(second.answer);
  settle(await play(rigged, later.owner, second.ids, {}, "NEW LINK"));
  const fresh = after.node.status;
  settle(after);
  noDivergence();
  assert.equal(fresh, 404);
});
