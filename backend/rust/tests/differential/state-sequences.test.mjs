// Random send / stream / Stop / retry / restart / switchback sequences, replayed step by step
// against pinned Node and the Rust contract build, comparing the stored conversation after each.
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { connect } from "node:net";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { freePortBlock } from "../../../../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../../../../scripts/control-omb.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const contractBinary = process.env.OMB_RUST_CONTRACT_BIN ?? fileURLToPath(new URL("../../target/contract-fixture/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const SEQUENCES = Number(process.env.OMB_MODEL_SEQUENCES ?? 3);
const FIRST_SEED = Number(process.env.OMB_MODEL_SEED ?? 1);
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";

async function call(server, method, path, body) {
  const response = await fetch(server.url + path, {
    method, signal: AbortSignal.timeout(60_000),
    headers: { [ownerHeader]: server.owner, origin: server.url, "sec-fetch-site": "same-origin", "content-type": "application/json" },
    ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
  });
  const text = await response.text();
  return { status: response.status, body: text ? JSON.parse(text) : null };
}

async function startRust(world) {
  const child = spawn(contractBinary, [], {
    stdio: ["pipe", "pipe", "inherit"],
    env: { OMB_DATA_DIR: world.dir, OMB_DESKTOP_PARENT: "1", OMB_CLAUDE_DISPATCH: "1", HOME: world.root, PATH: process.env.PATH },
  });
  world.children.push(child);
  const stdout = createInterface({ input: child.stdout });
  child.once("close", () => stdout.close());
  const [line] = await once(stdout, "line", { signal: AbortSignal.timeout(60_000) });
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: world.owner }) + "\n");
  const server = { child, url: line.split(" ").at(-1), owner: world.owner };
  await waitFor(async () => (await call(server, "GET", "/api/auth/session")).status === 200, 30_000);
  return server;
}

async function startNode(world) {
  const port = await freePortBlock([0, 1]);
  const env = verificationServerEnvironment({
    OMB_TEST_DESKTOP_OWNER_TOKEN: world.owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
  }, world.dir, port);
  const source = upstreamPath(".");
  const child = spawn(process.execPath, verificationServerArgs(env, source), { cwd: source, env, stdio: ["ignore", "ignore", "inherit"] });
  world.children.push(child);
  const server = { child, url: `http://127.0.0.1:${port}`, owner: world.owner };
  await waitFor(async () => {
    assert.equal(child.exitCode, null, "pinned Node exited before serving the workspace");
    return (await call(server, "GET", "/api/health").catch(() => null))?.body?.pid === child.pid;
  }, 120_000);
  return server;
}

