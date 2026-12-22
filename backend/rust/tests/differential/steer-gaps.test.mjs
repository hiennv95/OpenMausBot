import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { connect } from "node:net";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { upstreamPath } from "../../../../verification/upstream-source.mjs";
import { removeTempDir, waitForExit } from "../../../../server/testing/cleanup.ts";
import { openSse } from "../../../../server/testing/sse.ts";
import { freePortBlock } from "../../../../server/testing/ports.ts";
import { verificationServerArgs, verificationServerEnvironment } from "../../../../scripts/control-omb.ts";
import { waitFor } from "../../../../companion/test/e2e/wait.ts";

const binary = process.env.OMB_RUST_DISPATCH_BIN ?? process.env.OMB_RUST_BIN
  ?? fileURLToPath(new URL("../../target/release/omb-backend", import.meta.url));
const ownerHeader = "x-openmausbot-desktop-owner";
const run = promisify(execFile);
const quote = (value) => "'" + value.replaceAll("'", "'\\''") + "'";

async function call(server, method, path, body, headers) {
  const response = await fetch(server.url + path, {
    method, signal: AbortSignal.timeout(server.timeout ?? 5_000),
    headers: headers ?? { [ownerHeader]: server.owner, origin: server.url, "content-type": "application/json" },
    ...(body !== undefined ? { body: typeof body === "string" ? body : JSON.stringify(body) } : {}),
  });
  const text = await response.text();
  let parsed = text;
  try {
    parsed = text ? JSON.parse(text) : null;
  } catch {}
  return { status: response.status, body: parsed };
}

async function startRust(children, dir, owner, env) {
  const child = spawn(binary, [], { stdio: ["pipe", "pipe", "inherit"], env: { OMB_DATA_DIR: dir, OMB_DESKTOP_PARENT: "1", ...env } });
  children.push(child);
  const stdout = createInterface({ input: child.stdout });
  child.once("close", () => stdout.close());
  const [line] = await Promise.race([
    once(stdout, "line", { signal: AbortSignal.timeout(10_000) }),
    once(child, "exit").then(([code, signal]) => assert.fail(`Rust exited before listening: ${code ?? signal}`)),
  ]);
  const url = line.split(" ").at(-1);
  child.stdin.end(JSON.stringify({ type: "openmausbot:desktop-mutation-token", token: owner }) + "\n");
  await waitFor(async () => (await call({ url }, "GET", "/api/auth/session", undefined, {
    origin: url, "sec-fetch-site": "same-origin", [ownerHeader]: owner,
  })).status === 200, 3_000);
  return { child, url };
}

async function startNode(children, dir, owner) {
  const port = await freePortBlock([0, 1]);
  const env = verificationServerEnvironment({
    OMB_TEST_DESKTOP_OWNER_TOKEN: owner, OMB_DEV_TRUST_LOCAL_BROWSER: "0", OMB_VERIFY_LOOPBACK_ONLY: "1",
  }, dir, port);
  const source = upstreamPath(".");
  const child = spawn(process.execPath, verificationServerArgs(env, source), { cwd: source, env, stdio: ["ignore", "ignore", "inherit"] });
  children.push(child);
  const url = `http://127.0.0.1:${port}`;
  await waitFor(async () => {
    assert.equal(child.exitCode, null, "pinned Node exited before serving the workspace");
    return (await call({ url }, "GET", "/api/health").catch(() => null))?.body?.pid === child.pid;
  }, 20_000);
  return { child, url };
}

async function seedWorkspace(root) {
  const { stdout } = await run(process.execPath, [
    upstreamPath("backend/rust/tests/fixtures/task-rollback.mjs"), root, "seed-http", randomUUID(),
  ], { env: { HOME: root, OMB_DATA_DIR: root, OMB_THREAD_ROWS: "off", PATH: process.env.PATH }, timeout: 20_000 });
  await writeFile(join(root, "environment-id"), randomUUID());
  return JSON.parse(stdout.trim().split("\n").at(-1));
}

