import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { once } from "node:events";
import { cp, mkdir, mkdtemp, readFile, readdir, rm, truncate, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { launchVerificationServer, upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { freePortBlock } from "../../../../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../../../../scripts/control-omb.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_BIN ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const INBOX_FILE = "place-inbox.json";
const LEASE_FILE = "openmausbot-server.lease";

async function get(url, path, headers = {}) {
  const response = await fetch(url + path, { headers, signal: AbortSignal.timeout(5_000) });
  const payload = await response.text();
  return { status: response.status, body: payload ? JSON.parse(payload) : null };
}

async function startRust(t, dir, owner) {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1" } });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const stdout = createInterface({ input: child.stdout });
  t.after(() => stdout.close());
  const [line] = await Promise.race([
    once(stdout, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  const url = line.split(" ").at(-1);
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  await waitFor(async () => (await get(url, "/api/auth/session", {
    origin: url, "sec-fetch-site": "same-origin", [ownerHeader]: owner,
  })).status === 200, 3_000);
  return { child, url };
}

async function startNode(t, dir, owner) {
  const port = await freePortBlock([0, 1]);
  const env = verificationServerEnvironment({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
  }, dir, port);
  const source = upstreamPath(".");
  const child = spawn(process.execPath, verificationServerArgs(env, source), { cwd: source, env, stdio: ["ignore", "ignore", "inherit"] });
  t.after(() => waitForExit(child, { signal: "SIGTERM" }));
  const url = `http://127.0.0.1:${port}`;
  await waitFor(async () => {
    assert.equal(child.exitCode, null, "pinned Node exited before serving the inbox");
    return (await get(url, "/api/health").catch(() => null))?.body?.pid === child.pid;
  }, 20_000);
  return { child, url };
}

async function copyWorkspace(source, target) {
  await cp(source, target, {
    recursive: true,
    filter: (path) => ![LEASE_FILE, "tmp"].some((name) => path === join(source, name)) && !path.endsWith(".sock"),
  });
}

async function digests(dir) {
  const out = {};
  for (const name of (await readdir(dir)).sort()) {
    if (name === LEASE_FILE || name.endsWith("-shm")) continue;
    const bytes = await readFile(join(dir, name)).catch((error) => (error.code === "EISDIR" ? null : Promise.reject(error)));
    if (bytes) out[name] = createHash("sha256").update(bytes).digest("hex");
  }
  return out;
}

const EMPTY = createHash("sha256").digest("hex");
function assertUnchanged(before, after) {
  for (const name of new Set([...Object.keys(before), ...Object.keys(after)])) {
    const initializedWal = name.endsWith("-wal") && before[name] === undefined && after[name] === EMPTY;
    assert.ok(initializedWal || before[name] === after[name], `${name} changed while Rust only read it`);
  }
}

async function seedWithNode(t, root, owner) {
  const guest = {
    id: "guest-line", botId: "guest-bot", threadId: "guest-thread", guest: "guest",
    kind: "notice", from: "Guest Bot", text: "Private guest notice", at: Date.now(),
  };
  const server = await launchVerificationServer({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0",
  }, t.signal, undefined, undefined, undefined, { scripted: true }, [], undefined, undefined, (_config, directory) => {
    return writeFile(join(directory, INBOX_FILE), JSON.stringify({ version: 1, lines: [guest], seenAsks: [] }), { mode: 0o600 });
  });
  t.after(() => server.close());
  const request = async (path, status, body) => {
    const response = await fetch(server.info.url + path, {
      method: body === undefined ? "GET" : "POST",
      signal: AbortSignal.timeout(10_000),
      headers: { [ownerHeader]: owner, origin: server.info.url, ...(body === undefined ? {} : { "content-type": "application/json" }) },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const payload = await response.json();
    assert.equal(response.status, status, JSON.stringify(payload));
    return payload;
  };
  const { bot } = await request("/api/bots", 201, {
    name: "Inbox Bot", modelSelection: { instanceId: "claude", model: "claude-sonnet-5" },
  });
  const botPath = `/api/bots/${bot.id}`;
  const { task: news } = await request(`${botPath}/tasks`, 201, { title: "Background work" });
  const { task: ask } = await request(`${botPath}/tasks`, 201, { title: "Question" });
  const { task: passed } = await request(`${botPath}/tasks`, 201, { title: "Overtaken" });
  await writeFile(join(server.info.dataDir, "room-plan.json"), JSON.stringify({
    [bot.id]: { script: [
      {
        key: "news", match: ["INBOX-NEWS"], reply: "Sent the news.",
        steps: [{ server: "agents", tool: "message_person", arguments: { message: "  The report is ready.  " } }],
      },
      { key: "ask", match: ["INBOX-ASK"], reply: "NEEDS INPUT: Which page should I use?" },
      { key: "pass", match: ["INBOX-QUESTION"], reply: "NEEDS INPUT: Which colour should I use?" },
      { key: "later", match: ["INBOX-LATER"], reply: "Noted." },
    ] },
  }));
  const inbox = () => request("/api/inbox", 200);
  const settled = async (threadId) => waitFor(async () => {
    const { bot: current } = await request(`${botPath}?messages=200`, 200);
    const task = current.tasks.find((one) => one.threadId === threadId);
    return task && !task.busy && task.activity !== "working";
  }, 20_000);
  await request(`${botPath}/messages`, 202, { text: "INBOX-NEWS", threadId: news.threadId });
  await waitFor(async () => (await inbox()).rows.some((row) => row.kind === "message"), 20_000);
  await settled(news.threadId);
  for (const [thread, text] of [[ask, "INBOX-ASK"], [passed, "INBOX-QUESTION"]]) {
    await request(`${botPath}/messages`, 202, { text, threadId: thread.threadId });
    await waitFor(async () => (await inbox()).rows.some((row) => row.kind === "ask" && row.origin?.threadId === thread.threadId), 20_000);
    await settled(thread.threadId);
  }
  await request(`${botPath}/messages`, 202, { text: "INBOX-LATER", threadId: passed.threadId });
  await waitFor(async () => !(await inbox()).rows.some((row) => row.kind === "ask" && row.origin?.threadId === passed.threadId), 20_000);
  await settled(passed.threadId);
  const transcript = await request(`/api/threads/${news.threadId}/messages`, 200);
  const asked = transcript.messages.find((message) => message.role === "user" && message.text === "INBOX-NEWS");
  const view = await inbox();
  const { bots } = await request("/api/bots?messages=0", 200);
  const starter = bots.find((one) => one.id !== bot.id);
  await waitForExit(server.child, { signal: "SIGTERM" });
  await copyWorkspace(server.info.dataDir, root);
  return { bot, news, ask, passed, starter, view, askedAt: asked.at };
}

async function withinRustRosterScope(dir) {
  const path = join(dir, "bots.json");
  const bots = JSON.parse(await readFile(path, "utf8"));
  for (const bot of bots) {
    delete bot.mascotMaterial;
    for (const task of bot.tasks ?? []) delete task.approvalMode;
  }
  await writeFile(path, JSON.stringify(bots));
}

async function addLines(dir, seeded) {
  const path = join(dir, INBOX_FILE);
  const file = JSON.parse(await readFile(path, "utf8"));
  const { bot, news, ask, passed, askedAt } = seeded;
  const line = (id, fields) => ({ id, botId: bot.id, threadId: news.threadId, kind: "notice", from: bot.name, text: id, at: askedAt, ...fields });
  file.lines.push(
    line("answered-there", { kind: "message", at: askedAt - 1 }),
    line("awaiting-reply", { kind: "message", at: askedAt - 2, untilReply: true, groupId: "room-elsewhere" }),
    line("marked-done", { kind: "message", at: askedAt - 3, done: true, seen: true }),
    line("read-result", { kind: "result", threadId: ask.threadId, seen: true, at: askedAt - 4, job: ask.threadId }),
    line("unread-result", { kind: "result", threadId: passed.threadId, at: askedAt - 5,
      workingFor: { botId: "elsewhere", name: "Elsewhere" } }),
    line("handed-result", { kind: "result", threadId: passed.threadId, workingFor: { botId: "elsewhere", name: "Elsewhere" }, job: ask.threadId }),
    line("trimmed-notice", { threadId: passed.threadId, text: `\uFEFF  ${"🐭".repeat(1_000)}  \n`, at: askedAt - 6 }),
    line("unknown-thread", { botId: "gone-bot", threadId: "gone-thread", at: askedAt + 1e6 }),
    line("guest-result", { kind: "result", guest: "someone", seen: true }),
    ...Array.from({ length: 205 }, (_, at) => line(`bulk-${at}`, { botId: "gone-bot", threadId: "gone-thread", seen: true,
      done: at % 2 === 0, at: askedAt - 10 - at })),
  );
  file.seenAsks.push(seeded.view.rows.find((row) => row.kind === "ask").id);
  await writeFile(path, JSON.stringify(file), { mode: 0o600 });
}

function addCards(dir, seeded) {
  const db = new DatabaseSync(join(dir, "messages.db"));
  try {
    const append = (threadId, row) => {
      const last = db.prepare("SELECT id, at FROM messages WHERE thread_id = ? ORDER BY rowid DESC LIMIT 1").get(threadId);
      const message = { at: (last?.at ?? Date.now()) + 1, parentId: last?.id ?? null, role: "bot", ...row };
      db.prepare("INSERT INTO messages (thread_id, id, at, role, kind, text, json) VALUES (?, ?, ?, ?, ?, ?, ?)")
        .run(threadId, message.id, message.at, message.role, message.kind, message.text ?? null, JSON.stringify(message));
      db.prepare("INSERT OR REPLACE INTO thread_state (thread_id, active_leaf_id) VALUES (?, ?)").run(threadId, message.id);
    };
    const question = seeded.view.rows.find((row) => row.kind === "ask");
    const card = (requestId, extra = {}) => ({ title: "Your bot has a question", subtitle: requestId, options: [], requestId, ...extra });
    append(seeded.ask.threadId, { id: "secret-card", kind: "secret", text: "key", secret: { label: "  Stripe key  " } });
    append(seeded.news.threadId, { id: "routine-ask", kind: "text", text: "Report\n\n  Ship it?  ",
      automation: { routineId: "r1", needsYou: true } });
    append(seeded.passed.threadId, { id: "peer-card", kind: "options", card: card("peer-request", { tool: "ask_bot" }) });
    append(seeded.passed.threadId, { id: "computer-card", kind: "options", card: card("computer-request", { tool: "use_your_computer" }) });
    append(seeded.starter.threadId, { id: "question-copy", kind: "options", card: card("copied-request"),
      automation: { routineId: "r2", copyOf: question.id } });
    append(seeded.starter.threadId, { id: "connector-card", kind: "connector", text: "Connect Gmail",
      connector: { label: "Gmail", resumeKey: "k1", status: "pending" } });
  } finally {
    db.close();
  }
}

async function readBoth(rust, node, headers) {
  const out = {};
  for (const path of ["/api/inbox", "/api/inbox/count"]) {
    const [ours, theirs] = await Promise.all([get(rust.url, path, headers), get(node.url, path, headers)]);
    assert.deepEqual(ours, theirs, path);
    out[path] = ours.body;
  }
  return out;
}

test("the default backend serves the standalone inbox as pinned Node does, read-only", {
  skip: process.platform === "win32", timeout: 180_000,
}, async (t) => {
  const base = await mkdtemp(join(tmpdir(), "omb-inbox-reads-"));
  t.after(() => removeTempDir(base));
  const root = join(base, "seed");
  const owner = randomBytes(32).toString("base64url");
  const desktop = { "sec-fetch-site": "same-origin", [ownerHeader]: owner };
  const seeded = await seedWithNode(t, root, owner);
  assert.deepEqual(seeded.view.rows.map((row) => row.kind).sort(), ["ask", "message"]);
  await withinRustRosterScope(root);
  await addLines(root, seeded);
  addCards(root, seeded);
  const nodeDir = join(base, "node");
  await copyWorkspace(root, nodeDir);
  const before = await digests(root);

  const [rust, node] = await Promise.all([startRust(t, root, owner), startNode(t, nodeDir, owner)]);
  const { "/api/inbox": view, "/api/inbox/count": count } = await readBoth(rust, node, desktop);
  const ids = view.rows.map((row) => row.id);
  assert.ok(ids.includes(seeded.view.rows.find((row) => row.kind === "ask").id), "the open question is listed");
  assert.ok(!view.rows.some((row) => row.origin?.threadId === seeded.passed.threadId && row.kind === "ask"), "a question written past is not listed");
  assert.ok(!ids.includes("guest-line") && !ids.includes("guest-result") && !ids.includes("handed-result"));
  const tabs = Object.fromEntries(view.rows.map((row) => [row.id, row.tab]));
  assert.deepEqual(Object.fromEntries(Object.entries(tabs).filter(([id]) => !id.startsWith("bulk-"))), {
    [seeded.view.rows.find((row) => row.kind === "ask").id]: "needs-you",
    "secret-card": "needs-you", "routine-ask": "needs-you", "connector-card": "needs-you",
    [seeded.view.rows.find((row) => row.kind === "message").id]: "info",
    "unknown-thread": "info", "awaiting-reply": "info", "unread-result": "info", "trimmed-notice": "info",
    "answered-there": "done", "marked-done": "done", "read-result": "done",
  });
  assert.equal(view.rows.length, 199, "the copied question leaves a full view of 200 rows");
  assert.ok(!ids.some((id) => ["question-copy", "peer-card", "computer-card"].includes(id)));
  assert.equal(view.rows.at(-1).tab, "done");
  assert.ok(count.count > 0);

  for (const headers of [
    { "sec-fetch-site": "same-origin" },
    { "sec-fetch-site": "cross-site", [ownerHeader]: owner },
    { origin: "http://attacker.example", "sec-fetch-site": "same-origin", [ownerHeader]: owner },
  ]) {
    for (const path of ["/api/inbox", "/api/inbox/count"]) {
      const [ours, theirs] = await Promise.all([get(rust.url, path, headers), get(node.url, path, headers)]);
      assert.equal(ours.status, theirs.status, `${path} ${JSON.stringify(headers)}`);
      assert.ok(ours.status >= 400, `${path} ${JSON.stringify(headers)}`);
    }
  }
  for (const path of ["/api/inbox/read-all", `/api/inbox/${ids[0]}/read`, `/api/inbox/${ids[0]}/done`]) {
    const response = await fetch(rust.url + path, { method: "POST", headers: { [ownerHeader]: owner }, signal: AbortSignal.timeout(3_000) });
    await response.arrayBuffer();
    assert.ok([404, 405].includes(response.status), `${path} answered ${response.status}`);
  }
  await waitForExit(rust.child, { signal: "SIGTERM" });
  assertUnchanged(before, await digests(root));

  await writeFile(join(nodeDir, INBOX_FILE), "{");
  await waitForExit(node.child, { signal: "SIGTERM" });
  const malformedNode = await startNode(t, nodeDir, owner);
  const asksOnly = await get(malformedNode.url, "/api/inbox", desktop);
  assert.deepEqual(asksOnly.body.rows, view.rows.filter((row) => row.kind === "ask").map((row) => ({ ...row, unread: true })));
  const asksOnlyCount = await get(malformedNode.url, "/api/inbox/count", desktop);
  const inbox = join(root, INBOX_FILE);
  const variants = [
    ["truncated", () => writeFile(inbox, "{")],
    ["another version", () => writeFile(inbox, JSON.stringify({ version: 2, lines: [], seenAsks: [] }))],
    ["a line too long", () => writeFile(inbox, JSON.stringify({ version: 1, seenAsks: [], lines: [{
      id: "x".repeat(513), botId: "b", threadId: "t", kind: "notice", from: "", text: "", at: 1 }] }))],
    ["oversized", () => truncate(inbox, 200 * 1024 * 1024)],
    ["a directory", async () => { await rm(inbox); await mkdir(inbox); }],
  ];
  for (const [name, corrupt] of variants) {
    await corrupt();
    const reread = await startRust(t, root, owner);
    assert.deepEqual(await get(reread.url, "/api/inbox", desktop), asksOnly, name);
    assert.deepEqual(await get(reread.url, "/api/inbox/count", desktop), asksOnlyCount, name);
    await waitForExit(reread.child, { signal: "SIGTERM" });
  }
});