async function world(t, side) {
  const root = await mkdtemp(join(tmpdir(), `omb-state-${side}-`));
  const dir = join(root, "workspace");
  const self = { side, root, dir, owner: randomBytes(32).toString("base64url"), children: [] };
  t.after(async () => {
    await Promise.all(self.children.map((child) => waitForExit(child, { signal: "SIGKILL" })));
    await removeTempDir(root);
  });
  await mkdir(join(dir, "tmp"), { recursive: true });
  const { stdout } = await run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), dir, "seed-http", randomUUID(),
  ], { env: { HOME: dir, OMB_DATA_DIR: dir, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 120_000 });
  await writeFile(join(dir, "environment-id"), randomUUID());
  const seeded = JSON.parse(stdout.trim().split("\n").at(-1));
  self.bot = seeded.bot;
  self.thread = seeded.active;
  // Reading a bot's own file is answered without a card.
  self.note = join(dir, "workspaces", self.bot, "note.md");
  await mkdir(join(dir, "workspaces", self.bot), { recursive: true });
  await writeFile(self.note, "note\n");
  self.gate = join(root, "finish");
  self.launches = join(root, "launches.jsonl");
  const cli = join(root, "claude");
  await writeFile(cli, [
    "#!/bin/sh",
    "export FAKE_CLAUDE_MODE=slow FAKE_CLAUDE_TOOL_CALLS='[]'",
    `export FAKE_CLAUDE_SLOW_FINISH_GATE=${quote(self.gate)}`,
    `export FAKE_CLAUDE_LAUNCHES=${quote(self.launches)}`,
    `export FAKE_CLAUDE_DUMP=${quote(join(root, "dump.json"))}`,
    `exec ${[process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ")} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(dir, "config.json"), JSON.stringify({
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
  self.server = side === "node" ? await startNode(self) : await startRust(self);
  self.sends = [];
  self.running = false;
  return self;
}

async function history(self, server = self.server) {
  const page = await call(server, "GET", `/api/threads/${self.thread}/messages`);
  assert.equal(page.status, 200, JSON.stringify(page.body));
  return page.body.messages;
}

/** What the person sees of a row, with ids replaced by positions. */
function shape(rows) {
  const at = (id) => (id === undefined || id === null ? null : rows.findIndex((row) => row.id === id));
  return rows.map((row) => ({
    // The fake echoes its prompt on resume, and only Node's carries a send-time header.
    role: row.role, kind: row.kind,
    text: row.kind === "digest" ? undefined : row.text?.replace(/Current time when this message was sent: [^\n]*\n\n/, ""),
    parent: at(row.parentId), request: at(row.requestMessageId),
    pending: row.requestPending ?? null, cancelled: row.requestCancelled ?? null,
    terminal: row.turnTerminal ?? null, succeeded: row.turnSucceeded ?? null,
    // Rust publishes a fixed cause where Node publishes the CLI's own wording.
    // The approval chip quotes a path under each side's own temporary folder.
    tool: row.tool && { name: row.tool.name.replace(/^error: .*/, "error").replace(/^(approved Read \([^)]*\)): .*/, "$1"), ok: row.tool.ok },
    card: row.card && { tool: row.card.tool, answered: row.card.answered ?? null, dismissed: row.card.dismissed ?? null },
  }));
}

function invariants(self, rows) {
  rows.slice(1).forEach((row, index) => {
    assert.equal(row.parentId, rows[index].id, `${self.side}: row ${index + 1} (${row.kind}) left the branch`);
  });
  for (const { sendId, text } of self.sends) {
    const own = rows.filter((row) => row.sendId === sendId);
    assert.equal(own.length, 1, `${self.side}: ${text} stored ${own.length} times`);
    assert.equal(own[0].text, text);
  }
}

async function launch(self) {
  return waitFor(async () => {
    const rows = (await readFile(self.launches, "utf8").catch(() => "")).trim().split("\n").filter(Boolean).map(JSON.parse);
    return rows.filter(({ argv }) => argv.includes("stream-json") && !argv.includes("--no-session-persistence"))
      .reverse().find(({ pid }) => { try { return process.kill(pid, 0); } catch { return false; } })?.pid;
  }, 180_000);
}

const idle = async (self) => {
  await waitFor(async () => {
    const snapshot = await call(self.server, "GET", "/api/bots?messages=1");
    const bot = snapshot.body.bots.find(({ id }) => id === self.bot);
    return bot.tasks.find(({ threadId }) => threadId === self.thread).busy !== true;
  }, 180_000);
  self.running = false;
};

const PATHS = (self) => `/api/bots/${self.bot}/messages`;

/** Returns false when the operation does not apply in the current state. */
async function apply(self, op, step) {
  if (op === "send") {
    if (self.running) return false;
    const send = { threadId: self.thread, text: `request ${step}`, sendId: randomUUID() };
    const accepted = await call(self.server, "POST", PATHS(self), send);
    assert.equal(accepted.status, 202, `${self.side}: ${JSON.stringify(accepted.body)}`);
    self.sends.push(send);
    self.running = true;
    // The reply is committed before the gate holds the turn open.
    await waitFor(async () => {
      const rows = await history(self);
      return rows.slice(rows.findIndex((row) => row.sendId === send.sendId)).some((row) => row.role === "bot" && row.kind === "text");
    }, 180_000).catch(async (cause) => {
      throw new Error(`${self.side}: no reply to step ${step}: ${JSON.stringify((await history(self)).filter((row) => row.tool).map((row) => row.tool.name))}`, { cause });
    });
    return true;
  }
  if (op === "retry") {
    if (!self.sends.length) return false;
    const send = self.sends.at(-1);
    const answer = await call(self.server, "POST", PATHS(self), send);
    assert.equal(answer.status, 202, `${self.side}: retry answered ${JSON.stringify(answer.body)}`);
    assert.equal(answer.body.message.sendId, send.sendId);
    return true;
  }
  if (op === "stop") {
    const answer = await call(self.server, "POST", `/api/bots/${self.bot}/interrupt`, { threadId: self.thread });
    assert.equal(answer.status, 200, `${self.side}: ${JSON.stringify(answer.body)}`);
    await idle(self);
    return true;
  }
  if (op === "restart" || op === "switch") {
    if (self.running) return false;
    await waitForExit(self.server.child, { signal: op === "restart" ? "SIGKILL" : "SIGTERM" });
    if (op === "switch" && self.side === "rust") {
      const before = shape(await history(self, self.server = await startNode(self)));
      self.node = before;
      await waitForExit(self.server.child, { signal: "SIGTERM" });
    }
    self.server = self.side === "node" ? await startNode(self) : await startRust(self);
    return true;
  }
  if (!self.running) return false;
  if (op === "finish") {
    await writeFile(self.gate, "finish");
    await idle(self);
    await rm(self.gate);
    return true;
  }
  if (op === "fail") {
    process.kill(await launch(self), "SIGKILL");
    await idle(self);
    return true;
  }
  const pid = await launch(self);
  const socket = await waitFor(() => new Promise((resolve) => {
    const candidate = connect(`/tmp/fake-claude-ask-${pid}.sock`);
    candidate.once("connect", () => resolve(candidate));
    candidate.once("error", () => resolve(false));
  }), 60_000);
  const toolId = `toolu_${step}`;
  if (op === "auto") {
    const approvals = async () => (await history(self)).filter((row) => row.tool?.name.startsWith("approved Read")).length;
    const before = await approvals();
    socket.write(JSON.stringify({ t: "ask", id: toolId, tool: "Read", input: { file_path: self.note } }) + "\n");
    await waitFor(async () => (await approvals()) > before, 60_000);
    socket.destroy();
    return true;
  }
  socket.write(JSON.stringify({ t: "ask", id: toolId, tool: "Bash", input: { command: "echo fixture approval" } }) + "\n");
  await waitFor(async () => (await history(self)).some((row) => row.card?.requestId === toolId), 60_000);
  if (op === "answered-card") {
    const answered = await call(self.server, "POST", `/api/bots/${self.bot}/respond`, { threadId: self.thread, requestId: toolId, behavior: "allow" });
    assert.equal(answered.status, 200, `${self.side}: ${JSON.stringify(answered.body)}`);
    await waitFor(async () => (await history(self)).some((row) => row.card?.requestId === toolId && row.card.answered !== undefined), 60_000);
  }
  socket.destroy();
  return true;
}

function generate(seed) {
  let state = (seed * 0x9e3779b1) >>> 0 || 1;
  const below = (n) => {
    state ^= state << 13; state >>>= 0;
    state ^= state >>> 17;
    state ^= state << 5; state >>>= 0;
    return state % n;
  };
  const idleOps = ["send", "send", "send", "retry", "restart", "switch", "stop"];
  const liveOps = ["finish", "finish", "stop", "stop", "fail", "card", "answered-card", "auto", "auto", "retry"];
  const ops = [];
  let running = false;
  let openCard = false;
  while (ops.length < 9) {
    const op = (running ? liveOps : idleOps)[below(running ? liveOps.length : idleOps.length)];
    // Known divergence: Rust reads nothing from the engine while a card is open.
    if (openCard && op !== "stop" && op !== "retry") continue;
    openCard = op === "card" || (openCard && op === "retry");
    ops.push(op);
    if (op === "send") running = true;
    if (["finish", "stop", "fail"].includes(op)) running = false;
  }
  return ops;
}

async function replay(t, ops) {
  const [node, rust] = await Promise.all([world(t, "node"), world(t, "rust")]);
  for (const [step, op] of ops.entries()) {
    const applied = [await apply(node, op, step), await apply(rust, op, step)];
    assert.equal(applied[1], applied[0]);
    const rows = [await history(node), await history(rust)];
    const label = `step ${step} ${op} of ${ops.slice(0, step + 1).join(" ")}`;
    assert.deepEqual(shape(rows[1]), shape(rows[0]), label);
    // A switchback view taken by Node of the Rust-written workspace must equal Rust's own.
    if (op === "switch" && applied[1]) assert.deepEqual(rust.node, shape(rows[1]), label);
    invariants(node, rows[0]);
    invariants(rust, rows[1]);
  }
  // Node reopens whatever Rust wrote last.
  const last = ops.findLast((op) => op !== "retry") === "card" ? "stop" : "finish";
  if (node.running) for (const self of [node, rust]) await apply(self, last, ops.length);
  for (const self of [node, rust]) await waitForExit(self.server.child, { signal: "SIGTERM" });
  const reopened = [await startNode(node), await startNode(rust)];
  assert.deepEqual(shape(await history(rust, reopened[1])), shape(await history(node, reopened[0])), `reopen after ${ops.join(" ")}`);
}

for (let seed = FIRST_SEED; seed < FIRST_SEED + SEQUENCES; seed += 1) {
  test(`state sequence ${seed} matches pinned Node`, { skip: process.platform === "win32", timeout: 900_000 }, async (t) => {
    const ops = generate(seed);
    t.diagnostic(ops.join(" "));
    await replay(t, ops);
  });
}
// Shrunk forms of turns that settled while an automatic approval chip was their newest row.
for (const end of ["fail", "finish", "stop"]) {
  test(`${end} after an automatic approval keeps and settles the reply before it`, {
    skip: process.platform === "win32", timeout: 600_000,
  }, (t) => replay(t, ["send", "auto", end]));
}
// Shrunk forms of turns that settled while a permission card was their newest row.
for (const end of ["fail", "finish", "stop"]) {
  test(`${end} after a permission card keeps and settles the reply before it`, {
    skip: process.platform === "win32", timeout: 600_000,
  }, (t) => replay(t, ["send", "answered-card", end]));
}
for (const [name, ops] of [
  ["an engine that dies under an open card ends the turn", ["send", "card", "fail"]],
  ["an engine that finishes under an open card ends the turn", ["send", "card", "finish"]],
  ["a second ask shows its own card", ["send", "card", "card"]],
]) {
  test(name, { todo: "Rust does not read the engine while a card is open" }, (t) => replay(t, ops));
}
for (const [name, ops] of [
  ["an idle Stop after a failed turn cancels its pending request", ["send", "fail", "stop"]],
  ["a second idle Stop changes nothing", ["send", "fail", "stop", "stop", "send"]],
  ["an idle Stop after a finished turn matches Node", ["send", "finish", "stop"]],
  ["an idle Stop after a restart leaves the failed request alone", ["send", "fail", "restart", "stop"]],
]) {
  test(name, { skip: process.platform === "win32", timeout: 600_000 }, (t) => replay(t, ops));
}
// Pinned Node resumes a turn it cut off itself because the turn is a coordinator assignment; Rust has
// none, so Rust settles the turn as interrupted and Node must open that without resuming it.
test("a turn Rust cut off by shutdown is settled as interrupted and Node does not resume it", {
  skip: process.platform === "win32", timeout: 900_000,
}, async (t) => {
  const [node, rust] = await Promise.all([world(t, "node"), world(t, "rust")]);
  for (const self of [node, rust]) await apply(self, "send", 0);
  await apply(node, "fail", 1);
  await waitForExit(rust.server.child, { signal: "SIGTERM" });
  rust.server = await startNode(rust);
  const rows = await history(rust);
  assert.deepEqual(shape(rows), shape(await history(node)));
  const notice = rows.find((row) => row.tool?.ok === false).tool;
  assert.equal(notice.name, "error: turn interrupted — OpenMausBot restarted");
  assert.equal(notice.nameCode, "chat.notice.restartInterrupted");
  await new Promise((resolve) => setTimeout(resolve, 3_000));
  const later = await history(rust);
  assert.ok(!later.some((row) => row.tool?.name === "Resuming after a restart"));
  assert.deepEqual(shape(later), shape(rows));
  rust.running = false;
  assert.ok(await apply(rust, "send", 2));
  await apply(rust, "finish", 3);
  invariants(rust, await history(rust));
});