async function rig(t, side, format, { ignoreInterrupt = false, closedInput = false, movable = false } = {}) {
  const root = await mkdtemp(join(tmpdir(), `omb-steer-gaps-${format}-${side}-`));
  const children = [];
  const streams = [];
  t.after(async () => {
    streams.forEach((stream) => stream.close());
    await Promise.all(children.map((child) => waitForExit(child, { signal: "SIGTERM" })));
    await removeTempDir(root);
  });
  const dir = join(root, "workspace");
  await mkdir(dir);
  const owner = randomBytes(32).toString("base64url");
  const cli = join(root, "claude");
  const files = { finish: join(root, "finish"), prompts: join(root, "prompts"), steers: join(root, "steers"), launches: join(root, "launches") };
  const executable = [process.execPath, upstreamPath("server/testing/fake-claude-cli.ts")].map(quote).join(" ");
  await writeFile(cli, [
    "#!/bin/sh",
    "export FAKE_CLAUDE_MODE=slow FAKE_CLAUDE_TOOL_CALLS='[]' FAKE_CLAUDE_STREAM_CADENCE=8:1",
    `export FAKE_CLAUDE_SLOW_FINISH_GATE=${quote(files.finish)} FAKE_CLAUDE_PROMPTS=${quote(files.prompts)} FAKE_CLAUDE_STEER_LOG=${quote(files.steers)} FAKE_CLAUDE_LAUNCHES=${quote(files.launches)} FAKE_CLAUDE_DUMP=${quote(join(root, "dump.json"))}`,
    ...(ignoreInterrupt ? ["export FAKE_CLAUDE_IGNORE_INTERRUPT=1"] : []),
    closedInput ? `exec ${quote(process.execPath)} ${quote(fileURLToPath(new URL("../fixtures/closed-input-engine.mjs", import.meta.url)))} ${executable} "$@"` : `exec ${executable} "$@"`,
    "",
  ].join("\n"), { mode: 0o700 });
  await writeFile(join(dir, "config.json"), JSON.stringify({
    features: { smartSetupChoices: false },
    instances: { claude: { driver: "claudeAgent", config: { cli, tools: [] } } },
  }));
  await mkdir(join(dir, "tmp"), { recursive: true });
  let bot;
  let thread;
  if (format === 3) {
    ({ bot, active: thread } = await seedWorkspace(dir));
  } else {
    const prepared = await startNode(children, dir, owner);
    const first = (await call({ ...prepared, owner }, "GET", "/api/bots")).body.bots[0];
    const set = await call({ ...prepared, owner }, "PATCH", `/api/bots/${first.id}/model`, { instanceId: "claude", model: "claude-opus-5" });
    assert.equal(set.status, 200, JSON.stringify(set.body));
    await waitForExit(prepared.child, { signal: "SIGTERM", graceMs: 10_000 });
    ({ id: bot, threadId: thread } = first);
  }
  if (movable) {
    const prepared = { ...await startNode(children, dir, owner), owner };
    const made = await call(prepared, "POST", "/api/bots", { name: "Mover" });
    ({ id: bot, threadId: thread } = made.body.bot);
    const set = await call(prepared, "PATCH", `/api/bots/${bot}`, {
      approvalMode: "ask", modelSelection: { instanceId: "claude", model: "claude-opus-5" },
    });
    assert.equal(set.status, 200, JSON.stringify(set.body));
    await waitForExit(prepared.child, { signal: "SIGTERM", graceMs: 10_000 });
  }
  assert.equal(JSON.parse(await readFile(join(dir, "data-format.json"), "utf8")).format, format);
  const start = async () => {
    const server = side === "node"
      ? await startNode(children, dir, owner)
      : await startRust(children, dir, owner, { OMB_CLAUDE_DISPATCH: "1", HOME: root, PATH: process.env.PATH });
    const stream = await openSse(server.url + "/api/events?frames=thread", { [ownerHeader]: owner, "sec-fetch-site": "same-origin" });
    streams.push(stream);
    await stream.until((frame) => frame.kind === "hello");
    return { api: { ...server, owner }, stream, child: server.child };
  };
  const labels = new Map([[thread, "<thread>"], [bot, "<bot>"]]);
  const rows = () => {
    const reading = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
    try {
      return reading.prepare("SELECT json FROM messages WHERE thread_id = ? ORDER BY rowid").all(thread).map(({ json }) => JSON.parse(json));
    } finally {
      reading.close();
    }
  };
  const followups = () => {
    const reading = new DatabaseSync(join(dir, "messages.db"), { readOnly: true });
    try {
      return reading.prepare("SELECT id, kind, owner_id, thread_id, send_id, status, payload FROM chat_followups ORDER BY rowid").all()
        .map(({ status, payload, ...row }) => ({ ...row, status, payload: status === "cancelled" ? payload : typeof payload }));
    } finally {
      reading.close();
    }
  };
  // The fake engine opens a socket per process through which a test makes it ask a question.
  const engine = async () => {
    const launched = await waitFor(async () => (await lines(files.launches))
      .find(({ argv }) => argv.includes("stream-json") && !argv.includes("--no-session-persistence")), 10_000);
    const socket = await waitFor(() => new Promise((resolve) => {
      const candidate = connect(`/tmp/fake-claude-ask-${launched.pid}.sock`);
      candidate.once("connect", () => resolve(candidate));
      candidate.once("error", () => resolve(false));
    }), 5_000);
    const answers = new Map();
    createInterface({ input: socket }).on("line", (line) => {
      const answer = JSON.parse(line);
      answers.set(answer.id, answer);
    });
    t.after(() => socket.destroy());
    return {
      ask: (id, tool, input) => socket.write(JSON.stringify({ t: "ask", id, tool, input }) + "\n"),
      answer: (id) => waitFor(() => answers.get(id), 10_000),
    };
  };
  const lines = async (file) => existsSync(file) ? (await readFile(file, "utf8")).trim().split("\n").filter(Boolean).map((line) => JSON.parse(line)) : [];
  return { root, dir, bot, thread, labels, files, rows, followups, lines, start, children, engine };
}

// What differs between two runs of the same sequence is the ids and the clock, so they become labels.
async function trace(t, side, format, scenario, options) {
  const world = await rig(t, side, format, options);
  const { bot, thread, labels, files, rows, followups, lines } = world;
  let live = await world.start();
  const ask = async (method, path, body, timeout) => {
    const { status, body: answer } = await call({ ...live.api, timeout }, method, path, body);
    return { request: `${method} ${path.replaceAll(bot, "<bot>").replace(/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}/g, (id) => labels.get(id) ?? "<other>")}`, status, body: answer };
  };
  const first = randomUUID();
  const started = await call(live.api, "POST", `/api/bots/${bot}/messages`, { threadId: thread, text: "First.", sendId: first });
  assert.equal(started.status, 202, JSON.stringify(started.body));
  labels.set(first, "<send First.>");
  await waitFor(() => existsSync(files.prompts), 60_000);
  await waitFor(() => rows().some((row) => row.role === "bot" && row.kind === "text" && row.text === "hello from fake claude"), 20_000);
  const from = live.stream.frames.length;
  const send = (text, extra) => {
    const sendId = randomUUID();
    labels.set(sendId, `<send ${text}>`);
    return ask("POST", `/api/bots/${bot}/messages`, { threadId: thread, text, sendId, ...extra });
  };
  const answers = await scenario({ ...world, live: () => live, send, ask, from });
  let chips = 0;
  const chip = (id) => id && !labels.has(id) && labels.set(id, `<queue ${++chips}>`);
  for (const { body } of answers) [...(body?.queueIds ?? []), body?.queueId].forEach(chip);
  for (const frame of live.stream.frames.slice(from)) {
    if (frame.kind === "bot.queued") Object.values(frame.queues).flat().forEach((item) => chip(item.queueId));
    if (frame.kind === "message") chip(frame.message.queueId);
  }
  const frames = live.stream.frames.slice(from);
  live.stream.close();
  await waitForExit(live.child, { signal: "SIGTERM", graceMs: 10_000 });
  live = await world.start();
  const reopened = await call(live.api, "GET", "/api/bots?messages=50");
  const restarted = {
    queue: reopened.body.botQueuedMessages?.[thread] ?? [],
    messages: (await call(live.api, "GET", `/api/threads/${thread}/messages`)).body.messages.filter((row) => row.role === "user").map((row) => row.text),
  };
  live.stream.close();
  await waitForExit(live.child, { signal: "SIGTERM", graceMs: 10_000 });

  const relabel = (value) => JSON.parse(JSON.stringify(value), (key, entry) => {
    if (key === "at" && typeof entry === "number") return "<time>";
    if (typeof entry === "string" && /^late-question-[0-9a-f]{32}$/.test(entry)) return "late-question-<digest>";
    if (typeof entry === "string" && labels.has(entry)) return labels.get(entry);
    if (key === "queues" && entry && typeof entry === "object") {
      return Object.fromEntries(Object.entries(entry).map(([name, items]) => [labels.get(name) ?? name, items]));
    }
    return entry;
  });
  const rowShape = ({ id: _id, at: _at, parentId: _parent, ...row }) => row;
  const whole = (text) => text.replaceAll(`/private${world.root}`, world.root).replace(/Current time when this message was sent:[^\n]*\n\n/g, "")
    .replaceAll(world.root, "<root>").replaceAll(bot, "<bot>").replaceAll(thread, "<thread>");
  const normalize = (text) => whole(text).split("\n\n").at(-1);
  const stored = rows();
  const index = new Map(stored.map((row, position) => [row.id, `row ${position}`]));
  return relabel({
    answers: answers.map(({ body, ...answer }) => ({
      ...answer,
      body: body?.messages ? { ...body, messages: body.messages.map(rowShape) } : body?.message ? { ...body, message: rowShape(body.message) } : body,
    })),
    frames: frames
      .filter((frame) => frame.kind === "bot.queued" || (frame.kind === "message" && frame.threadId === thread && frame.message.role === "user"))
      .map((frame) => frame.kind === "bot.queued" ? { kind: frame.kind, queues: frame.queues } : { kind: frame.kind, message: rowShape(frame.message) }),
    rows: stored.filter((row) => row.kind === "text" || row.kind === "activity").map((row) => ({
      ...(row.role === "user" ? rowShape(row) : { role: row.role, kind: row.kind, text: normalize(row.text ?? row.tool?.name ?? "") }),
      parent: index.get(row.parentId) ?? null,
    })),
    steers: (await lines(files.steers)).map((line) => whole(typeof line === "string" ? line : JSON.stringify(line))),
    prompts: (await lines(files.prompts)).map((prompt) => normalize(prompt.message.content)),
    followups: followups(),
    restarted,
  });
}



const replied = (rows, text) => rows().some((row) => row.role === "bot" && row.kind === "text" && row.turnTerminal === true && row.text.endsWith(text));

const completed = (stream, thread) => stream.until((frame) => frame.kind === "runtime" && frame.event.threadId === thread && frame.event.type === "turn.completed", 60_000);

for (const format of [2, 3]) {
  test(`Claude queues a send made while Stop is still ending the turn like pinned Node, format ${format}`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const scenario = async ({ send, files, thread, bot, ask, rows }) => {
      const stopping = ask("POST", `/api/bots/${bot}/interrupt`, { threadId: thread }, 20_000);
      await new Promise((resolve) => setTimeout(resolve, 400));
      const answers = [await send("Second.")];
      answers.push(await stopping);
      await writeFile(files.finish, "ok");
      await waitFor(() => replied(rows, "Second."), 30_000);
      return answers;
    };
    const [node, rust] = await Promise.all(["node", "rust"].map((side) => trace(t, side, format, scenario, { ignoreInterrupt: true })));
    assert.equal(node.answers[0].status, 202, JSON.stringify(node.answers));
    assert.equal(node.answers[0].body.queued, true);
    assert.deepEqual(node.frames.map((frame) => frame.kind), ["bot.queued", "bot.queued", "message"], JSON.stringify(node.frames));
    assert.deepEqual(node.prompts, ["First.", "Second."]);
    assert.equal(node.rows.filter((row) => row.text === "Second.").length, 1);
    assert.deepEqual(node.followups, []);
    assert.deepEqual(rust, node);
  });

  // Pinned Node cannot reach this: it reports a write into a pipe nobody reads as steered and loses the words, while
  // the words here are kept and run once, as the engine's next turn.
  test(`Claude shows the chip of a direct steer its engine refused, format ${format}`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const scenario = async ({ send, files, rows }) => {
      const answers = [await send("Second.")];
      await writeFile(files.finish, "ok");
      await waitFor(() => replied(rows, "Second."), 30_000);
      return answers;
    };
    const rust = await trace(t, "rust", format, scenario, { closedInput: true });
    assert.equal(rust.answers[0].status, 202, JSON.stringify(rust.answers));
    assert.equal(rust.answers[0].body.queued, true);
    assert.deepEqual(rust.frames.map((frame) => frame.kind), ["bot.queued", "bot.queued", "message"], JSON.stringify(rust.frames));
    assert.deepEqual(rust.frames[0].queues, { "<thread>": [{ queueId: "<queue 1>", text: "Second." }] });
    assert.deepEqual(rust.steers, []);
    assert.deepEqual(rust.prompts, ["First.", "Second."]);
    assert.equal(rust.rows.filter((row) => row.text === "Second.").length, 1);
    assert.deepEqual(rust.followups, []);
    assert.deepEqual(rust.restarted.queue, []);
  });
}

const REPLIES = [
  ["a reply to the bot's text", (row) => row.role === "bot" && row.text === "hello from fake claude", 0],
  ["a reply to the person's own message, steered by the chip behind it", (row) => row.role === "user" && row.text === "First.", 1],
];

for (const format of [2, 3]) {
  for (const [name, find, steer] of REPLIES) {
    test(`Claude steers a queued chip that is ${name} into the running turn like pinned Node, format ${format}`, {
      skip: process.platform === "win32", timeout: 240_000,
    }, async (t) => {
      const scenario = async ({ live, send, ask, rows, bot, thread, files, labels }) => {
        const quoted = rows().find(find).id;
        labels.set(quoted, "<quoted>");
        const answers = [await send("Second.", { followUp: "queue", replyToId: quoted }), await send("Third.", { followUp: "queue" })];
        answers.push(await ask("POST", `/api/bots/${bot}/queue/${answers[steer].body.queueId}/steer`, { threadId: thread }));
        await waitFor(() => existsSync(files.steers), 60_000);
        await writeFile(files.finish, "ok");
        await completed(live().stream, thread);
        return answers;
      };
      const [node, rust] = await Promise.all(["node", "rust"].map((side) => trace(t, side, format, scenario)));
      const steered = node.answers[2];
      assert.equal(steered.status, 200, JSON.stringify(node.answers));
      assert.equal(steered.body.steered, true, JSON.stringify(steered));
      assert.deepEqual(steered.body.queueIds, ["<queue 1>", "<queue 2>"]);
      assert.deepEqual(node.rows.filter((row) => row.steered).map((row) => [row.text, row.replyToId]), [["Second.", "<quoted>"], ["Third.", undefined]]);
      assert.match(node.steers[0], /reply to an earlier message/);
      assert.deepEqual(node.followups, []);
      assert.deepEqual(rust, node);
    });
  }
}

for (const format of [2, 3]) {
  for (const [name, busy] of [["with nothing running", false], ["while another turn runs", true]]) {
    test(`Claude takes an answer to a question card given after Stop ${name} like pinned Node, format ${format}`, {
      skip: process.platform === "win32", timeout: 240_000,
    }, async (t) => {
      const scenario = async ({ live, send, ask, rows, bot, thread, files, labels, engine }) => {
        const asking = await engine();
        asking.ask("q", "ask_user", { question: "Which colour?", choices: ["Red", "Blue"] });
        const { message: card } = await live().stream.until((frame) => frame.kind === "message" && frame.threadId === thread && frame.message.card?.requestId);
        labels.set(card.id, "<card>");
        labels.set(card.card.requestId, "<request>");
        const respond = (body) => ask("POST", `/api/bots/${bot}/respond`, { threadId: thread, requestId: card.card.requestId, ...body });
        const answers = [await ask("POST", `/api/bots/${bot}/interrupt`, { threadId: thread })];
        await completed(live().stream, thread);
        if (busy) answers.push(await send("Other."));
        else await writeFile(files.finish, "ok");
        answers.push(await respond({ behavior: "answer", message: " Blue " }));
        if (busy) await writeFile(files.finish, "ok");
        await waitFor(() => replied(rows, "Blue"), 30_000);
        answers.push(await respond({ behavior: "answer", message: "Blue" }), await respond({ behavior: "answer", message: "Red" }));
        return answers;
      };
      const [node, rust] = await Promise.all(["node", "rust"].map((side) => trace(t, side, format, scenario)));
      const late = node.answers.at(-3);
      assert.equal(late.status, 200, JSON.stringify(node.answers));
      assert.equal(late.body.late, true, JSON.stringify(late));
      assert.deepEqual(node.rows.filter((row) => row.text === "Blue").map((row) => row.replyToId), ["<card>"]);
      assert.equal(node.prompts.filter((prompt) => prompt.includes("Blue")).length, 1);
      assert.equal(node.frames.some((frame) => frame.kind === "bot.queued" && Object.values(frame.queues).flat().some((item) => item.text === "Blue")), busy);
      assert.deepEqual(node.followups, []);
      assert.deepEqual(rust, node);
    });
  }
}

const queueTwo = async ({ send }) => [await send("Second.", { followUp: "queue" }), await send("Third.", { followUp: "queue" })];

for (const format of [2, 3]) {
  test(`Claude keeps a queued chip steered while Stop is still ending the turn like pinned Node, format ${format}`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const scenario = async ({ send, ask, rows, bot, thread, files }) => {
      const answers = await queueTwo({ send });
      const stopping = ask("POST", `/api/bots/${bot}/interrupt`, { threadId: thread }, 20_000);
      await new Promise((resolve) => setTimeout(resolve, 400));
      answers.push(await ask("POST", `/api/bots/${bot}/queue/${answers[0].body.queueId}/steer`, { threadId: thread }));
      answers.push(await ask("POST", `/api/bots/${bot}/queue/${randomUUID()}/steer`, { threadId: thread }));
      answers.push(await stopping);
      await writeFile(files.finish, "ok");
      await waitFor(() => replied(rows, "Third."), 30_000);
      return answers;
    };
    const [node, rust] = await Promise.all(["node", "rust"].map((side) => trace(t, side, format, scenario, { ignoreInterrupt: true })));
    assert.deepEqual(node.answers.slice(2, 4).map(({ status, body }) => [status, body?.queued, body?.steered]), [[200, true, undefined], [404, undefined, undefined]], JSON.stringify(node.answers));
    assert.equal(node.rows.filter((row) => row.text === "Second.").length, 1);
    assert.equal(node.prompts.filter((prompt) => prompt.includes("Third.")).length, 1);
    assert.deepEqual(node.followups, []);
    assert.deepEqual(rust, node);
  });

  // Pinned Node reports a write into a pipe nobody reads as steered and loses the words; here they stay queued, in order.
  test(`Claude keeps a queued chip its engine refused, format ${format}`, {
    skip: process.platform === "win32", timeout: 240_000,
  }, async (t) => {
    const scenario = async ({ send, ask, rows, bot, thread, files }) => {
      const answers = await queueTwo({ send });
      answers.push(await ask("POST", `/api/bots/${bot}/queue/${answers[0].body.queueId}/steer`, { threadId: thread }));
      await writeFile(files.finish, "ok");
      await waitFor(() => replied(rows, "Third."), 30_000);
      return answers;
    };
    const rust = await trace(t, "rust", format, scenario, { closedInput: true });
    assert.deepEqual([rust.answers[2].status, rust.answers[2].body], [200, { ok: true, queued: true, threadId: "<thread>" }]);
    const shown = rust.frames.filter((frame) => frame.kind === "bot.queued").map((frame) => (frame.queues["<thread>"] ?? []).map((item) => item.text));
    assert.deepEqual(shown, [["Second."], ["Second.", "Third."], [], ["Second.", "Third."], []], JSON.stringify(rust.frames));
    assert.deepEqual(rust.steers, []);
    assert.deepEqual(rust.prompts, ["First.", "Third."]);
    assert.deepEqual(rust.rows.filter((row) => row.role === "user").map((row) => row.text), ["Persisted request", "First.", "Second.", "Third."].filter((text) => format === 3 || text !== "Persisted request"));
    assert.deepEqual(rust.followups, []);
    assert.deepEqual(rust.restarted.queue, []);
  });
}

const ACME = { id: "team-acme", name: "Acme" };

test("Claude takes no new words, edit or late start for a bot that is moving like pinned Node", {
  skip: process.platform === "win32", timeout: 240_000,
}, async (t) => {
  const scenario = async ({ send, ask, rows, bot, thread, files }) => {
    const move = (state) => ask("POST", `/api/bot-moves/${bot}`, { v: 1, state, team: ACME });
    const first = rows().find((row) => row.role === "user" && row.text === "First.").id;
    const edit = async () => {
      const { status, body } = await ask("POST", `/api/bots/${bot}/messages/${first}/edit`, { threadId: thread, text: "Edited.", sendId: randomUUID() });
      return { request: "edit", status, body };
    };
    const answers = [await move("moving")];
    await writeFile(files.finish, "ok");
    await waitFor(() => replied(rows, "First."), 30_000);
    answers.push(await waitFor(async () => {
      const held = await move("moving");
      return held.status === 200 && held;
    }, 10_000));
    answers.push(await send("Second."), await edit(), await move("moved"), await send("Third."), await edit());
    return answers;
  };
  const [node, rust] = await Promise.all(["node", "rust"].map((side) => trace(t, side, 3, scenario, { movable: true })));
  assert.deepEqual(node.answers.map(({ status }) => status), [409, 200, 409, 409, 200, 409, 409], JSON.stringify(node.answers));
  assert.ok(node.answers[0].body.busy, JSON.stringify(node.answers[0]));
  assert.deepEqual(node.prompts, ["First."]);
  assert.deepEqual(rust, node);
});

test("Claude starts no queued chip of a bot that is moving like pinned Node", {
  skip: process.platform === "win32", timeout: 120_000,
}, async (t) => {
  const opened = async (side) => {
    const { dir, bot, thread, files, rows, followups, start } = await rig(t, side, 3, { movable: true });
    const first = await start();
    const held = await call(first.api, "POST", `/api/bot-moves/${bot}`, { v: 1, state: "moving", team: ACME });
    assert.equal(held.status, 200, JSON.stringify(held.body));
    first.stream.close();
    await waitForExit(first.child, { signal: "SIGTERM", graceMs: 10_000 });
    const db = new DatabaseSync(join(dir, "messages.db"));
    const sendId = randomUUID();
    db.prepare("INSERT INTO chat_followups VALUES (?, 'bot', ?, ?, ?, 'pending', ?)")
      .run(randomUUID(), bot, thread, sendId, JSON.stringify({ text: "Queued.", prompt: "Queued.", queuedAt: Date.now(), sendId }));
    db.close();
    await start();
    const notice = await waitFor(() => rows().find((row) => row.tool?.name?.startsWith("error: queued message could not start")), 10_000);
    return {
      notice: notice.tool, queued: rows().filter((row) => row.text === "Queued.").map((row) => [row.role, row.requestPending ?? null]),
      followups: followups(), ran: existsSync(files.prompts),
    };
  };
  const [node, rust] = await Promise.all(["node", "rust"].map(opened));
  assert.match(node.notice.name, /is moving to Acme/);
  assert.equal(node.ran, false);
  assert.deepEqual(rust, node);
});
